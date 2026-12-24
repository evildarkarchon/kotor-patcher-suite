//! Load-once **HUD Template** (`HudTemplate`) and crash-safe `OverrideStore` for KotOR.
//!
//! Reads `chitin.key` and referenced `.bif` archives in a single pass to extract `mipc28x6.gui`,
//! `mipc216x12.gui`, `tooltip6X4.gui`, and optional **Built-in HUD** layouts (`mipc210x7`,
//! `mipc212x9`, `mipc212x10`), measures each control's anchor fraction (`0`, `½`, or `1`),
//! renders accurate HUD previews, generates resolution-fitted `mipc28x6.gui` and
//! `tooltip6X4.gui` payloads purely in memory, and commits/verifies them safely in `Override/`
//! via [`OverrideStore`] and a structured SHA-256 marker (ADR-0003).

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const RESTYPE_GUI: u16 = 2047;
const GFF_INT: u32 = 5;
const GFF_STRUCT: u32 = 14;
const GFF_LIST: u32 = 15;
const GFF_CEXOSTRING: u32 = 10;

const HUD_BASE: &str = "mipc28x6";
const HUD_WIDE_REFERENCE: &str = "mipc216x12";
const TOOLTIP_BASE: &str = "tooltip6X4";
const HUD_FILE: &str = "mipc28x6.gui";
const TOOLTIP_FILE: &str = "tooltip6X4.gui";
const MANAGED_HUD_FILES: [&str; 2] = [HUD_FILE, TOOLTIP_FILE];
/// Marker file placed in `Override/` so undo only deletes files created by this suite.
/// Kept compatible with the legacy `kotor-widescreen-files.txt` marker name so upgrades are seamless.
const MARKER_FILE: &str = "kotor-widescreen-files.txt";

/// Sizes the game has its own built-in HUD for; no Override HUD file is generated for these.
pub fn has_builtin_hud(w: u32, h: u32) -> bool {
    crate::display::allowed_by_original_game(w, h)
}

const OPTIONAL_BUILTINS: [(&str, (u32, u32)); 3] = [
    ("mipc210x7", (1024, 768)),
    ("mipc212x9", (1280, 960)),
    ("mipc212x10", (1280, 1024)),
];

const REQUESTED_GUI_RESREFS: [&str; 6] = [
    HUD_BASE,
    HUD_WIDE_REFERENCE,
    TOOLTIP_BASE,
    OPTIONAL_BUILTINS[0].0,
    OPTIONAL_BUILTINS[1].0,
    OPTIONAL_BUILTINS[2].0,
];

fn load_gui_resources(game: &Path) -> Result<[Option<Vec<u8>>; 6], String> {
    let key_path = game.join("chitin.key");
    let d = fs::read(&key_path).map_err(|e| format!("Couldn't read chitin.key: {e}"))?;
    if d.len() < 24 {
        return Err("chitin.key is cut short.".into());
    }
    if d.get(0..8) != Some(b"KEY V1  ") {
        return Err("chitin.key isn't in the expected format.".into());
    }
    let bif_count = u32_at(&d, 8)? as usize;
    let key_count = u32_at(&d, 12)? as usize;
    let file_off = u32_at(&d, 16)? as usize;
    let key_off = u32_at(&d, 20)? as usize;

    let bif_table_bytes = bif_count.checked_mul(12).ok_or("chitin.key header overflows.")?;
    let bif_table_end = file_off.checked_add(bif_table_bytes).ok_or("chitin.key header overflows.")?;
    if bif_table_end > d.len() {
        return Err("chitin.key is cut short.".into());
    }

    let key_table_bytes = key_count.checked_mul(22).ok_or("chitin.key header overflows.")?;
    let key_table_end = key_off.checked_add(key_table_bytes).ok_or("chitin.key header overflows.")?;
    if key_table_end > d.len() {
        return Err("chitin.key is cut short.".into());
    }

    let mut bifs = Vec::with_capacity(bif_count);
    for i in 0..bif_count {
        let e = file_off + i * 12;
        let name_off = u32_at(&d, e + 4)? as usize;
        let name_len = u16_at(&d, e + 8)? as usize;
        let name_end = name_off.checked_add(name_len).ok_or("chitin.key is cut short.")?;
        let raw = d.get(name_off..name_end).ok_or("chitin.key is cut short.")?;
        let name: String = raw.iter().take_while(|b| **b != 0).map(|b| *b as char).collect();
        bifs.push(name);
    }

    let mut matched: [Option<(usize, u32)>; 6] = [None; 6];
    let mut found_count = 0usize;
    for i in 0..key_count {
        let e = key_off + i * 22;
        if u16_at(&d, e + 16)? != RESTYPE_GUI {
            continue;
        }
        let raw = &d[e..e + 16];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let Ok(name) = std::str::from_utf8(&raw[..end]) else {
            continue;
        };
        for (slot, &wanted) in REQUESTED_GUI_RESREFS.iter().enumerate() {
            if matched[slot].is_none() && name.eq_ignore_ascii_case(wanted) {
                let id = u32_at(&d, e + 18)?;
                let bif_idx = (id >> 20) as usize;
                if bif_idx >= bifs.len() {
                    return Err("chitin.key names a missing archive.".into());
                }
                matched[slot] = Some((bif_idx, id & 0xF_FFFF));
                found_count += 1;
                break;
            }
        }
        if found_count == REQUESTED_GUI_RESREFS.len() {
            break;
        }
    }

    // Fail fast if any required layout is missing before opening any .bif file.
    for slot in 0..3 {
        if matched[slot].is_none() {
            return Err(format!("{}.gui isn't listed in chitin.key.", REQUESTED_GUI_RESREFS[slot]));
        }
    }

    // Group matched resources by archive path so each referenced .bif is opened once.
    let mut by_bif: BTreeMap<PathBuf, Vec<(usize, u32)>> = BTreeMap::new();
    for (slot, entry) in matched.into_iter().enumerate() {
        if let Some((bif_idx, res_idx)) = entry {
            let bif_path = resolve_bif_path(game, &bifs[bif_idx])?;
            by_bif.entry(bif_path).or_default().push((slot, res_idx));
        }
    }

    let mut payloads: [Option<Vec<u8>>; 6] = Default::default();
    for (bif_path, entries) in by_bif {
        read_bif_entries(&bif_path, &entries, &mut payloads)?;
    }

    Ok(payloads)
}

fn resolve_bif_path(game: &Path, raw: &str) -> Result<PathBuf, String> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err("chitin.key names an empty archive path.".into());
    }
    let rel = Path::new(trimmed);
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("chitin.key names an unsafe archive path: {raw}"));
            }
        }
    }
    Ok(game.join(rel))
}

fn read_bif_entries(
    bif_path: &Path,
    entries: &[(usize, u32)],
    payloads: &mut [Option<Vec<u8>>; 6],
) -> Result<(), String> {
    let mut f = fs::File::open(bif_path)
        .map_err(|e| format!("Couldn't open {}: {e}", bif_path.display()))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("Couldn't stat {}: {e}", bif_path.display()))?
        .len();
    if file_len < 20 {
        return Err(format!("{} is cut short.", bif_path.display()));
    }
    let mut head = [0u8; 20];
    f.read_exact(&mut head).map_err(|e| format!("Couldn't read {}: {e}", bif_path.display()))?;
    if &head[0..8] != b"BIFFV1  " {
        return Err(format!("{} isn't in the expected format.", bif_path.display()));
    }
    let var_count = u64::from(u32_at(&head, 8)?);
    let var_off = u64::from(u32_at(&head, 16)?);
    let table_bytes = var_count
        .checked_mul(16)
        .ok_or_else(|| format!("{} resource table overflows.", bif_path.display()))?;
    let table_end = var_off
        .checked_add(table_bytes)
        .ok_or_else(|| format!("{} resource table overflows.", bif_path.display()))?;
    if table_end > file_len {
        return Err(format!("{} is cut short.", bif_path.display()));
    }
    let table_len = usize::try_from(table_bytes)
        .map_err(|_| format!("{} resource table overflows.", bif_path.display()))?;
    let mut table = vec![0u8; table_len];
    f.seek(SeekFrom::Start(var_off))
        .map_err(|e| format!("Couldn't seek {}: {e}", bif_path.display()))?;
    f.read_exact(&mut table)
        .map_err(|e| format!("Couldn't read {}: {e}", bif_path.display()))?;

    let mut spans: Vec<(usize, u64, usize)> = Vec::with_capacity(entries.len());
    let mut resolved = vec![false; entries.len()];
    for i in 0..(var_count as usize) {
        let e = i * 16;
        let id = u32_at(&table, e)? & 0xF_FFFF;
        for (req_i, &(slot, wanted_idx)) in entries.iter().enumerate() {
            if !resolved[req_i] && id == wanted_idx {
                let off = u64::from(u32_at(&table, e + 4)?);
                let size = u64::from(u32_at(&table, e + 8)?);
                let end = off
                    .checked_add(size)
                    .ok_or_else(|| format!("{} resource entry overflows.", bif_path.display()))?;
                if end > file_len {
                    return Err(format!("{} is cut short.", bif_path.display()));
                }
                let size_usize = usize::try_from(size)
                    .map_err(|_| format!("{} resource entry overflows.", bif_path.display()))?;
                spans.push((slot, off, size_usize));
                resolved[req_i] = true;
            }
        }
        if spans.len() == entries.len() {
            break;
        }
    }

    if spans.len() != entries.len() {
        return Err("The archive doesn't hold the resource chitin.key points to.".into());
    }

    spans.sort_by_key(|&(_, off, _)| off);
    for (slot, off, size) in spans {
        let mut out = vec![0u8; size];
        f.seek(SeekFrom::Start(off))
            .map_err(|e| format!("Couldn't seek {}: {e}", bif_path.display()))?;
        f.read_exact(&mut out)
            .map_err(|e| format!("Couldn't read {}: {e}", bif_path.display()))?;
        payloads[slot] = Some(out);
    }

    Ok(())
}

#[derive(Clone, Debug)]
struct Extent {
    slots: [usize; 4],
    rect: [i32; 4],
}

struct Gff<'a> {
    d: &'a [u8],
    struct_off: usize,
    struct_count: usize,
    field_off: usize,
    field_count: usize,
    label_off: usize,
    label_count: usize,
    field_data_off: usize,
    field_data_count: usize,
    field_idx_off: usize,
    field_idx_count: usize,
    list_idx_off: usize,
    list_idx_count: usize,
}

impl<'a> Gff<'a> {
    fn new(d: &'a [u8]) -> Result<Self, String> {
        if d.len() < 56 {
            return Err("The HUD file is cut short.".into());
        }
        if d.get(0..4) != Some(b"GUI ") {
            return Err("The HUD file isn't a GUI file.".into());
        }
        let struct_off = u32_at(d, 8)? as usize;
        let struct_count = u32_at(d, 12)? as usize;
        let field_off = u32_at(d, 16)? as usize;
        let field_count = u32_at(d, 20)? as usize;
        let label_off = u32_at(d, 24)? as usize;
        let label_count = u32_at(d, 28)? as usize;
        let field_data_off = u32_at(d, 32)? as usize;
        let field_data_count = u32_at(d, 36)? as usize;
        let field_idx_off = u32_at(d, 40)? as usize;
        let field_idx_count = u32_at(d, 44)? as usize;
        let list_idx_off = u32_at(d, 48)? as usize;
        let list_idx_count = u32_at(d, 52)? as usize;

        if struct_count == 0 {
            return Err("The HUD file has no root struct.".into());
        }
        check_gff_span(d.len(), struct_off, struct_count, 12)?;
        check_gff_span(d.len(), field_off, field_count, 12)?;
        check_gff_span(d.len(), label_off, label_count, 16)?;
        check_gff_span(d.len(), field_data_off, field_data_count, 1)?;
        check_gff_span(d.len(), field_idx_off, field_idx_count, 1)?;
        check_gff_span(d.len(), list_idx_off, list_idx_count, 1)?;

        Ok(Self {
            d,
            struct_off,
            struct_count,
            field_off,
            field_count,
            label_off,
            label_count,
            field_data_off,
            field_data_count,
            field_idx_off,
            field_idx_count,
            list_idx_off,
            list_idx_count,
        })
    }

