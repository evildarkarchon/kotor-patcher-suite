//! Builds a HUD layout for any screen size from the game's own 800x600 and 1600x1200 layouts.
//!
//! Reads `mipc28x6.gui` and `mipc216x12.gui` directly from `chitin.key` / `data/gui.bif`,
//! measures each control's anchor fraction (`0`, `½`, or `1`), and writes resolution-fitted
//! `mipc28x6.gui` and `tooltip6X4.gui` into `Override/`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const RESTYPE_GUI: u16 = 2047;
const GFF_INT: u32 = 5;
const GFF_STRUCT: u32 = 14;
const GFF_LIST: u32 = 15;
const GFF_CEXOSTRING: u32 = 10;

pub const HUD_BASE: &str = "mipc28x6";
pub const HUD_WIDE_REFERENCE: &str = "mipc216x12";
pub const TOOLTIP_BASE: &str = "tooltip6X4";
/// Marker file placed in `Override/` so undo only deletes files created by this suite.
/// Kept compatible with the legacy `kotor-widescreen-files.txt` marker name so upgrades are seamless.
pub const MARKER_FILE: &str = "kotor-widescreen-files.txt";

/// Sizes the game has its own built-in HUD for; no Override HUD file is generated for these.
pub fn has_builtin_hud(w: u32, h: u32) -> bool {
    crate::display::allowed_by_original_game(w, h)
}

struct KeyEntry {
    bif: PathBuf,
    index: u32,
}

fn find_gui(game: &Path, resref: &str) -> Result<KeyEntry, String> {
    let key_path = game.join("chitin.key");
    let d = fs::read(&key_path).map_err(|e| format!("Couldn't read chitin.key: {e}"))?;
    if d.get(0..8) != Some(b"KEY V1  ") {
        return Err("chitin.key isn't in the expected format.".into());
    }
    let bif_count = u32_at(&d, 8)? as usize;
    let key_count = u32_at(&d, 12)? as usize;
    let file_off = u32_at(&d, 16)? as usize;
    let key_off = u32_at(&d, 20)? as usize;
    let mut bifs = Vec::with_capacity(bif_count);
    for i in 0..bif_count {
        let e = file_off + i * 12;
        let name_off = u32_at(&d, e + 4)? as usize;
        let name_len = u16_at(&d, e + 8)? as usize;
        let raw = d.get(name_off..name_off + name_len).ok_or("chitin.key is cut short.")?;
        let name: String = raw.iter().take_while(|b| **b != 0).map(|b| *b as char).collect();
        bifs.push(game.join(name.replace('\\', "/")));
    }
    for i in 0..key_count {
        let e = key_off + i * 22;
        let raw = d.get(e..e + 16).ok_or("chitin.key is cut short.")?;
        let name: String = raw.iter().take_while(|b| **b != 0).map(|b| *b as char).collect();
        if u16_at(&d, e + 16)? == RESTYPE_GUI && name.eq_ignore_ascii_case(resref) {
            let id = u32_at(&d, e + 18)?;
            let bif = bifs.get((id >> 20) as usize).ok_or("chitin.key names a missing archive.")?;
            return Ok(KeyEntry { bif: bif.clone(), index: id & 0xF_FFFF });
        }
    }
    Err(format!("{resref}.gui isn't listed in chitin.key."))
}

fn read_bif_entry(entry: &KeyEntry) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(&entry.bif)
        .map_err(|e| format!("Couldn't open {}: {e}", entry.bif.display()))?;
    let mut head = [0u8; 20];
    f.read_exact(&mut head).map_err(|e| e.to_string())?;
    if &head[0..8] != b"BIFFV1  " {
        return Err(format!("{} isn't in the expected format.", entry.bif.display()));
    }
    let var_count = u32_at(&head, 8)? as usize;
    let var_off = u32_at(&head, 16)? as u64;
    let mut table = vec![0u8; var_count * 16];
    f.seek(SeekFrom::Start(var_off)).map_err(|e| e.to_string())?;
    f.read_exact(&mut table).map_err(|e| e.to_string())?;
    for i in 0..var_count {
        let e = i * 16;
        if u32_at(&table, e)? & 0xF_FFFF == entry.index {
            let off = u32_at(&table, e + 4)? as u64;
            let size = u32_at(&table, e + 8)? as usize;
            let mut out = vec![0u8; size];
            f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
            f.read_exact(&mut out).map_err(|e| e.to_string())?;
            return Ok(out);
        }
    }
    Err("The archive doesn't hold the resource chitin.key points to.".into())
}