    fn fields(&self, si: u32) -> Result<Vec<u32>, String> {
        let si_idx = usize::try_from(si).map_err(|_| "The HUD file references an invalid struct.".to_string())?;
        if si_idx >= self.struct_count {
            return Err("The HUD file references an invalid struct.".into());
        }
        let e = self.struct_off + si_idx * 12;
        let idx = u32_at(self.d, e + 4)?;
        let count = u32_at(self.d, e + 8)? as usize;
        if count == 0 {
            return Ok(Vec::new());
        }
        if count == 1 {
            if (idx as usize) >= self.field_count {
                return Err("The HUD file references an invalid field.".into());
            }
            return Ok(vec![idx]);
        }
        let rel = idx as usize;
        let byte_len = count.checked_mul(4).ok_or("The HUD file field index table overflows.")?;
        let rel_end = rel.checked_add(byte_len).ok_or("The HUD file field index table overflows.")?;
        if rel_end > self.field_idx_count {
            return Err("The HUD file field index table is out of bounds.".into());
        }
        let base = self.field_idx_off + rel;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            out.push(u32_at(self.d, base + i * 4)?);
        }
        Ok(out)
    }

    fn label(&self, li: u32) -> Result<String, String> {
        let li_idx = usize::try_from(li).map_err(|_| "The HUD file references an invalid label.".to_string())?;
        if li_idx >= self.label_count {
            return Err("The HUD file references an invalid label.".into());
        }
        let s = self.label_off + li_idx * 16;
        let slice = self.d.get(s..s + 16).ok_or("The HUD file is cut short.")?;
        Ok(slice.iter().take_while(|b| **b != 0).map(|b| *b as char).collect())
    }

    fn field(&self, fi: u32) -> Result<(String, u32, u32, usize), String> {
        let fi_idx = usize::try_from(fi).map_err(|_| "The HUD file references an invalid field.".to_string())?;
        if fi_idx >= self.field_count {
            return Err("The HUD file references an invalid field.".into());
        }
        let e = self.field_off + fi_idx * 12;
        Ok((
            self.label(u32_at(self.d, e + 4)?)?,
            u32_at(self.d, e)?,
            u32_at(self.d, e + 8)?,
            e + 8,
        ))
    }

    fn find(&self, si: u32, name: &str) -> Result<Option<(u32, u32, usize)>, String> {
        for fi in self.fields(si)? {
            let (l, t, v, at) = self.field(fi)?;
            if l == name {
                return Ok(Some((t, v, at)));
            }
        }
        Ok(None)
    }

    fn string(&self, si: u32, name: &str) -> Result<Option<String>, String> {
        Ok(match self.find(si, name)? {
            Some((GFF_CEXOSTRING, v, _)) => {
                let rel = v as usize;
                let len_end = rel.checked_add(4).ok_or("The HUD file string offset overflows.")?;
                if len_end > self.field_data_count {
                    return Err("The HUD file string offset is out of bounds.".into());
                }
                let p = self.field_data_off + rel;
                let n = u32_at(self.d, p)? as usize;
                let str_end = len_end.checked_add(n).ok_or("The HUD file string length overflows.")?;
                if str_end > self.field_data_count {
                    return Err("The HUD file string length is out of bounds.".into());
                }
                let bytes = self.d.get(p + 4..p + 4 + n).ok_or("The HUD file is cut short.")?;
                Some(bytes.iter().map(|c| *c as char).collect())
            }
            _ => None,
        })
    }

    fn extent(&self, si: u32) -> Result<Option<Extent>, String> {
        let Some((GFF_STRUCT, es, _)) = self.find(si, "EXTENT")? else { return Ok(None) };
        let mut slots = [0usize; 4];
        let mut rect = [0i32; 4];
        for (i, name) in ["LEFT", "TOP", "WIDTH", "HEIGHT"].iter().enumerate() {
            match self.find(es, name)? {
                Some((GFF_INT, v, at)) => {
                    slots[i] = at;
                    rect[i] = v as i32;
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(Extent { slots, rect }))
    }

    fn children(&self, si: u32) -> Result<Vec<u32>, String> {
        let Some((GFF_LIST, v, _)) = self.find(si, "CONTROLS")? else { return Ok(Vec::new()) };
        let rel = v as usize;
        let cnt_end = rel.checked_add(4).ok_or("The HUD file list offset overflows.")?;
        if cnt_end > self.list_idx_count {
            return Err("The HUD file list offset is out of bounds.".into());
        }
        let p = self.list_idx_off + rel;
        let n = u32_at(self.d, p)? as usize;
        let byte_len = n.checked_mul(4).ok_or("The HUD file list length overflows.")?;
        let list_end = cnt_end.checked_add(byte_len).ok_or("The HUD file list entries overflow.")?;
        if list_end > self.list_idx_count {
            return Err("The HUD file list entries are out of bounds.".into());
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(u32_at(self.d, p + 4 + i * 4)?);
        }
        Ok(out)
    }

    fn controls(&self) -> Result<(Option<Extent>, Vec<(String, Extent)>), String> {
        let root = self.extent(0)?;
        let mut visited = vec![false; self.struct_count];
        visited[0] = true;
        let mut out = Vec::new();
        let mut stack = self.children(0)?;
        while let Some(si) = stack.pop() {
            let si_idx = usize::try_from(si).map_err(|_| "The HUD file references an invalid struct.".to_string())?;
            if si_idx >= self.struct_count {
                return Err("The HUD file references an invalid struct.".into());
            }
            if visited[si_idx] {
                return Err("The HUD file contains a cyclic control tree.".into());
            }
            visited[si_idx] = true;
            if let (Some(tag), Some(ext)) = (self.string(si, "TAG")?, self.extent(si)?) {
                out.push((tag, ext));
            }
            stack.extend(self.children(si)?);
        }
        Ok((root, out))
    }
}

fn check_gff_span(total: usize, off: usize, count: usize, elem_size: usize) -> Result<(), String> {
    let bytes = count.checked_mul(elem_size).ok_or("The HUD file header overflows.")?;
    let end = off.checked_add(bytes).ok_or("The HUD file header overflows.")?;
    if end > total {
        return Err("The HUD file is cut short.".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Anchor {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

fn quantise(delta: i64, extra: i64) -> f32 {
    ((delta as f32 / extra as f32) * 2.0).round() / 2.0
}

fn measure_anchors(
    base: &[(String, Extent)],
    wide: &[(String, Extent)],
    extra: (i64, i64),
) -> HashMap<String, Anchor> {
    let wide: HashMap<&str, &Extent> = wide.iter().map(|(t, e)| (t.as_str(), e)).collect();
    let mut out = HashMap::new();
    for (tag, b) in base {
        let a = match wide.get(tag.as_str()) {
            Some(w) => Anchor {
                x: quantise(i64::from(w.rect[0]) - i64::from(b.rect[0]), extra.0),
                y: quantise(i64::from(w.rect[1]) - i64::from(b.rect[1]), extra.1),
                w: quantise(i64::from(w.rect[2]) - i64::from(b.rect[2]), extra.0),
                h: quantise(i64::from(w.rect[3]) - i64::from(b.rect[3]), extra.1),
            },
            None => Anchor { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
        };
        out.insert(tag.clone(), a);
    }
    out
}

fn place(rect: [i32; 4], a: Anchor, base: (i32, i32), target: (i32, i32)) -> [i32; 4] {
    let dx = (i64::from(target.0) - i64::from(base.0)) as f32;
    let dy = (i64::from(target.1) - i64::from(base.1)) as f32;
    [
        rect[0].saturating_add((a.x * dx).round() as i32),
        rect[1].saturating_add((a.y * dy).round() as i32),
        rect[2].saturating_add((a.w * dx).round() as i32).max(1),
        rect[3].saturating_add((a.h * dy).round() as i32).max(1),
    ]
}

/// Visual classification of a HUD preview control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Button,
    Panel,
}

/// Pre-filtered, pre-classified HUD control rectangle ready for preview painting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewControl {
    pub tag: String,
    pub rect: [i32; 4],
    pub kind: ControlKind,
}

/// Resolved layout mode for a [`HudPreview`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewLayoutKind {
    /// Original unpatched game rejects `requested` and falls back to `800×600`.
    OriginalFallback { requested: (u32, u32) },
    /// One of KotOR's five **Built-in HUD** resolutions.
    Builtin,
    /// Custom resolution laid out via measured edge-anchoring.
    Generated,
}

/// Complete, UI-ready HUD layout preview produced by [`HudTemplate::preview`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudPreview {
    pub canvas: (u32, u32),
    pub kind: PreviewLayoutKind,
    pub controls: Vec<PreviewControl>,
}

fn classify_preview_control(tag: &str) -> Option<ControlKind> {
    if tag.contains("ARROW_MARGIN")
        || tag.contains("CMBTMSG")
        || tag.contains("CMBTMODE")
        || tag == "LBL_MAP"
    {
        return None;
    }
    if tag.starts_with("BTN") || tag.starts_with("TB_") {
        Some(ControlKind::Button)
    } else {
        Some(ControlKind::Panel)
    }
}

fn to_preview_controls(ctrls: &[(String, Extent)]) -> Vec<PreviewControl> {
    ctrls
        .iter()
        .filter_map(|(tag, ext)| {
            let kind = classify_preview_control(tag)?;
            Some(PreviewControl { tag: tag.clone(), rect: ext.rect, kind })
        })
        .collect()
}

#[derive(Clone, Debug)]
struct TemplateControl {
    tag: String,
    rect: [i32; 4],
    slots: [usize; 4],
    anchor: Anchor,
    preview_kind: Option<ControlKind>,
}

/// Resolution-fitted `mipc28x6.gui` and `tooltip6X4.gui` payloads generated purely in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedHud {
    pub hud_bytes: Vec<u8>,
    pub tooltip_bytes: Vec<u8>,
}

/// Load-once in-memory **HUD Template** extracted from base KotOR GUI GFF layouts.
pub struct HudTemplate {
    base_bytes: Vec<u8>,
    base_root_slots: [usize; 4],
    base_size: (i32, i32),
    base_controls: Vec<TemplateControl>,
    base_preview_controls: Vec<PreviewControl>,
    builtin_previews: HashMap<(u32, u32), Vec<PreviewControl>>,
    tooltip_bytes: Vec<u8>,
    tooltip_root_slots: [usize; 4],
}

impl fmt::Debug for HudTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HudTemplate")
            .field("base_size", &self.base_size)
            .field("control_count", &self.base_controls.len())
            .field("builtin_count", &self.builtin_previews.len())
            .finish()
    }
}

impl HudTemplate {
    /// Builds a **HUD Template** purely in memory from `mipc28x6`, `mipc216x12`, `tooltip6X4`,
    /// and any optional **Built-in HUD** GFF byte slices.
    pub fn from_gff(
        base: &[u8],
        wide: &[u8],
        tooltip: &[u8],
        builtins: &[((u32, u32), &[u8])],
    ) -> Result<Self, String> {
        let base_gff = Gff::new(base)?;
        let wide_gff = Gff::new(wide)?;
        let (base_root, base_ctrls) = base_gff.controls()?;
        let (wide_root, wide_ctrls) = wide_gff.controls()?;
        let base_root = base_root.ok_or("The 800x600 HUD has no size.")?;
        let wide_root = wide_root.ok_or("The 1600x1200 HUD has no size.")?;
        let base_size = (base_root.rect[2], base_root.rect[3]);
        let wide_size = (wide_root.rect[2], wide_root.rect[3]);
        if base_size.0 <= 0 || base_size.1 <= 0 {
            return Err("The HUD layouts don't have the expected sizes.".into());
        }
        let extra = (
            i64::from(wide_size.0) - i64::from(base_size.0),
            i64::from(wide_size.1) - i64::from(base_size.1),
        );
        if extra.0 <= 0 || extra.1 <= 0 {
            return Err("The HUD layouts don't have the expected sizes.".into());
        }

        let base_preview_controls = to_preview_controls(&base_ctrls);
        let wide_preview_controls = to_preview_controls(&wide_ctrls);
        let anchors = measure_anchors(&base_ctrls, &wide_ctrls, extra);
        let base_controls = base_ctrls
            .into_iter()
            .map(|(tag, ext)| {
                let preview_kind = classify_preview_control(&tag);
                let anchor = anchors[&tag];
                TemplateControl { tag, rect: ext.rect, slots: ext.slots, anchor, preview_kind }
            })
            .collect();

        let tip_gff = Gff::new(tooltip)?;
        let tip_root = tip_gff.extent(0)?.ok_or("The tooltip layout has no size.")?;

        let mut builtin_previews = HashMap::new();
        builtin_previews.insert((base_size.0 as u32, base_size.1 as u32), base_preview_controls.clone());
        builtin_previews.insert((wide_size.0 as u32, wide_size.1 as u32), wide_preview_controls);
        for &(size, bytes) in builtins {
            let gff = Gff::new(bytes)?;
            let (root, ctrls) = gff.controls()?;
            if root.is_none() {
                return Err("A built-in HUD layout has no size.".into());
            }
            builtin_previews.insert(size, to_preview_controls(&ctrls));
        }

        Ok(Self {
            base_bytes: base.to_vec(),
            base_root_slots: base_root.slots,
            base_size,
            base_controls,
            base_preview_controls,
            builtin_previews,
            tooltip_bytes: tooltip.to_vec(),
            tooltip_root_slots: tip_root.slots,
        })
    }

    /// Loads a **HUD Template** from a **Game Installation**'s `chitin.key` and `.bif` archives
    /// in a single pass.
    pub fn load(game_root: &Path) -> Result<Self, String> {
        let [base, wide, tooltip, b1024, b1280x960, b1280x1024] = load_gui_resources(game_root)?;
        let base = base.ok_or_else(|| format!("{HUD_BASE}.gui isn't listed in chitin.key."))?;
        let wide = wide.ok_or_else(|| format!("{HUD_WIDE_REFERENCE}.gui isn't listed in chitin.key."))?;
        let tooltip = tooltip.ok_or_else(|| format!("{TOOLTIP_BASE}.gui isn't listed in chitin.key."))?;

        let mut builtins: Vec<((u32, u32), &[u8])> = Vec::with_capacity(3);
        if let Some(bytes) = b1024.as_deref() {
            builtins.push((OPTIONAL_BUILTINS[0].1, bytes));
        }
        if let Some(bytes) = b1280x960.as_deref() {
            builtins.push((OPTIONAL_BUILTINS[1].1, bytes));
        }
        if let Some(bytes) = b1280x1024.as_deref() {
            builtins.push((OPTIONAL_BUILTINS[2].1, bytes));
        }

        Self::from_gff(&base, &wide, &tooltip, &builtins)
    }