fn load_gui(game: &Path, resref: &str) -> Result<Vec<u8>, String> {
    read_bif_entry(&find_gui(game, resref)?)
}

#[derive(Clone, Debug)]
struct Extent {
    slots: [usize; 4],
    rect: [i32; 4],
}

struct Gff<'a> {
    d: &'a [u8],
    struct_off: usize,
    field_off: usize,
    label_off: usize,
    field_data_off: usize,
    field_idx_off: usize,
    list_idx_off: usize,
}

impl<'a> Gff<'a> {
    fn new(d: &'a [u8]) -> Result<Self, String> {
        if d.get(0..4) != Some(b"GUI ") {
            return Err("The HUD file isn't a GUI file.".into());
        }
        Ok(Self {
            d,
            struct_off: u32_at(d, 8)? as usize,
            field_off: u32_at(d, 16)? as usize,
            label_off: u32_at(d, 24)? as usize,
            field_data_off: u32_at(d, 32)? as usize,
            field_idx_off: u32_at(d, 40)? as usize,
            list_idx_off: u32_at(d, 48)? as usize,
        })
    }

    fn fields(&self, si: u32) -> Result<Vec<u32>, String> {
        let e = self.struct_off + si as usize * 12;
        let idx = u32_at(self.d, e + 4)?;
        let count = u32_at(self.d, e + 8)? as usize;
        if count == 1 {
            return Ok(vec![idx]);
        }
        (0..count)
            .map(|i| u32_at(self.d, self.field_idx_off + idx as usize + i * 4))
            .collect()
    }

    fn label(&self, li: u32) -> String {
        let s = self.label_off + li as usize * 16;
        self.d
            .get(s..s + 16)
            .unwrap_or(&[])
            .iter()
            .take_while(|b| **b != 0)
            .map(|b| *b as char)
            .collect()
    }