    /// Generates resolution-fitted `mipc28x6.gui` and `tooltip6X4.gui` payloads purely in memory.
    pub fn generate(&self, width: u32, height: u32) -> Result<GeneratedHud, String> {
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
            return Err(format!("Invalid target HUD resolution {width}x{height}."));
        }
        let target = (width as i32, height as i32);

        let mut hud_bytes = self.base_bytes.clone();
        write_rect(&mut hud_bytes, &self.base_root_slots, [0, 0, target.0, target.1]);
        for ctrl in &self.base_controls {
            let r = place(ctrl.rect, ctrl.anchor, self.base_size, target);
            write_rect(&mut hud_bytes, &ctrl.slots, r);
        }

        let mut tooltip_bytes = self.tooltip_bytes.clone();
        write_rect(&mut tooltip_bytes, &self.tooltip_root_slots, [0, 0, target.0, target.1]);

        Ok(GeneratedHud { hud_bytes, tooltip_bytes })
    }

    /// Computes a resolved HUD layout preview for `(width, height)` purely in memory.
    pub fn preview(&self, width: u32, height: u32, patched: bool) -> HudPreview {
        if has_builtin_hud(width, height) {
            let controls = self
                .builtin_previews
                .get(&(width, height))
                .cloned()
                .unwrap_or_else(|| self.placed_preview_controls(width, height));
            return HudPreview {
                canvas: (width, height),
                kind: PreviewLayoutKind::Builtin,
                controls,
            };
        }
        if !patched {
            return HudPreview {
                canvas: (800, 600),
                kind: PreviewLayoutKind::OriginalFallback { requested: (width, height) },
                controls: self.base_preview_controls.clone(),
            };
        }
        HudPreview {
            canvas: (width, height),
            kind: PreviewLayoutKind::Generated,
            controls: self.placed_preview_controls(width, height),
        }
    }

    fn placed_preview_controls(&self, width: u32, height: u32) -> Vec<PreviewControl> {
        let target = (width.min(i32::MAX as u32) as i32, height.min(i32::MAX as u32) as i32);
        self.base_controls
            .iter()
            .filter_map(|ctrl| {
                let kind = ctrl.preview_kind?;
                Some(PreviewControl {
                    tag: ctrl.tag.clone(),
                    rect: place(ctrl.rect, ctrl.anchor, self.base_size, target),
                    kind,
                })
            })
            .collect()
    }
}

fn write_rect(bytes: &mut [u8], slots: &[usize; 4], r: [i32; 4]) {
    for (slot, v) in slots.iter().zip(r) {
        bytes[*slot..*slot + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Disk-verified status of the **Override HUD** in a **Game Installation**'s `Override/` folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OverrideHudStatus {
    /// No suite marker and no conflicting managed `.gui` files in `Override/`.
    #[default]
    None,
    /// All suite-managed `.gui` files exist on disk and match their recorded target hashes
    /// (or are listed in a valid legacy prose marker).
    Installed { width: u32, height: u32 },
    /// A valid suite marker exists, no foreign conflict is present, and one or more managed
    /// `.gui` files are missing or still hold a prior hash from an interrupted update.
    Incomplete { width: u32, height: u32, missing: Vec<String> },
    /// One or more managed `.gui` files on disk are not verified as suite-owned.
    ForeignConflict { files: Vec<String>, has_suite_files: bool },
}

impl OverrideHudStatus {
    /// Returns `true` when `Override/` contains suite-owned files (verified `.gui` files and/or a
    /// valid suite marker) that **Full Undo** can remove.
    pub fn has_suite_files(&self) -> bool {
        match self {
            Self::None => false,
            Self::Installed { .. } | Self::Incomplete { .. } => true,
            Self::ForeignConflict { has_suite_files, .. } => *has_suite_files,
        }
    }
}

/// Pre-validated in-memory **Override HUD** transaction ready to commit via
/// [`OverrideStore::commit_install`].
pub struct HudPlan {
    kind: HudPlanKind,
}

struct PriorSuiteInstall {
    prev_files: Vec<(String, String)>,
}

enum HudPlanKind {
    RemoveBuiltin {
        width: u32,
        height: u32,
    },
    Install {
        width: u32,
        height: u32,
        generated: GeneratedHud,
        prior: Option<PriorSuiteInstall>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudCommit {
    Installed { width: u32, height: u32 },
    RemovedForBuiltin { width: u32, height: u32, removed_any: bool },
}

/// Game-root-scoped, crash-safe store owning `Override/` path resolution, structured SHA-256
/// marker persistence, and atomic `.gui` replacement (ADR-0003).
#[derive(Clone, Debug)]
pub struct OverrideStore {
    override_dir: PathBuf,
}

#[derive(Clone, Debug)]
struct V1FileEntry {
    name: String,
    target_hash: String,
}

#[derive(Clone, Debug)]
struct V1Marker {
    width: u32,
    height: u32,
    files: Vec<V1FileEntry>,
    prev_files: Vec<(String, String)>,
}

impl V1Marker {
    fn matches_prev_hash(&self, name: &str, hash: &str) -> bool {
        self.prev_files
            .iter()
            .any(|(pn, ph)| pn.eq_ignore_ascii_case(name) && ph == hash)
    }

    fn matches_any_hash(&self, name: &str, hash: &str) -> bool {
        self.files
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case(name) && f.target_hash == hash)
            || self.matches_prev_hash(name, hash)
    }
}

#[derive(Clone, Debug)]
struct LegacyMarker {
    width: u32,
    height: u32,
    files: Vec<String>,
}

#[derive(Clone, Debug)]
enum MarkerState {
    Absent,
    Corrupt,
    Legacy(LegacyMarker),
    V1(V1Marker),
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl OverrideStore {
    /// Creates an [`OverrideStore`] scoped to a **Game Installation** root directory.
    pub fn new(game_root: impl AsRef<Path>) -> Self {
        Self { override_dir: game_root.as_ref().join("Override") }
    }

    fn marker_path(&self) -> PathBuf {
        self.override_dir.join(MARKER_FILE)
    }

    fn resolve_existing_file(&self, name: &str) -> Option<PathBuf> {
        let exact = self.override_dir.join(name);
        if fs::symlink_metadata(&exact).is_ok() {
            return Some(exact);
        }
        let entries = fs::read_dir(&self.override_dir).ok()?;
        for entry in entries.flatten() {
            if let Some(fname) = entry.file_name().to_str() {
                if fname.eq_ignore_ascii_case(name) {
                    return Some(entry.path());
                }
            }
        }
        None
    }

    fn read_marker(&self) -> MarkerState {
        let path = self.marker_path();
        if fs::symlink_metadata(&path).is_err() {
            return MarkerState::Absent;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            return MarkerState::Corrupt;
        };
        parse_marker(&text)
    }

    /// Inspects `Override/` on disk, verifying file existence and SHA-256 hashes.
    pub fn status(&self) -> OverrideHudStatus {
        let marker = self.read_marker();
        self.status_for_marker(&marker)
    }

    fn status_for_marker(&self, marker: &MarkerState) -> OverrideHudStatus {
        match marker {
            MarkerState::Absent | MarkerState::Corrupt => {
                let foreign = self.existing_managed_files();
                if foreign.is_empty() {
                    OverrideHudStatus::None
                } else {
                    OverrideHudStatus::ForeignConflict { files: foreign, has_suite_files: false }
                }
            }
            MarkerState::Legacy(m) => self.legacy_status(m),
            MarkerState::V1(m) => self.v1_status(m),
        }
    }

    fn legacy_status(&self, m: &LegacyMarker) -> OverrideHudStatus {
        let mut missing = Vec::new();
        let mut conflicts = Vec::new();
        for f in &m.files {
            match self.resolve_existing_file(f) {
                None => missing.push(f.clone()),
                Some(path) if !path.is_file() => conflicts.push(f.clone()),
                Some(_) => {}
            }
        }
        for &managed in &MANAGED_HUD_FILES {
            if !m.files.iter().any(|f| f.eq_ignore_ascii_case(managed))
                && self.resolve_existing_file(managed).is_some()
            {
                conflicts.push(managed.to_string());
            }
        }
        if !conflicts.is_empty() {
            OverrideHudStatus::ForeignConflict { files: conflicts, has_suite_files: true }
        } else if !missing.is_empty() {
            OverrideHudStatus::Incomplete { width: m.width, height: m.height, missing }
        } else {
            OverrideHudStatus::Installed { width: m.width, height: m.height }
        }
    }

    fn existing_managed_files(&self) -> Vec<String> {
        MANAGED_HUD_FILES
            .iter()
            .filter(|name| self.resolve_existing_file(name).is_some())
            .map(|name| (*name).to_string())
            .collect()
    }

    fn v1_status(&self, m: &V1Marker) -> OverrideHudStatus {
        let mut missing = Vec::new();
        let mut conflicts = Vec::new();
        for f in &m.files {
            match self.resolve_existing_file(&f.name) {
                None => missing.push(f.name.clone()),
                Some(path) => match sha256_file(&path) {
                    Ok(hash) if hash == f.target_hash => {}
                    Ok(hash) if m.matches_prev_hash(&f.name, &hash) => missing.push(f.name.clone()),
                    _ => conflicts.push(f.name.clone()),
                },
            }
        }
        for &managed in &MANAGED_HUD_FILES {
            if !m.files.iter().any(|f| f.name.eq_ignore_ascii_case(managed)) {
                if let Some(path) = self.resolve_existing_file(managed) {
                    let is_prev_ours = matches!(
                        sha256_file(&path),
                        Ok(ref hash) if m.matches_prev_hash(managed, hash)
                    );
                    if !is_prev_ours {
                        conflicts.push(managed.to_string());
                    }
                }
            }
        }
        if !conflicts.is_empty() {
            OverrideHudStatus::ForeignConflict { files: conflicts, has_suite_files: true }
        } else if !missing.is_empty() {
            OverrideHudStatus::Incomplete { width: m.width, height: m.height, missing }
        } else {
            OverrideHudStatus::Installed { width: m.width, height: m.height }
        }
    }

    /// Validates `Override/` ownership in pre-flight and obtains HUD/tooltip bytes in memory
    /// without touching disk.
    pub fn plan_install(
        &self,
        width: u32,
        height: u32,
        generate_hud: impl FnOnce() -> Result<GeneratedHud, String>,
    ) -> Result<HudPlan, String> {
        if has_builtin_hud(width, height) {
            return Ok(HudPlan { kind: HudPlanKind::RemoveBuiltin { width, height } });
        }
        let marker_state = self.read_marker();
        let status = self.status_for_marker(&marker_state);
        if let OverrideHudStatus::ForeignConflict { files, .. } = status {
            return Err(format!(
                "Override/ already has {} from another mod. Move it away first if you want this Override HUD.",
                files.join(", ")
            ));
        }
        let prior = match marker_state {
            MarkerState::Absent | MarkerState::Corrupt => None,
            MarkerState::Legacy(_) | MarkerState::V1(_) => {
                let mut prev_files = Vec::new();
                for &managed in &MANAGED_HUD_FILES {
                    if let Some(path) = self.resolve_existing_file(managed) {
                        let hash = sha256_file(&path)?;
                        prev_files.push((managed.to_string(), hash));
                    }
                }
                Some(PriorSuiteInstall { prev_files })
            }
        };
        let generated = generate_hud()?;
        Ok(HudPlan { kind: HudPlanKind::Install { width, height, generated, prior } })
    }

    /// Commits a pre-validated [`HudPlan`] into `Override/` using atomic `.tmp` + `sync_all` +
    /// `rename` replacement.
    pub fn commit_install(&self, plan: &HudPlan) -> Result<HudCommit, String> {
        match &plan.kind {
            HudPlanKind::RemoveBuiltin { width, height } => {
                let removed_any = self.remove_ours()?;
                Ok(HudCommit::RemovedForBuiltin { width: *width, height: *height, removed_any })
            }
            HudPlanKind::Install { width, height, generated, prior } => {
                fs::create_dir_all(&self.override_dir)
                    .map_err(|e| format!("Couldn't create Override: {e}"))?;
                let hud_hash = sha256_bytes(&generated.hud_bytes);
                let tip_hash = sha256_bytes(&generated.tooltip_bytes);

                let hud_tmp = stage_temp_file(&self.override_dir, HUD_FILE, &generated.hud_bytes)?;
                let tip_tmp = match stage_temp_file(&self.override_dir, TOOLTIP_FILE, &generated.tooltip_bytes) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = fs::remove_file(&hud_tmp);
                        return Err(e);
                    }
                };

                let final_marker = format_v1_marker(*width, *height, &hud_hash, &tip_hash, &[]);
                let hud_dst = self.override_dir.join(HUD_FILE);
                let tip_dst = self.override_dir.join(TOOLTIP_FILE);

                match prior {
                    None => {
                        // Fresh install: write v1 marker before placing .gui files; roll back on rename error.
                        if let Err(e) = write_atomic_in_dir(&self.override_dir, MARKER_FILE, final_marker.as_bytes()) {
                            let _ = fs::remove_file(&hud_tmp);
                            let _ = fs::remove_file(&tip_tmp);
                            return Err(e);
                        }
                        if let Err(e) = fs::rename(&hud_tmp, &hud_dst) {
                            let _ = fs::remove_file(&hud_tmp);
                            let _ = fs::remove_file(&tip_tmp);
                            let _ = fs::remove_file(self.marker_path());
                            return Err(format!("Couldn't write {HUD_FILE}: {e}"));
                        }
                        if let Err(e) = fs::rename(&tip_tmp, &tip_dst) {
                            let _ = fs::remove_file(&tip_tmp);
                            let rolled_back_hud = match fs::remove_file(&hud_dst) {
                                Ok(()) => true,
                                Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
                                Err(_) => false,
                            };
                            if rolled_back_hud {
                                let _ = fs::remove_file(self.marker_path());
                            }
                            return Err(format!("Couldn't write {TOOLTIP_FILE}: {e}"));
                        }
                    }
                    Some(prior) => {
                        // Update over existing suite install: write transitional marker covering both
                        // prior and target hashes, swap both .gui files, then finalize clean v1 marker.
                        let transitional_prev: Vec<(String, String)> = prior
                            .prev_files
                            .iter()
                            .filter(|(name, hash)| {
                                let target = if name.eq_ignore_ascii_case(HUD_FILE) {
                                    hud_hash.as_str()
                                } else if name.eq_ignore_ascii_case(TOOLTIP_FILE) {
                                    tip_hash.as_str()
                                } else {
                                    ""
                                };
                                hash != target
                            })
                            .cloned()
                            .collect();
                        let transitional_marker =
                            format_v1_marker(*width, *height, &hud_hash, &tip_hash, &transitional_prev);
                        if let Err(e) =
                            write_atomic_in_dir(&self.override_dir, MARKER_FILE, transitional_marker.as_bytes())
                        {
                            let _ = fs::remove_file(&hud_tmp);
                            let _ = fs::remove_file(&tip_tmp);
                            return Err(e);
                        }
                        if let Err(e) = fs::rename(&hud_tmp, &hud_dst) {
                            let _ = fs::remove_file(&hud_tmp);
                            let _ = fs::remove_file(&tip_tmp);
                            return Err(format!("Couldn't write {HUD_FILE}: {e}"));
                        }
                        if let Err(e) = fs::rename(&tip_tmp, &tip_dst) {
                            let _ = fs::remove_file(&tip_tmp);
                            return Err(format!("Couldn't write {TOOLTIP_FILE}: {e}"));
                        }
                        write_atomic_in_dir(&self.override_dir, MARKER_FILE, final_marker.as_bytes())?;
                    }
                }

                Ok(HudCommit::Installed { width: *width, height: *height })
            }
        }
    }

    /// Removes verified suite-owned **Override HUD** files before removing the marker, leaving
    /// foreign-modified `.gui` files and the `Override/` directory intact.
    pub fn remove_ours(&self) -> Result<bool, String> {
        match self.read_marker() {
            MarkerState::Absent => Ok(false),
            MarkerState::Corrupt => {
                if !self.existing_managed_files().is_empty() {
                    return Ok(false);
                }
                let marker = self.marker_path();
                if marker.is_file() {
                    fs::remove_file(&marker).map_err(|e| format!("Couldn't remove {MARKER_FILE}: {e}"))?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            MarkerState::Legacy(m) => {
                let mut removed_any = false;
                for name in &m.files {
                    if let Some(path) = self.resolve_existing_file(name) {
                        if path.is_file() {
                            fs::remove_file(&path).map_err(|e| format!("Couldn't remove {name}: {e}"))?;
                            removed_any = true;
                        }
                    }
                }
                let marker = self.marker_path();
                if fs::symlink_metadata(&marker).is_ok() {
                    fs::remove_file(&marker).map_err(|e| format!("Couldn't remove {MARKER_FILE}: {e}"))?;
                    removed_any = true;
                }
                Ok(removed_any)
            }
            MarkerState::V1(m) => {
                let mut names: Vec<String> = m.files.iter().map(|f| f.name.clone()).collect();
                for (pn, _) in &m.prev_files {
                    if !names.iter().any(|n| n.eq_ignore_ascii_case(pn)) {
                        names.push(pn.clone());
                    }
                }
                let mut removed_any = false;
                for name in &names {
                    if let Some(path) = self.resolve_existing_file(name) {
                        if matches!(sha256_file(&path), Ok(ref hash) if m.matches_any_hash(name, hash)) {
                            fs::remove_file(&path).map_err(|e| format!("Couldn't remove {name}: {e}"))?;
                            removed_any = true;
                        }
                    }
                }
                let marker = self.marker_path();
                if fs::symlink_metadata(&marker).is_ok() {
                    fs::remove_file(&marker).map_err(|e| format!("Couldn't remove {MARKER_FILE}: {e}"))?;
                    removed_any = true;
                }
                Ok(removed_any)
            }
        }
    }
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("Couldn't read {}: {e}", path.display()))?;
    Ok(sha256_bytes(&bytes))
}

fn format_v1_marker(
    width: u32,
    height: u32,
    hud_hash: &str,
    tip_hash: &str,
    prev_files: &[(String, String)],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let header = if prev_files.is_empty() {
        "# Managed by KotOR Patcher Suite — removed by Full Undo."
    } else {
        "# Managed by KotOR Patcher Suite — update in progress; removed by Full Undo."
    };
    let _ = writeln!(&mut out, "{header}");
    let _ = writeln!(&mut out, "version=1");
    let _ = writeln!(&mut out, "width={width}");
    let _ = writeln!(&mut out, "height={height}");
    let _ = writeln!(&mut out, "file={HUD_FILE}:{hud_hash}");
    let _ = writeln!(&mut out, "file={TOOLTIP_FILE}:{tip_hash}");
    for (name, hash) in prev_files {
        let _ = writeln!(&mut out, "prev_file={name}:{hash}");
    }
    out
}

fn is_valid_gui_filename(name: &str) -> bool {
    if name.is_empty()
        || name != name.trim()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains("..")
        || name.contains(':')
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".gui") || lower.len() <= 4 {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(c)) if c == name) && comps.next().is_none()
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_marker(text: &str) -> MarkerState {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(first) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return MarkerState::Corrupt;
    };
    if first.starts_with('#') || first.contains('=') {
        parse_v1_marker(text)
    } else {
        parse_legacy_marker(text)
    }
}

fn parse_legacy_marker(text: &str) -> MarkerState {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return MarkerState::Corrupt;
    };
    let Some((width, height)) = parse_resolution_token_in_line(header) else {
        return MarkerState::Corrupt;
    };
    let mut files: Vec<String> = Vec::new();
    for line in lines {
        if !is_valid_gui_filename(line) {
            return MarkerState::Corrupt;
        }
        if !files.iter().any(|f| f.eq_ignore_ascii_case(line)) {
            files.push(line.to_string());
        }
    }
    if files.is_empty() {
        return MarkerState::Corrupt;
    }
    MarkerState::Legacy(LegacyMarker { width, height, files })
}

fn parse_resolution_token_in_line(line: &str) -> Option<(u32, u32)> {
    for raw in line.split_whitespace() {
        let token = raw
            .trim_start_matches(|c: char| matches!(c, '(' | '['))
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | ')' | ']'));
        let sep = if token.contains('×') {
            '×'
        } else if token.contains('X') {
            'X'
        } else if token.contains('x') {
            'x'
        } else {
            continue;
        };
        let Some((w_str, h_str)) = token.split_once(sep) else { continue };
        if w_str.is_empty()
            || h_str.is_empty()
            || !w_str.bytes().all(|b| b.is_ascii_digit())
            || !h_str.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        if let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>()) {
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
    }
    None
}

fn parse_v1_marker(text: &str) -> MarkerState {
    let mut version: Option<u32> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut files: Vec<V1FileEntry> = Vec::new();
    let mut prev_files: Vec<(String, String)> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            return MarkerState::Corrupt;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "version" => {
                if version.is_some() || val != "1" {
                    return MarkerState::Corrupt;
                }
                version = Some(1);
            }
            "width" => {
                if width.is_some() {
                    return MarkerState::Corrupt;
                }
                let Ok(w) = val.parse::<u32>() else { return MarkerState::Corrupt };
                if w == 0 {
                    return MarkerState::Corrupt;
                }
                width = Some(w);
            }
            "height" => {
                if height.is_some() {
                    return MarkerState::Corrupt;
                }
                let Ok(h) = val.parse::<u32>() else { return MarkerState::Corrupt };
                if h == 0 {
                    return MarkerState::Corrupt;
                }
                height = Some(h);
            }
            "file" => {
                let Some((name, hash)) = val.split_once(':') else {
                    return MarkerState::Corrupt;
                };
                if !is_valid_gui_filename(name) || !is_valid_sha256_hex(hash) {
                    return MarkerState::Corrupt;
                }
                if files.iter().any(|f| f.name.eq_ignore_ascii_case(name)) {
                    return MarkerState::Corrupt;
                }
                files.push(V1FileEntry { name: name.to_string(), target_hash: hash.to_ascii_lowercase() });
            }
            "prev_file" => {
                let Some((name, hash)) = val.split_once(':') else {
                    return MarkerState::Corrupt;
                };
                if !is_valid_gui_filename(name) || !is_valid_sha256_hex(hash) {
                    return MarkerState::Corrupt;
                }
                prev_files.push((name.to_string(), hash.to_ascii_lowercase()));
            }
            _ => return MarkerState::Corrupt,
        }
    }

    match (version, width, height) {
        (Some(1), Some(w), Some(h)) if !files.is_empty() => {
            MarkerState::V1(V1Marker { width: w, height: h, files, prev_files })
        }
        _ => MarkerState::Corrupt,
    }
}

fn stage_temp_file(dir: &Path, target_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{target_name}.{pid}.{seq}.tmp"));
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Couldn't create temporary file for {target_name}: {e}")),
        }
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Couldn't write temporary file for {target_name}: {e}"));
    }
    Ok(tmp)
}

fn write_atomic_in_dir(dir: &Path, target_name: &str, bytes: &[u8]) -> Result<(), String> {
    let tmp = stage_temp_file(dir, target_name, bytes)?;
    let dst = dir.join(target_name);
    if let Err(e) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Couldn't write {target_name}: {e}"));
    }
    Ok(())
}

fn u32_at(d: &[u8], at: usize) -> Result<u32, String> {
    let end = at.checked_add(4).ok_or_else(|| "A game file is cut short.".to_string())?;
    d.get(at..end)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "A game file is cut short.".to_string())
}