    fn field(&self, fi: u32) -> Result<(String, u32, u32, usize), String> {
        let e = self.field_off + fi as usize * 12;
        Ok((
            self.label(u32_at(self.d, e + 4)?),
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
                let p = self.field_data_off + v as usize;
                let n = u32_at(self.d, p)? as usize;
                self.d.get(p + 4..p + 4 + n).map(|b| b.iter().map(|c| *c as char).collect())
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
        let p = self.list_idx_off + v as usize;
        let n = u32_at(self.d, p)? as usize;
        (0..n).map(|i| u32_at(self.d, p + 4 + i * 4)).collect()
    }

    fn controls(&self) -> Result<(Option<Extent>, Vec<(String, Extent)>), String> {
        let root = self.extent(0)?;
        let mut out = Vec::new();
        let mut stack = self.children(0)?;
        while let Some(si) = stack.pop() {
            if let (Some(tag), Some(ext)) = (self.string(si, "TAG")?, self.extent(si)?) {
                out.push((tag, ext));
            }
            stack.extend(self.children(si)?);
        }
        Ok((root, out))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

fn quantise(delta: i32, extra: i32) -> f32 {
    ((delta as f32 / extra as f32) * 2.0).round() / 2.0
}

fn measure_anchors(base: &[(String, Extent)], wide: &[(String, Extent)], extra: (i32, i32)) -> HashMap<String, Anchor> {
    let wide: HashMap<&str, &Extent> = wide.iter().map(|(t, e)| (t.as_str(), e)).collect();
    let mut out = HashMap::new();
    for (tag, b) in base {
        let a = match wide.get(tag.as_str()) {
            Some(w) => Anchor {
                x: quantise(w.rect[0] - b.rect[0], extra.0),
                y: quantise(w.rect[1] - b.rect[1], extra.1),
                w: quantise(w.rect[2] - b.rect[2], extra.0),
                h: quantise(w.rect[3] - b.rect[3], extra.1),
            },
            None => Anchor { x: 0.0, y: 0.0, w: 0.0, h: 0.0 },
        };
        out.insert(tag.clone(), a);
    }
    out
}

pub fn place(rect: [i32; 4], a: Anchor, base: (i32, i32), target: (i32, i32)) -> [i32; 4] {
    let dx = (target.0 - base.0) as f32;
    let dy = (target.1 - base.1) as f32;
    [
        rect[0] + (a.x * dx).round() as i32,
        rect[1] + (a.y * dy).round() as i32,
        (rect[2] + (a.w * dx).round() as i32).max(1),
        (rect[3] + (a.h * dy).round() as i32).max(1),
    ]
}

pub struct Generated {
    pub hud_bytes: Vec<u8>,
    pub tooltip_bytes: Vec<u8>,
    pub rects: Vec<(String, [i32; 4])>,
}

pub fn generate(game: &Path, w: u32, h: u32) -> Result<Generated, String> {
    let base_bytes = load_gui(game, HUD_BASE)?;
    let wide_bytes = load_gui(game, HUD_WIDE_REFERENCE)?;
    let base = Gff::new(&base_bytes)?;
    let wide = Gff::new(&wide_bytes)?;
    let (base_root, base_ctrls) = base.controls()?;
    let (wide_root, wide_ctrls) = wide.controls()?;
    let base_root = base_root.ok_or("The 800x600 HUD has no size.")?;
    let wide_root = wide_root.ok_or("The 1600x1200 HUD has no size.")?;
    let base_size = (base_root.rect[2], base_root.rect[3]);
    let extra = (wide_root.rect[2] - base_size.0, wide_root.rect[3] - base_size.1);
    if extra.0 <= 0 || extra.1 <= 0 {
        return Err("The HUD layouts don't have the expected sizes.".into());
    }
    let anchors = measure_anchors(&base_ctrls, &wide_ctrls, extra);
    let target = (w as i32, h as i32);

    let mut out = base_bytes.clone();
    write_rect(&mut out, &base_root.slots, [0, 0, target.0, target.1]);
    let mut rects = Vec::new();
    for (tag, ext) in &base_ctrls {
        let r = place(ext.rect, anchors[tag], base_size, target);
        write_rect(&mut out, &ext.slots, r);
        rects.push((tag.clone(), r));
    }

    let mut tooltip = load_gui(game, TOOLTIP_BASE)?;
    let tip = Gff::new(&tooltip)?;
    let tip_root = tip.extent(0)?.ok_or("The tooltip layout has no size.")?;
    write_rect(&mut tooltip, &tip_root.slots, [0, 0, target.0, target.1]);

    Ok(Generated { hud_bytes: out, tooltip_bytes: tooltip, rects })
}

fn write_rect(bytes: &mut [u8], slots: &[usize; 4], r: [i32; 4]) {
    for (slot, v) in slots.iter().zip(r) {
        bytes[*slot..*slot + 4].copy_from_slice(&v.to_le_bytes());
    }
}

pub fn base_rects(game: &Path) -> Result<Vec<(String, [i32; 4])>, String> {
    let bytes = load_gui(game, HUD_BASE)?;
    let g = Gff::new(&bytes)?;
    Ok(g.controls()?.1.into_iter().map(|(t, e)| (t, e.rect)).collect())
}

pub enum HudPlan {
    RemoveBuiltin { width: u32, height: u32 },
    Install { width: u32, height: u32, generated: Generated },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudCommit {
    Installed { width: u32, height: u32 },
    RemovedForBuiltin { width: u32, height: u32, removed_any: bool },
}

/// Validates `Override/` ownership and generates HUD/tooltip bytes in memory without touching disk.
pub fn plan_install(game: &Path, w: u32, h: u32) -> Result<HudPlan, String> {
    if has_builtin_hud(w, h) {
        return Ok(HudPlan::RemoveBuiltin { width: w, height: h });
    }
    let override_dir = game.join("Override");
    let ours = owned_files(&override_dir);
    let names = [format!("{HUD_BASE}.gui"), format!("{TOOLTIP_BASE}.gui")];
    for n in &names {
        let p = override_dir.join(n);
        if p.exists() && !ours.iter().any(|o| o.eq_ignore_ascii_case(n)) {
            return Err(format!(
                "Override already has {n} from another mod. Move it away first if you want this HUD."
            ));
        }
    }
    let generated = generate(game, w, h)?;
    Ok(HudPlan::Install { width: w, height: h, generated })
}

/// Writes a pre-validated [`HudPlan`] into the Game Installation's `Override/` directory.
pub fn commit_install(game: &Path, plan: &HudPlan) -> Result<HudCommit, String> {
    match plan {
        HudPlan::RemoveBuiltin { width, height } => {
            let removed_any = remove_ours(game)?;
            Ok(HudCommit::RemovedForBuiltin { width: *width, height: *height, removed_any })
        }
        HudPlan::Install { width, height, generated } => {
            let override_dir = game.join("Override");
            let names = [format!("{HUD_BASE}.gui"), format!("{TOOLTIP_BASE}.gui")];
            fs::create_dir_all(&override_dir).map_err(|e| format!("Couldn't create Override: {e}"))?;
            fs::write(override_dir.join(&names[0]), &generated.hud_bytes)
                .map_err(|e| format!("Couldn't write the HUD: {e}"))?;
            fs::write(override_dir.join(&names[1]), &generated.tooltip_bytes)
                .map_err(|e| format!("Couldn't write the tooltip panel: {e}"))?;
            let marker = format!(
                "Written by KotOR Patcher Suite for {width}x{height}. These files are removed by Undo.\n{}\n{}\n",
                names[0], names[1]
            );
            fs::write(override_dir.join(MARKER_FILE), marker)
                .map_err(|e| format!("Couldn't write {MARKER_FILE}: {e}"))?;
            Ok(HudCommit::Installed { width: *width, height: *height })
        }
    }
}

fn owned_files(override_dir: &Path) -> Vec<String> {
    fs::read_to_string(override_dir.join(MARKER_FILE))
        .map(|t| {
            t.lines()
                .skip(1)
                .map(str::trim)
                .filter(|l| l.ends_with(".gui"))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

pub fn installed_for(game: &Path) -> Option<String> {
    let t = fs::read_to_string(game.join("Override").join(MARKER_FILE)).ok()?;
    t.split_whitespace()
        .find(|w| w.contains('x') && w.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|s| s.trim_end_matches('.').to_string())
}

/// Removes suite-owned Override HUD files and marker from a Game Installation.
/// Returns `Ok(true)` if any file was removed, or `Ok(false)` if none were present.
pub fn remove_ours(game: &Path) -> Result<bool, String> {
    let override_dir = game.join("Override");
    let mut removed_any = false;
    for n in owned_files(&override_dir) {
        let p = override_dir.join(&n);
        if p.exists() {
            fs::remove_file(&p).map_err(|e| format!("Couldn't remove {n}: {e}"))?;
            removed_any = true;
        }
    }
    let m = override_dir.join(MARKER_FILE);
    if m.exists() {
        fs::remove_file(&m).map_err(|e| format!("Couldn't remove {MARKER_FILE}: {e}"))?;
        removed_any = true;
    }
    Ok(removed_any)
}

fn u32_at(d: &[u8], at: usize) -> Result<u32, String> {
    d.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "A game file is cut short.".to_string())
}

fn u16_at(d: &[u8], at: usize) -> Result<u16, String> {
    d.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| "A game file is cut short.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantises_measured_shares() {
        assert_eq!(quantise(801, 800), 1.0);
        assert_eq!(quantise(399, 800), 0.5);
        assert_eq!(quantise(2, 800), 0.0);
        assert_eq!(quantise(602, 600), 1.0);
    }

    #[test]
    fn places_right_bottom_and_stretch() {
        let base = (800, 600);
        let t = (1920, 1080);
        let r = place([617, 512, 175, 26], Anchor { x: 1.0, y: 1.0, w: 0.0, h: 0.0 }, base, t);
        assert_eq!(r, [1737, 992, 175, 26]);
        let r = place([332, 508, 131, 90], Anchor { x: 0.5, y: 1.0, w: 0.0, h: 0.0 }, base, t);
        assert_eq!(r, [892, 988, 131, 90]);
        let r = place([3, 129, 794, 333], Anchor { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }, base, t);
        assert_eq!(r, [3, 129, 1914, 813]);
    }

    #[test]
    fn generates_from_real_game_when_available() {
        let Ok(dir) = std::env::var("KOTOR_DIR") else { return };
        let g = generate(Path::new(&dir), 1920, 1080).unwrap();
        let opt = g.rects.iter().find(|(t, _)| t == "BTN_OPT").unwrap().1;
        assert_eq!(opt, [1884, 4, 32, 32]);
        let map = g.rects.iter().find(|(t, _)| t == "BTN_MINIMAP").unwrap().1;
        assert_eq!(map, [8, 8, 118, 118]);
        assert_eq!(g.hud_bytes.len(), 76322);
    }
}