fn u16_at(d: &[u8], at: usize) -> Result<u16, String> {
    let end = at.checked_add(2).ok_or_else(|| "A game file is cut short.".to_string())?;
    d.get(at..end)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "A game file is cut short.".to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_hud_dir(label: &str) -> PathBuf {
        let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-hud-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes a synthetic `chitin.key` and one or more `.bif` archives containing GUI resources.
    /// Each entry in `bifs` is `(relative_bif_path, &[(resref, res_type, payload)])`.
    pub(crate) fn write_key_and_bifs_typed(
        game: &Path,
        bifs: &[(&str, &[(&str, u16, &[u8])])],
    ) {
        let mut bif_sizes: Vec<u32> = Vec::with_capacity(bifs.len());
        let mut key_entries: Vec<(&str, u16, u32)> = Vec::new();

        for (bif_idx, &(rel_path, resources)) in bifs.iter().enumerate() {
            let var_off = 20u32;
            let mut data_off = var_off + (resources.len() * 16) as u32;
            let mut bif = Vec::new();
            bif.extend_from_slice(b"BIFFV1  ");
            bif.extend_from_slice(&(resources.len() as u32).to_le_bytes());
            bif.extend_from_slice(&0u32.to_le_bytes());
            bif.extend_from_slice(&var_off.to_le_bytes());
            for (res_idx, &(resref, res_type, blob)) in resources.iter().enumerate() {
                let res_id = ((bif_idx as u32) << 20) | (res_idx as u32);
                bif.extend_from_slice(&(res_idx as u32).to_le_bytes());
                bif.extend_from_slice(&data_off.to_le_bytes());
                bif.extend_from_slice(&(blob.len() as u32).to_le_bytes());
                bif.extend_from_slice(&u32::from(res_type).to_le_bytes());
                data_off += blob.len() as u32;
                key_entries.push((resref, res_type, res_id));
            }
            for &(_, _, blob) in resources {
                bif.extend_from_slice(blob);
            }
            let full_path = game.join(rel_path.replace('\\', "/"));
            if let Some(parent) = full_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full_path, &bif).unwrap();
            bif_sizes.push(bif.len() as u32);
        }

        let name_blobs: Vec<Vec<u8>> = bifs
            .iter()
            .map(|(p, _)| {
                let mut v = p.as_bytes().to_vec();
                v.push(0);
                v
            })
            .collect();

        let file_off = 24u32;
        let names_start = file_off + (bifs.len() * 12) as u32;
        let mut name_offs = Vec::with_capacity(bifs.len());
        let mut cur_name_off = names_start;
        for nb in &name_blobs {
            name_offs.push(cur_name_off);
            cur_name_off += nb.len() as u32;
        }
        let key_off = cur_name_off;

        let mut key = Vec::new();
        key.extend_from_slice(b"KEY V1  ");
        key.extend_from_slice(&(bifs.len() as u32).to_le_bytes());
        key.extend_from_slice(&(key_entries.len() as u32).to_le_bytes());
        key.extend_from_slice(&file_off.to_le_bytes());
        key.extend_from_slice(&key_off.to_le_bytes());
        for i in 0..bifs.len() {
            key.extend_from_slice(&bif_sizes[i].to_le_bytes());
            key.extend_from_slice(&name_offs[i].to_le_bytes());
            key.extend_from_slice(&(name_blobs[i].len() as u16).to_le_bytes());
            key.extend_from_slice(&1u16.to_le_bytes());
        }
        for nb in &name_blobs {
            key.extend_from_slice(nb);
        }
        for &(resref, res_type, res_id) in &key_entries {
            let mut raw = [0u8; 16];
            raw[..resref.len()].copy_from_slice(resref.as_bytes());
            key.extend_from_slice(&raw);
            key.extend_from_slice(&res_type.to_le_bytes());
            key.extend_from_slice(&res_id.to_le_bytes());
        }
        fs::write(game.join("chitin.key"), &key).unwrap();
    }

    /// Writes a synthetic `chitin.key` and `.bif` archives containing GUI resources (`RESTYPE_GUI`).
    pub(crate) fn write_key_and_bifs(game: &Path, bifs: &[(&str, &[(&str, &[u8])])]) {
        let typed_owned: Vec<(&str, Vec<(&str, u16, &[u8])>)> = bifs
            .iter()
            .map(|&(path, entries)| {
                let v = entries.iter().map(|&(r, b)| (r, RESTYPE_GUI, b)).collect();
                (path, v)
            })
            .collect();
        let typed_refs: Vec<(&str, &[(&str, u16, &[u8])])> =
            typed_owned.iter().map(|(p, v)| (*p, v.as_slice())).collect();
        write_key_and_bifs_typed(game, &typed_refs);
    }

    /// Writes minimal valid `chitin.key` and `data/gui.bif` containing `mipc28x6`, `mipc216x12`, and `tooltip6X4`.
    pub(crate) fn write_synthetic_gui_archives(game: &Path) {
        let base = minimal_gui_gff(
            [0, 0, 800, 600],
            &[("LBL_PORTRAIT", [10, 10, 80, 80]), ("BTN_ACTION", [700, 520, 80, 60])],
        );
        let wide = minimal_gui_gff(
            [0, 0, 1600, 1200],
            &[("LBL_PORTRAIT", [10, 10, 80, 80]), ("BTN_ACTION", [1500, 1120, 80, 60])],
        );
        let tooltip = minimal_gui_gff([0, 0, 800, 600], &[]);
        write_key_and_bifs(
            game,
            &[(
                r"data\gui.bif",
                &[
                    (HUD_BASE, base.as_slice()),
                    (HUD_WIDE_REFERENCE, wide.as_slice()),
                    (TOOLTIP_BASE, tooltip.as_slice()),
                ],
            )],
        );
    }

    /// Builds a minimal valid GFF V3.2 `GUI ` buffer with root `EXTENT` and optional `CONTROLS`.
    pub(crate) fn minimal_gui_gff(root_rect: [i32; 4], controls: &[(&str, [i32; 4])]) -> Vec<u8> {
        let labels: [&str; 7] = ["EXTENT", "LEFT", "TOP", "WIDTH", "HEIGHT", "CONTROLS", "TAG"];
        let mut structs: Vec<(u32, u32, u32)> = Vec::new();
        let mut fields: Vec<(u32, u32, u32)> = Vec::new();
        let mut field_data: Vec<u8> = Vec::new();
        let mut field_indices: Vec<u32> = Vec::new();
        let mut list_indices: Vec<u32> = Vec::new();

        let push_extent_struct = |rect: [i32; 4],
                                  structs: &mut Vec<(u32, u32, u32)>,
                                  fields: &mut Vec<(u32, u32, u32)>,
                                  field_indices: &mut Vec<u32>|
         -> u32 {
            let si = structs.len() as u32;
            let idx_byte_off = (field_indices.len() * 4) as u32;
            for (i, val) in rect.iter().enumerate() {
                let fi = fields.len() as u32;
                fields.push((GFF_INT, (i + 1) as u32, *val as u32));
                field_indices.push(fi);
            }
            structs.push((0, idx_byte_off, 4));
            si
        };

        // Reserve slot 0 for the root struct.
        structs.push((0xFFFF_FFFF, 0, 0));
        let root_ext_si = push_extent_struct(root_rect, &mut structs, &mut fields, &mut field_indices);

        if controls.is_empty() {
            let fi = fields.len() as u32;
            fields.push((GFF_STRUCT, 0, root_ext_si));
            structs[0] = (0xFFFF_FFFF, fi, 1);
        } else {
            let mut child_sis = Vec::with_capacity(controls.len());
            for &(tag, rect) in controls {
                let child_si = structs.len() as u32;
                structs.push((0, 0, 0));
                let ext_si = push_extent_struct(rect, &mut structs, &mut fields, &mut field_indices);

                let str_off = field_data.len() as u32;
                field_data.extend_from_slice(&(tag.len() as u32).to_le_bytes());
                field_data.extend_from_slice(tag.as_bytes());

                let idx_byte_off = (field_indices.len() * 4) as u32;
                let fi_tag = fields.len() as u32;
                fields.push((GFF_CEXOSTRING, 6, str_off));
                field_indices.push(fi_tag);
                let fi_ext = fields.len() as u32;
                fields.push((GFF_STRUCT, 0, ext_si));
                field_indices.push(fi_ext);
                structs[child_si as usize] = (0, idx_byte_off, 2);
                child_sis.push(child_si);
            }

            let list_off = (list_indices.len() * 4) as u32;
            list_indices.push(child_sis.len() as u32);
            list_indices.extend(child_sis);

            let root_idx_off = (field_indices.len() * 4) as u32;
            let fi_ext = fields.len() as u32;
            fields.push((GFF_STRUCT, 0, root_ext_si));
            field_indices.push(fi_ext);
            let fi_ctrls = fields.len() as u32;
            fields.push((GFF_LIST, 5, list_off));
            field_indices.push(fi_ctrls);
            structs[0] = (0xFFFF_FFFF, root_idx_off, 2);
        }

        let struct_off = 56u32;
        let field_off = struct_off + (structs.len() * 12) as u32;
        let label_off = field_off + (fields.len() * 12) as u32;
        let field_data_off = label_off + (labels.len() * 16) as u32;
        let field_idx_off = field_data_off + field_data.len() as u32;
        let list_idx_off = field_idx_off + (field_indices.len() * 4) as u32;

        let mut out = Vec::new();
        out.extend_from_slice(b"GUI V3.2");
        for v in [
            struct_off,
            structs.len() as u32,
            field_off,
            fields.len() as u32,
            label_off,
            labels.len() as u32,
            field_data_off,
            field_data.len() as u32,
            field_idx_off,
            (field_indices.len() * 4) as u32,
            list_idx_off,
            (list_indices.len() * 4) as u32,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for (ty, data, cnt) in structs {
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&data.to_le_bytes());
            out.extend_from_slice(&cnt.to_le_bytes());
        }
        for (ty, lbl, data) in fields {
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&lbl.to_le_bytes());
            out.extend_from_slice(&data.to_le_bytes());
        }
        for lbl in labels {
            let mut buf = [0u8; 16];
            buf[..lbl.len()].copy_from_slice(lbl.as_bytes());
            out.extend_from_slice(&buf);
        }
        out.extend_from_slice(&field_data);
        for i in field_indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
        for i in list_indices {
            out.extend_from_slice(&i.to_le_bytes());
        }
        out
    }

    #[test]
    fn from_gff_and_generate_place_anchored_controls_and_round_trip_valid_gffs() {
        // Synthetic 800x600 base and 1600x1200 wide reference exercising:
        // - top-left pinned (0, 0, 0, 0)
        // - bottom-right pinned (1, 1, 0, 0) with 1px noise to exercise quantisation
        // - bottom-center pinned (0.5, 1, 0, 0)
        // - full-stretch panel (0, 0, 1, 1)
        // - control only present in base (defaults to top-left pinned)
        let base = minimal_gui_gff(
            [0, 0, 800, 600],
            &[
                ("BTN_MINIMAP", [8, 8, 118, 118]),
                ("BTN_ACTION", [617, 512, 175, 26]),
                ("LBL_CENTER", [332, 508, 131, 90]),
                ("LBL_STRETCH", [3, 129, 794, 333]),
                ("LBL_BASE_ONLY", [20, 40, 50, 30]),
            ],
        );
        let wide = minimal_gui_gff(
            [0, 0, 1600, 1200],
            &[
                ("BTN_MINIMAP", [10, 8, 118, 118]),
                ("BTN_ACTION", [1418, 1114, 175, 26]),
                ("LBL_CENTER", [731, 1108, 131, 90]),
                ("LBL_STRETCH", [3, 129, 1594, 933]),
            ],
        );
        let tooltip = minimal_gui_gff([0, 0, 800, 600], &[]);

        let template = HudTemplate::from_gff(&base, &wide, &tooltip, &[]).unwrap();
        let generated = template.generate(1920, 1080).unwrap();

        assert_eq!(generated.hud_bytes.len(), base.len());
        assert_eq!(generated.tooltip_bytes.len(), tooltip.len());

        // Round-trip verify generated HUD and tooltip GFFs purely through HudTemplate::from_gff + preview
        let same_size = minimal_gui_gff([0, 0, 1920, 1080], &[]);
        let slightly_wider_only = minimal_gui_gff([0, 0, 1921, 1080], &[]);
        let slightly_taller_only = minimal_gui_gff([0, 0, 1920, 1081], &[]);
        let slightly_larger = minimal_gui_gff([0, 0, 1921, 1081], &[]);

        // Proves generated.hud_bytes root EXTENT is strictly [0, 0, 1920, 1080]
        assert!(HudTemplate::from_gff(&generated.hud_bytes, &same_size, &generated.tooltip_bytes, &[]).is_err());
        assert!(HudTemplate::from_gff(&generated.hud_bytes, &slightly_wider_only, &generated.tooltip_bytes, &[]).is_err());
        assert!(HudTemplate::from_gff(&generated.hud_bytes, &slightly_taller_only, &generated.tooltip_bytes, &[]).is_err());
        let hud_roundtrip =
            HudTemplate::from_gff(&generated.hud_bytes, &slightly_larger, &generated.tooltip_bytes, &[]).unwrap();

        let fallback = hud_roundtrip.preview(999, 777, false);
        let rect_of = |tag: &str| {
            fallback
                .controls
                .iter()
                .find(|c| c.tag == tag)
                .map(|c| c.rect)
                .expect(tag)
        };
        assert_eq!(rect_of("BTN_MINIMAP"), [8, 8, 118, 118]);
        assert_eq!(rect_of("BTN_ACTION"), [1737, 992, 175, 26]);
        assert_eq!(rect_of("LBL_CENTER"), [892, 988, 131, 90]);
        assert_eq!(rect_of("LBL_STRETCH"), [3, 129, 1914, 813]);
        assert_eq!(rect_of("LBL_BASE_ONLY"), [20, 40, 50, 30]);

        // Proves generated.tooltip_bytes root EXTENT is strictly [0, 0, 1920, 1080]
        assert!(HudTemplate::from_gff(&generated.tooltip_bytes, &slightly_wider_only, &tooltip, &[]).is_err());
        assert!(HudTemplate::from_gff(&generated.tooltip_bytes, &slightly_taller_only, &tooltip, &[]).is_err());
        assert!(HudTemplate::from_gff(&generated.tooltip_bytes, &slightly_larger, &tooltip, &[]).is_ok());

        // Zero dimensions fail cleanly
        assert!(template.generate(0, 1080).is_err());
        assert!(template.generate(1920, 0).is_err());
    }

    #[test]
    fn preview_handles_builtin_native_vs_fallback_original_fallback_filtering_and_classification() {
        let base = minimal_gui_gff(
            [0, 0, 800, 600],
            &[
                ("BTN_MINIMAP", [8, 8, 118, 118]),
                ("TB_PAUSE", [700, 520, 80, 60]),
                ("LBL_PORTRAIT", [10, 500, 80, 80]),
                ("LBL_MAP_FRAME", [4, 4, 126, 126]),
                ("LBL_MAP", [0, 0, 100, 100]),
                ("LBL_ARROW_MARGIN_L", [0, 200, 16, 16]),
                ("LBL_CMBTMSG_1", [100, 100, 200, 40]),
                ("LBL_CMBTMODE_BG", [50, 50, 60, 60]),
            ],
        );
        // Distinct 1600x1200 layout (note BTN_MINIMAP has custom native width 130 so native != anchor-placed)
        let wide = minimal_gui_gff(
            [0, 0, 1600, 1200],
            &[
                ("BTN_MINIMAP", [12, 12, 130, 130]),
                ("TB_PAUSE", [1500, 1120, 80, 60]),
                ("LBL_PORTRAIT", [10, 1100, 80, 80]),
                ("LBL_MAP_FRAME", [4, 4, 126, 126]),
                ("LBL_MAP", [0, 0, 100, 100]),
            ],
        );
        // Optional native 1024x768 layout with hand-tuned coordinates distinct from anchor placement
        let builtin_1024 = minimal_gui_gff(
            [0, 0, 1024, 768],
            &[
                ("BTN_MINIMAP", [15, 16, 120, 120]),
                ("TB_PAUSE", [921, 685, 84, 62]),
                ("LBL_PORTRAIT", [14, 665, 80, 80]),
                ("LBL_CMBTMSG_2", [0, 0, 10, 10]),
            ],
        );
        let tooltip = minimal_gui_gff([0, 0, 800, 600], &[]);

        let template = HudTemplate::from_gff(&base, &wide, &tooltip, &[((1024, 768), &builtin_1024)]).unwrap();

        // Helper filtering & Button vs Panel classification at 800x600 (both Original & Suite)
        for patched in [false, true] {
            let p = template.preview(800, 600, patched);
            assert_eq!(p.canvas, (800, 600));
            assert_eq!(p.kind, PreviewLayoutKind::Builtin);
            let tags: Vec<&str> = p.controls.iter().map(|c| c.tag.as_str()).collect();
            assert!(!tags.contains(&"LBL_MAP"));
            assert!(!tags.contains(&"LBL_ARROW_MARGIN_L"));
            assert!(!tags.contains(&"LBL_CMBTMSG_1"));
            assert!(!tags.contains(&"LBL_CMBTMODE_BG"));
            assert!(tags.contains(&"LBL_MAP_FRAME"));

            let kind_of = |tag: &str| p.controls.iter().find(|c| c.tag == tag).unwrap().kind;
            assert_eq!(kind_of("BTN_MINIMAP"), ControlKind::Button);
            assert_eq!(kind_of("TB_PAUSE"), ControlKind::Button);
            assert_eq!(kind_of("LBL_PORTRAIT"), ControlKind::Panel);
            assert_eq!(kind_of("LBL_MAP_FRAME"), ControlKind::Panel);
        }

        // Built-in 1600x1200 uses full native GFF rects in BOTH Original Game and With Suite HUD modes
        for patched in [false, true] {
            let p = template.preview(1600, 1200, patched);
            assert_eq!(p.canvas, (1600, 1200));
            assert_eq!(p.kind, PreviewLayoutKind::Builtin);
            let minimap = p.controls.iter().find(|c| c.tag == "BTN_MINIMAP").unwrap();
            assert_eq!(minimap.rect, [12, 12, 130, 130]);
            assert!(!p.controls.iter().any(|c| c.tag == "LBL_MAP"));
        }

        // Optional built-in 1024x768 present -> uses exact native GFF rects in BOTH modes (with helpers filtered)
        for patched in [false, true] {
            let p = template.preview(1024, 768, patched);
            assert_eq!(p.canvas, (1024, 768));
            assert_eq!(p.kind, PreviewLayoutKind::Builtin);
            let pause = p.controls.iter().find(|c| c.tag == "TB_PAUSE").unwrap();
            assert_eq!(pause.rect, [921, 685, 84, 62]);
            assert_eq!(pause.kind, ControlKind::Button);
            assert!(!p.controls.iter().any(|c| c.tag == "LBL_CMBTMSG_2"));
        }

        // Optional built-in 1280x960 absent -> falls back to measured-anchor placement on 1280x960 canvas in BOTH modes
        for patched in [false, true] {
            let p = template.preview(1280, 960, patched);
            assert_eq!(p.canvas, (1280, 960));
            assert_eq!(p.kind, PreviewLayoutKind::Builtin);
            let pause = p.controls.iter().find(|c| c.tag == "TB_PAUSE").unwrap();
            // TB_PAUSE is bottom-right anchored (x=1, y=1, w=0, h=0): [700 + 480, 520 + 360, 80, 60]
            assert_eq!(pause.rect, [1180, 880, 80, 60]);
            let portrait = p.controls.iter().find(|c| c.tag == "LBL_PORTRAIT").unwrap();
            // LBL_PORTRAIT is bottom-left anchored (x=0, y=1, w=0, h=0): [10, 500 + 360, 80, 80]
            assert_eq!(portrait.rect, [10, 860, 80, 80]);
        }

        // Custom widescreen 2560x1440:
        // - Original Game (patched = false) -> OriginalFallback on 800x600 canvas with base controls
        let orig = template.preview(2560, 1440, false);
        assert_eq!(orig.canvas, (800, 600));
        assert_eq!(orig.kind, PreviewLayoutKind::OriginalFallback { requested: (2560, 1440) });
        assert_eq!(
            orig.controls.iter().find(|c| c.tag == "TB_PAUSE").unwrap().rect,
            [700, 520, 80, 60]
        );

        // - With Suite HUD (patched = true) -> Generated on 2560x1440 canvas with edge-anchored controls
        let generated_preview = template.preview(2560, 1440, true);
        assert_eq!(generated_preview.canvas, (2560, 1440));
        assert_eq!(generated_preview.kind, PreviewLayoutKind::Generated);
        assert_eq!(
            generated_preview.controls.iter().find(|c| c.tag == "TB_PAUSE").unwrap().rect,
            [2460, 1360, 80, 60]
        );
    }

    #[test]
    fn load_reads_required_and_optional_builtin_layouts_across_bifs_in_single_pass() {
        let dir = temp_hud_dir("load-full");
        let base = minimal_gui_gff([0, 0, 800, 600], &[("BTN_ACTION", [700, 520, 80, 60])]);
        let wide = minimal_gui_gff([0, 0, 1600, 1200], &[("BTN_ACTION", [1500, 1120, 80, 60])]);
        let tooltip = minimal_gui_gff([0, 0, 800, 600], &[]);
        let b1024 = minimal_gui_gff([0, 0, 1024, 768], &[("BTN_ACTION", [911, 677, 81, 61])]);
        let b1280x960 = minimal_gui_gff([0, 0, 1280, 960], &[("BTN_ACTION", [1166, 866, 82, 62])]);
        let b1280x1024 = minimal_gui_gff([0, 0, 1280, 1024], &[("BTN_ACTION", [1177, 933, 83, 63])]);

        // Spread across two BIFs, include mixed case and a non-GUI resref collision
        write_key_and_bifs_typed(
            &dir,
            &[
                (
                    r"data\gui.bif",
                    &[
                        ("mipc28x6", 2002, b"NOT_A_GUI_FILE"),
                        ("MIPC28X6", RESTYPE_GUI, &base),
                        ("mipc216x12", RESTYPE_GUI, &wide),
                        ("mipc210x7", RESTYPE_GUI, &b1024),
                    ],
                ),
                (
                    r"data\extra_gui.bif",
                    &[
                        ("Tooltip6x4", RESTYPE_GUI, &tooltip),
                        ("MIPC212X9", RESTYPE_GUI, &b1280x960),
                        ("mipc212x10", RESTYPE_GUI, &b1280x1024),
                    ],
                ),
            ],
        );

        let template = HudTemplate::load(&dir).unwrap();
        assert_eq!(template.preview(1024, 768, false).controls[0].rect, [911, 677, 81, 61]);
        assert_eq!(template.preview(1280, 960, true).controls[0].rect, [1166, 866, 82, 62]);
        assert_eq!(template.preview(1280, 1024, false).controls[0].rect, [1177, 933, 83, 63]);
        assert_eq!(template.preview(1600, 1200, false).controls[0].rect, [1500, 1120, 80, 60]);
        assert!(template.generate(2560, 1440).is_ok());
        let _ = fs::remove_dir_all(&dir);

        // Optional built-ins absent -> load still succeeds and falls back to anchor placement
        let dir_min = temp_hud_dir("load-minimal");
        write_synthetic_gui_archives(&dir_min);
        let min_tpl = HudTemplate::load(&dir_min).unwrap();
        let p = min_tpl.preview(1024, 768, false);
        assert_eq!(p.canvas, (1024, 768));
        assert_eq!(p.kind, PreviewLayoutKind::Builtin);
        assert_eq!(
            p.controls.iter().find(|c| c.tag == "BTN_ACTION").unwrap().rect,
            [924, 688, 80, 60]
        );
        let _ = fs::remove_dir_all(&dir_min);

        // Missing required resource -> fails fast with readable error
        let dir_missing = temp_hud_dir("load-missing");
        write_key_and_bifs(&dir_missing, &[(r"data\gui.bif", &[(HUD_BASE, &base), (HUD_WIDE_REFERENCE, &wide)])]);
        let err = HudTemplate::load(&dir_missing).unwrap_err();
        assert!(err.contains("tooltip6X4"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&dir_missing);
    }

    #[test]
    fn from_gff_and_load_reject_malformed_truncated_and_overflowing_inputs() {
        let valid_base = minimal_gui_gff([0, 0, 800, 600], &[("BTN_A", [10, 10, 20, 20])]);
        let valid_wide = minimal_gui_gff([0, 0, 1600, 1200], &[("BTN_A", [10, 10, 20, 20])]);
        let valid_tip = minimal_gui_gff([0, 0, 800, 600], &[]);

        // --- GFF hardening ---
        // Truncated header / bad magic
        assert!(HudTemplate::from_gff(&valid_base[..20], &valid_wide, &valid_tip, &[]).is_err());
        assert!(HudTemplate::from_gff(b"NOT_A_GUI_FILE_AT_ALL_0000000000000000000000000000000000", &valid_wide, &valid_tip, &[]).is_err());

        // struct_count == 0
        let mut zero_structs = valid_base.clone();
        zero_structs[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert!(HudTemplate::from_gff(&zero_structs, &valid_wide, &valid_tip, &[]).is_err());

        // Overflowing struct_count = u32::MAX (must fail fast without OOM)
        let mut overflow_structs = valid_base.clone();
        overflow_structs[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(HudTemplate::from_gff(&overflow_structs, &valid_wide, &valid_tip, &[]).is_err());

        // Overflowing CExoString length in field_data
        let mut bad_str = valid_base.clone();
        let field_data_off = u32::from_le_bytes(bad_str[32..36].try_into().unwrap()) as usize;
        bad_str[field_data_off..field_data_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(HudTemplate::from_gff(&bad_str, &valid_wide, &valid_tip, &[]).is_err());

        // Overflowing CONTROLS list count in list_indices
        let mut bad_list = valid_base.clone();
        let list_idx_off = u32::from_le_bytes(bad_list[48..52].try_into().unwrap()) as usize;
        bad_list[list_idx_off..list_idx_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(HudTemplate::from_gff(&bad_list, &valid_wide, &valid_tip, &[]).is_err());

        // Overflowing struct field count (must fail fast without OOM)
        let mut bad_field_cnt = valid_base.clone();
        // Root struct sits at offset 56; field_count is at 56 + 8..56 + 12
        bad_field_cnt[64..68].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(HudTemplate::from_gff(&bad_field_cnt, &valid_wide, &valid_tip, &[]).is_err());

        // Cyclic CONTROLS tree (root lists struct 0 as its own child)
        let mut cyclic = valid_base.clone();
        let list_idx_off = u32::from_le_bytes(cyclic[48..52].try_into().unwrap()) as usize;
        cyclic[list_idx_off + 4..list_idx_off + 8].copy_from_slice(&0u32.to_le_bytes());
        assert!(HudTemplate::from_gff(&cyclic, &valid_wide, &valid_tip, &[]).is_err());

        // Invalid dimensions (wide not larger than base, or zero base)
        let zero_root = minimal_gui_gff([0, 0, 0, 600], &[]);
        assert!(HudTemplate::from_gff(&zero_root, &valid_wide, &valid_tip, &[]).is_err());
        assert!(HudTemplate::from_gff(&valid_base, &valid_base, &valid_tip, &[]).is_err());

        // --- KEY hardening ---
        let dir = temp_hud_dir("malformed-archives");

        // Truncated chitin.key
        fs::write(dir.join("chitin.key"), b"KEY V1  short").unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Overflowing bif_count = u32::MAX (must fail fast without OOM)
        let mut bad_key = Vec::new();
        bad_key.extend_from_slice(b"KEY V1  ");
        bad_key.extend_from_slice(&u32::MAX.to_le_bytes()); // bif_count
        bad_key.extend_from_slice(&0u32.to_le_bytes());
        bad_key.extend_from_slice(&24u32.to_le_bytes());
        bad_key.extend_from_slice(&24u32.to_le_bytes());
        fs::write(dir.join("chitin.key"), &bad_key).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Overflowing key_count = u32::MAX
        bad_key[8..12].copy_from_slice(&0u32.to_le_bytes());
        bad_key[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(dir.join("chitin.key"), &bad_key).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Out-of-range BIF name span in chitin.key
        write_synthetic_gui_archives(&dir);
        let valid_key = fs::read(dir.join("chitin.key")).unwrap();
        let mut bad_name_off = valid_key.clone();
        // First BIF file entry sits at offset 24; name_off is at 24 + 4..24 + 8
        bad_name_off[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(dir.join("chitin.key"), &bad_name_off).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Key entry pointing to out-of-range BIF index (bits 20..32)
        let mut bad_bif_idx = valid_key.clone();
        let key_off = u32::from_le_bytes(bad_bif_idx[20..24].try_into().unwrap()) as usize;
        bad_bif_idx[key_off + 18..key_off + 22].copy_from_slice(&(99u32 << 20).to_le_bytes());
        fs::write(dir.join("chitin.key"), &bad_bif_idx).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Unsafe parent-traversal BIF path in chitin.key
        write_key_and_bifs(
            &dir,
            &[(
                r"..\escape.bif",
                &[
                    (HUD_BASE, valid_base.as_slice()),
                    (HUD_WIDE_REFERENCE, valid_wide.as_slice()),
                    (TOOLTIP_BASE, valid_tip.as_slice()),
                ],
            )],
        );
        let _ = fs::remove_file(dir.parent().unwrap().join("escape.bif"));
        assert!(HudTemplate::load(&dir).is_err());

        // --- BIF hardening ---
        // Start from valid archives then corrupt data/gui.bif
        write_synthetic_gui_archives(&dir);
        let valid_bif = fs::read(dir.join("data/gui.bif")).unwrap();

        // Truncated BIF header
        fs::write(dir.join("data/gui.bif"), b"BIFFV1  ").unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Overflowing var_count = u32::MAX (must fail fast without OOM)
        let mut overflow_var = valid_bif.clone();
        overflow_var[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(dir.join("data/gui.bif"), &overflow_var).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Matched resource entry claiming size = u32::MAX past EOF (must fail fast without OOM)
        let mut overflow_res_size = valid_bif.clone();
        // First resource entry sits at offset 20; its size field is at 20 + 8..20 + 12
        overflow_res_size[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(dir.join("data/gui.bif"), &overflow_res_size).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Matched resource entry claiming off + size past EOF
        let mut past_eof_res = valid_bif.clone();
        let eof = past_eof_res.len() as u32;
        past_eof_res[24..28].copy_from_slice(&eof.to_le_bytes());
        fs::write(dir.join("data/gui.bif"), &past_eof_res).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        // Missing resource index in BIF variable table
        let mut missing_res_id = valid_bif;
        missing_res_id[20..24].copy_from_slice(&999u32.to_le_bytes());
        fs::write(dir.join("data/gui.bif"), &missing_res_id).unwrap();
        assert!(HudTemplate::load(&dir).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_store_v1_round_trip_writes_sha256_marker_with_zero_tmp_files_and_cleans_up() {
        let dir = temp_hud_dir("override-v1-roundtrip");
        let store = OverrideStore::new(&dir);

        assert_eq!(store.status(), OverrideHudStatus::None);
        assert!(!dir.join("Override").exists());

        let generated = GeneratedHud {
            hud_bytes: b"abc".to_vec(),
            tooltip_bytes: b"hello".to_vec(),
        };
        // Known-good SHA-256 digests (independent of production hashing helper)
        let expected_hud_sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let expected_tip_sha = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

        let plan = store.plan_install(1920, 1080, || Ok(generated.clone())).unwrap();
        // Pre-flight must not touch disk
        assert!(!dir.join("Override").exists());

        let commit = store.commit_install(&plan).unwrap();
        assert_eq!(commit, HudCommit::Installed { width: 1920, height: 1080 });
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

        // Written .gui files match exact bytes
        assert_eq!(fs::read(dir.join("Override/mipc28x6.gui")).unwrap(), generated.hud_bytes);
        assert_eq!(fs::read(dir.join("Override/tooltip6X4.gui")).unwrap(), generated.tooltip_bytes);

        // Structured version=1 marker format with comment header and exact SHA-256 entries
        let marker = fs::read_to_string(dir.join("Override/kotor-widescreen-files.txt")).unwrap();
        assert!(marker.lines().next().unwrap().starts_with('#'), "expected comment header: {marker}");
        assert!(marker.lines().any(|l| l == "version=1"), "missing version=1: {marker}");
        assert!(marker.lines().any(|l| l == "width=1920"), "missing width=1920: {marker}");
        assert!(marker.lines().any(|l| l == "height=1080"), "missing height=1080: {marker}");
        assert!(
            marker.lines().any(|l| l == format!("file=mipc28x6.gui:{expected_hud_sha}")),
            "missing HUD hash line: {marker}"
        );
        assert!(
            marker.lines().any(|l| l == format!("file=tooltip6X4.gui:{expected_tip_sha}")),
            "missing tooltip hash line: {marker}"
        );
        assert!(!marker.contains("prev_file="), "final marker should not contain prev_file: {marker}");

        // Zero leftover .tmp files in Override/
        let entries: Vec<String> = fs::read_dir(dir.join("Override"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            !entries.iter().any(|n| n.ends_with(".tmp")),
            "found leftover temp files: {entries:?}"
        );

        // remove_ours deletes verified .gui files and marker while leaving Override/ intact
        assert!(store.remove_ours().unwrap());
        assert!(dir.join("Override").is_dir(), "Override/ directory must remain intact");
        assert!(!dir.join("Override/mipc28x6.gui").exists());
        assert!(!dir.join("Override/tooltip6X4.gui").exists());
        assert!(!dir.join("Override/kotor-widescreen-files.txt").exists());
        assert_eq!(store.status(), OverrideHudStatus::None);
        assert!(!store.remove_ours().unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_store_reads_upgrades_and_undoes_legacy_prose_markers() {
        // Case A: standalone kotor-widescreen prose marker -> status, Incomplete, and upgrade to v1
        let dir = temp_hud_dir("override-legacy-upgrade");
        let ov = dir.join("Override");
        fs::create_dir_all(&ov).unwrap();
        fs::write(ov.join("mipc28x6.gui"), b"LEGACY_HUD").unwrap();
        fs::write(ov.join("tooltip6X4.gui"), b"LEGACY_TIP").unwrap();
        fs::write(
            ov.join("kotor-widescreen-files.txt"),
            "Written by KotOR Widescreen for 1920x1080. These files are removed by Undo.\nmipc28x6.gui\ntooltip6X4.gui\n",
        )
        .unwrap();

        let store = OverrideStore::new(&dir);
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

        // Missing one legacy file surfaces Incomplete
        fs::remove_file(ov.join("tooltip6X4.gui")).unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );

        // Re-applying upgrades cleanly to structured version=1 marker with SHA-256 hashes
        let new_hud = GeneratedHud {
            hud_bytes: b"abc".to_vec(),
            tooltip_bytes: b"hello".to_vec(),
        };
        let plan = store.plan_install(2560, 1440, || Ok(new_hud.clone())).unwrap();
        assert_eq!(store.commit_install(&plan).unwrap(), HudCommit::Installed { width: 2560, height: 1440 });
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 2560, height: 1440 });
        let marker = fs::read_to_string(ov.join("kotor-widescreen-files.txt")).unwrap();
        assert!(marker.contains("version=1"), "expected upgraded v1 marker: {marker}");
        assert!(marker.contains("width=2560"));
        assert!(marker.contains("height=1440"));
        assert!(marker.contains("file=mipc28x6.gui:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(!marker.contains("prev_file="));
        let _ = fs::remove_dir_all(&dir);

        // Case B: v0.2.0 suite prose marker -> clean remove_ours leaves Override/ intact
        let dir2 = temp_hud_dir("override-legacy-undo");
        let ov2 = dir2.join("Override");
        fs::create_dir_all(&ov2).unwrap();
        fs::write(ov2.join("mipc28x6.gui"), b"V020_HUD").unwrap();
        fs::write(ov2.join("tooltip6X4.gui"), b"V020_TIP").unwrap();
        fs::write(
            ov2.join("kotor-widescreen-files.txt"),
            "Written by KotOR Patcher Suite for 3440x1440. These files are removed by Undo.\r\nmipc28x6.gui\r\ntooltip6X4.gui\r\n",
        )
        .unwrap();

        let store2 = OverrideStore::new(&dir2);
        assert_eq!(store2.status(), OverrideHudStatus::Installed { width: 3440, height: 1440 });
        assert!(store2.remove_ours().unwrap());
        assert!(ov2.is_dir());
        assert!(!ov2.join("mipc28x6.gui").exists());
        assert!(!ov2.join("tooltip6X4.gui").exists());
        assert!(!ov2.join("kotor-widescreen-files.txt").exists());
        assert_eq!(store2.status(), OverrideHudStatus::None);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn override_store_rejects_unsafe_paths_and_handles_corrupt_markers_conservatively() {
        let valid_sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let unsafe_markers: Vec<String> = vec![
            // Path traversal and directory separators in v1 markers
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=../escape.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=..\\escape.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=sub/mipc28x6.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=sub\\mipc28x6.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=foo..bar.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=C:mipc28x6.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=.gui:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=:{valid_sha}\n"),
            format!("# header\nversion=1\nwidth=1920\nheight=1080\nfile=swkotor.exe:{valid_sha}\n"),
            // Path traversal in legacy markers
            "Written by KotOR Widescreen for 1920x1080.\n../escape.gui\n".into(),
            "Written by KotOR Widescreen for 1920x1080.\n..\\escape.gui\n".into(),
            "Written by KotOR Widescreen for 1920x1080.\nsub/mipc28x6.gui\n".into(),
            "Written by KotOR Widescreen for 1920x1080.\n.gui\n".into(),
            // Structurally corrupt / unknown version / bad SHA-256 / empty
            format!("# header\nversion=2\nwidth=1920\nheight=1080\nfile=mipc28x6.gui:{valid_sha}\n"),
            "# header\nversion=1\nwidth=1920\nheight=1080\nfile=mipc28x6.gui:not_a_sha\n".into(),
            "# header\nversion=1\nwidth=0\nheight=1080\nfile=mipc28x6.gui:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n".into(),
            "random unparseable text\n".into(),
            "".into(),
        ];

        for (idx, bad_marker) in unsafe_markers.iter().enumerate() {
            let dir = temp_hud_dir(&format!("override-corrupt-{idx}"));
            let ov = dir.join("Override");
            fs::create_dir_all(&ov).unwrap();
            let escape_target = dir.join("escape.gui");
            fs::write(&escape_target, b"DO_NOT_DELETE").unwrap();
            fs::write(ov.join("mipc28x6.gui"), b"abc").unwrap();
            fs::write(ov.join("kotor-widescreen-files.txt"), bad_marker).unwrap();

            let store = OverrideStore::new(&dir);
            // With an existing managed .gui file, corrupt/unsafe marker reports ForeignConflict
            assert_eq!(
                store.status(),
                OverrideHudStatus::ForeignConflict {
                    files: vec!["mipc28x6.gui".to_string()],
                    has_suite_files: false,
                },
                "case {idx} failed status"
            );
            // Custom apply refuses in pre-flight and never clobbers the .gui file
            assert!(
                store
                    .plan_install(1920, 1080, || Ok(GeneratedHud {
                        hud_bytes: b"NEW".to_vec(),
                        tooltip_bytes: b"TIP".to_vec(),
                    }))
                    .is_err(),
                "case {idx} should refuse custom apply"
            );
            // remove_ours never deletes unverified .gui files or escaped parent targets
            assert!(!store.remove_ours().unwrap(), "case {idx} should not delete anything");
            assert_eq!(fs::read(&escape_target).unwrap(), b"DO_NOT_DELETE");
            assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"abc");

            // Once neither managed .gui file exists, corrupt marker is treated as None and can be removed
            fs::remove_file(ov.join("mipc28x6.gui")).unwrap();
            assert_eq!(store.status(), OverrideHudStatus::None, "case {idx} with no .gui should be None");
            assert!(store.remove_ours().unwrap(), "case {idx} should remove bare corrupt marker");
            assert!(!ov.join("kotor-widescreen-files.txt").exists());
            assert_eq!(fs::read(&escape_target).unwrap(), b"DO_NOT_DELETE");

            // And a bare corrupt marker can also be overwritten cleanly on apply
            fs::write(ov.join("kotor-widescreen-files.txt"), bad_marker).unwrap();
            let plan = store
                .plan_install(1920, 1080, || {
                    Ok(GeneratedHud { hud_bytes: b"abc".to_vec(), tooltip_bytes: b"hello".to_vec() })
                })
                .unwrap();
            store.commit_install(&plan).unwrap();
            assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

            let _ = fs::remove_dir_all(&dir);
        }

        // Non-UTF-8 binary marker garbage behaves identically
        let dir = temp_hud_dir("override-corrupt-binary");
        let ov = dir.join("Override");
        fs::create_dir_all(&ov).unwrap();
        fs::write(ov.join("kotor-widescreen-files.txt"), &[0xFF, 0xFE, 0x00, 0x80]).unwrap();
        fs::write(ov.join("tooltip6X4.gui"), b"FOREIGN_TIP").unwrap();
        let store = OverrideStore::new(&dir);
        assert_eq!(
            store.status(),
            OverrideHudStatus::ForeignConflict {
                files: vec!["tooltip6X4.gui".to_string()],
                has_suite_files: false,
            }
        );
        assert!(!store.remove_ours().unwrap());
        fs::remove_file(ov.join("tooltip6X4.gui")).unwrap();
        assert_eq!(store.status(), OverrideHudStatus::None);
        assert!(store.remove_ours().unwrap());
        let _ = fs::remove_dir_all(&dir);

        // Case-insensitive valid .GUI filename in legacy marker is accepted
        let dir2 = temp_hud_dir("override-uppercase-gui");
        let ov2 = dir2.join("Override");
        fs::create_dir_all(&ov2).unwrap();
        fs::write(ov2.join("mipc28x6.gui"), b"H").unwrap();
        fs::write(ov2.join("tooltip6X4.gui"), b"T").unwrap();
        fs::write(
            ov2.join("kotor-widescreen-files.txt"),
            "Written by KotOR Widescreen for 1920x1080.\nMIPC28X6.GUI\nTOOLTIP6X4.GUI\n",
        )
        .unwrap();
        let store2 = OverrideStore::new(&dir2);
        assert_eq!(store2.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });
        assert!(store2.remove_ours().unwrap());
        assert_eq!(store2.status(), OverrideHudStatus::None);
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn override_store_recovers_from_fresh_install_and_transitional_update_mid_write_crashes() {
        let hud_a = GeneratedHud {
            hud_bytes: b"HUD_1920x1080_BYTES".to_vec(),
            tooltip_bytes: b"TIP_1920x1080_BYTES".to_vec(),
        };
        let hud_b = GeneratedHud {
            hud_bytes: b"HUD_2560x1440_BYTES".to_vec(),
            tooltip_bytes: b"TIP_2560x1440_BYTES".to_vec(),
        };

        // --- Part 1: Fresh-install mid-write crash states (marker written first -> Incomplete, zero lockout) ---
        let dir = temp_hud_dir("override-fresh-crash");
        let store = OverrideStore::new(&dir);
        let plan_a = store.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store.commit_install(&plan_a).unwrap();

        // Simulate crash after placing mipc28x6.gui but before placing tooltip6X4.gui
        fs::remove_file(dir.join("Override/tooltip6X4.gui")).unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );
        // Repairs cleanly with zero foreign-mod lockout
        let repair_plan = store.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store.commit_install(&repair_plan).unwrap();
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });

        // Simulate crash right after writing marker before either .gui rename
        fs::remove_file(dir.join("Override/mipc28x6.gui")).unwrap();
        fs::remove_file(dir.join("Override/tooltip6X4.gui")).unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::Incomplete {
                width: 1920,
                height: 1080,
                missing: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
            }
        );
        assert!(store.remove_ours().unwrap());
        assert_eq!(store.status(), OverrideHudStatus::None);
        let _ = fs::remove_dir_all(&dir);

        // --- Part 2: Fresh-install in-process rename failure rolls back newly placed .gui + marker + .tmp ---
        let dir_rb = temp_hud_dir("override-fresh-rollback");
        let store_rb = OverrideStore::new(&dir_rb);
        let plan_rb = store_rb.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        // Inject a directory collision on the 2nd file between plan and commit so rename #1 succeeds and rename #2 fails
        fs::create_dir_all(dir_rb.join("Override/tooltip6X4.gui")).unwrap();
        assert!(store_rb.commit_install(&plan_rb).is_err());
        // Newly placed mipc28x6.gui, marker, and all .tmp files must be rolled back / cleaned up
        assert!(!dir_rb.join("Override/mipc28x6.gui").exists(), "fresh rollback must remove mipc28x6.gui");
        assert!(!dir_rb.join("Override/kotor-widescreen-files.txt").exists(), "fresh rollback must remove marker");
        let leftovers: Vec<String> = fs::read_dir(dir_rb.join("Override"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(!leftovers.iter().any(|n| n.ends_with(".tmp")), "leftover .tmp files: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir_rb);

        // --- Part 3: Two-phase transitional update mid-write crash state (1 new hash + 1 prior hash) ---
        let dir_tr = temp_hud_dir("override-transitional-crash");
        let store_tr = OverrideStore::new(&dir_tr);
        let plan_init = store_tr.plan_install(1920, 1080, || Ok(hud_a.clone())).unwrap();
        store_tr.commit_install(&plan_init).unwrap();

        // Plan an update to 2560x1440, then force rename #2 (tooltip6X4.gui) to fail so the real
        // transitional marker written by commit_install stays on disk after rename #1 succeeds.
        let plan_upd = store_tr.plan_install(2560, 1440, || Ok(hud_b.clone())).unwrap();
        fs::remove_file(dir_tr.join("Override/tooltip6X4.gui")).unwrap();
        fs::create_dir_all(dir_tr.join("Override/tooltip6X4.gui")).unwrap();
        assert!(store_tr.commit_install(&plan_upd).is_err());

        // Zero leftover .tmp files even after failed commit
        let leftovers_tr: Vec<String> = fs::read_dir(dir_tr.join("Override"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert!(!leftovers_tr.iter().any(|n| n.ends_with(".tmp")), "leftover .tmp files: {leftovers_tr:?}");

        // Restore the prior tooltip6X4.gui bytes in place of the test blocker to represent a hard
        // crash right between renaming mipc28x6.gui (new hash) and tooltip6X4.gui (prior hash).
        fs::remove_dir(dir_tr.join("Override/tooltip6X4.gui")).unwrap();
        fs::write(dir_tr.join("Override/tooltip6X4.gui"), &hud_a.tooltip_bytes).unwrap();

        // Marker on disk is transitional (accepted both prior and target hashes) -> NOT ForeignConflict!
        assert_eq!(fs::read(dir_tr.join("Override/mipc28x6.gui")).unwrap(), hud_b.hud_bytes);
        assert_eq!(fs::read(dir_tr.join("Override/tooltip6X4.gui")).unwrap(), hud_a.tooltip_bytes);
        let transitional_marker = fs::read_to_string(dir_tr.join("Override/kotor-widescreen-files.txt")).unwrap();
        assert!(
            transitional_marker.contains("prev_file="),
            "expected transitional marker with prior hashes: {transitional_marker}"
        );
        assert_eq!(
            store_tr.status(),
            OverrideHudStatus::Incomplete {
                width: 2560,
                height: 1440,
                missing: vec!["tooltip6X4.gui".to_string()],
            }
        );

        // Save a copy of the crash state to also test remove_ours on the transitional state
        let dir_tr_undo = temp_hud_dir("override-transitional-undo");
        fs::create_dir_all(dir_tr_undo.join("Override")).unwrap();
        for name in ["mipc28x6.gui", "tooltip6X4.gui", "kotor-widescreen-files.txt"] {
            fs::copy(dir_tr.join("Override").join(name), dir_tr_undo.join("Override").join(name)).unwrap();
        }

        // Recovery via apply succeeds cleanly and finalizes to a clean v1 marker without prev_file
        let recover_plan = store_tr.plan_install(2560, 1440, || Ok(hud_b.clone())).unwrap();
        assert_eq!(
            store_tr.commit_install(&recover_plan).unwrap(),
            HudCommit::Installed { width: 2560, height: 1440 }
        );
        assert_eq!(store_tr.status(), OverrideHudStatus::Installed { width: 2560, height: 1440 });
        let final_marker = fs::read_to_string(dir_tr.join("Override/kotor-widescreen-files.txt")).unwrap();
        assert!(!final_marker.contains("prev_file="), "final marker must drop prev_file: {final_marker}");

        // Recovery via remove_ours removes BOTH the new-hash file and the prior-hash file plus marker
        let store_tr_undo = OverrideStore::new(&dir_tr_undo);
        assert!(store_tr_undo.remove_ours().unwrap());
        assert!(!dir_tr_undo.join("Override/mipc28x6.gui").exists());
        assert!(!dir_tr_undo.join("Override/tooltip6X4.gui").exists());
        assert!(!dir_tr_undo.join("Override/kotor-widescreen-files.txt").exists());
        assert_eq!(store_tr_undo.status(), OverrideHudStatus::None);

        let _ = fs::remove_dir_all(&dir_tr);
        let _ = fs::remove_dir_all(&dir_tr_undo);
    }

    #[test]
    fn override_store_protects_post_install_foreign_overwrites_on_plan_and_remove() {
        let dir = temp_hud_dir("override-foreign-sha");
        let ov = dir.join("Override");
        let store = OverrideStore::new(&dir);

        let suite_hud = GeneratedHud {
            hud_bytes: b"SUITE_HUD_1920".to_vec(),
            tooltip_bytes: b"SUITE_TIP_1920".to_vec(),
        };
        let plan = store.plan_install(1920, 1080, || Ok(suite_hud.clone())).unwrap();
        store.commit_install(&plan).unwrap();
        assert_eq!(store.status(), OverrideHudStatus::Installed { width: 1920, height: 1080 });
        assert!(store.status().has_suite_files());

        // Player drops a third-party HUD mod over mipc28x6.gui without deleting the marker
        fs::write(ov.join("mipc28x6.gui"), b"THIRD_PARTY_MOD_HUD").unwrap();

        // Status detects SHA-256 mismatch as ForeignConflict while noting suite files are still present
        let st = store.status();
        assert_eq!(
            st,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: true,
            }
        );
        assert!(st.has_suite_files());

        // Custom-resolution plan_install refuses BEFORE calling generate_hud
        let mut generator_called = false;
        let err = store
            .plan_install(2560, 1440, || {
                generator_called = true;
                Ok(GeneratedHud { hud_bytes: b"NEW".to_vec(), tooltip_bytes: b"NEW".to_vec() })
            })
            .err()
            .expect("custom apply must fail on SHA-256 foreign conflict");
        assert!(!generator_called, "pre-flight conflict must abort before generating HUD bytes");
        assert!(err.contains("mipc28x6.gui"), "error must name conflicting file: {err}");
        assert!(err.contains("another mod"), "error must mention foreign mod: {err}");
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"THIRD_PARTY_MOD_HUD");

        // Built-in HUD plan succeeds even during ForeignConflict and commit removes only verified suite files + marker
        let builtin_plan = store
            .plan_install(1024, 768, || unreachable!("built-in HUD must not invoke generator"))
            .unwrap();
        assert_eq!(
            store.commit_install(&builtin_plan).unwrap(),
            HudCommit::RemovedForBuiltin { width: 1024, height: 768, removed_any: true }
        );

        // Foreign-modified mipc28x6.gui and Override/ dir remain intact; verified tooltip6X4.gui and marker are gone
        assert!(ov.is_dir());
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"THIRD_PARTY_MOD_HUD");
        assert!(!ov.join("tooltip6X4.gui").exists());
        assert!(!ov.join("kotor-widescreen-files.txt").exists());

        // Status now reports pure foreign conflict (has_suite_files = false) and remove_ours is a no-op
        let after = store.status();
        assert_eq!(
            after,
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string()],
                has_suite_files: false,
            }
        );
        assert!(!after.has_suite_files());
        assert!(!store.remove_ours().unwrap());
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"THIRD_PARTY_MOD_HUD");

        // Direct remove_ours also protects both foreign-modified files while removing suite marker
        fs::remove_file(ov.join("mipc28x6.gui")).unwrap();
        let p2 = store.plan_install(1920, 1080, || Ok(suite_hud.clone())).unwrap();
        store.commit_install(&p2).unwrap();
        fs::write(ov.join("mipc28x6.gui"), b"MOD_A").unwrap();
        fs::write(ov.join("tooltip6X4.gui"), b"MOD_B").unwrap();
        assert_eq!(
            store.status(),
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
                has_suite_files: true,
            }
        );
        assert!(store.remove_ours().unwrap());
        assert_eq!(fs::read(ov.join("mipc28x6.gui")).unwrap(), b"MOD_A");
        assert_eq!(fs::read(ov.join("tooltip6X4.gui")).unwrap(), b"MOD_B");
        assert!(!ov.join("kotor-widescreen-files.txt").exists());
        assert_eq!(
            store.status(),
            OverrideHudStatus::ForeignConflict {
                files: vec!["mipc28x6.gui".to_string(), "tooltip6X4.gui".to_string()],
                has_suite_files: false,
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_from_real_game_when_available() {
        let Ok(dir) = std::env::var("KOTOR_DIR") else { return };
        let template = HudTemplate::load(Path::new(&dir)).unwrap();
        let preview = template.preview(1920, 1080, true);
        let opt = preview.controls.iter().find(|c| c.tag == "BTN_OPT").unwrap().rect;
        assert_eq!(opt, [1884, 4, 32, 32]);
        let map = preview.controls.iter().find(|c| c.tag == "BTN_MINIMAP").unwrap().rect;
        assert_eq!(map, [8, 8, 118, 118]);
        let generated = template.generate(1920, 1080).unwrap();
        assert_eq!(generated.hud_bytes.len(), 76322);
    }
}
