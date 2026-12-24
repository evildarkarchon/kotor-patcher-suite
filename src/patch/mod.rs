//! Unified in-memory binary **Patch** engine for `swkotor.exe` (GOG v1.03, x86 PE, image base
//! `0x400000`).
//!
//! Combines:
//! - Widescreen & HUD routing patches (from `kotor-widescreen`)
//! - Pazaak mini-game fixes (from `kotor-pazaak-patcher`)
//! - Stability & experimental input/video fixes
//!
//! ## Unified `.text` Code Cave Allocation (`0x73C1D0`..`0x73D000`)
//!
//! Both standalone patchers previously placed a cave at `0x73CF00`. In this suite every cave has a
//! dedicated, 16-byte-aligned, non-overlapping slot inside the verified zero-padding tail of `.text`:
//!
//! | Address Range         | Size | Owner                                      |
//! |-----------------------|------|--------------------------------------------|
//! | `0x73CF00..0x73CF1A`  | 26 B | `release-held-keys` (preserved from WS)    |
//! | `0x73CF20..0x73CF4F`  | 47 B | `alternate-first-turn` (preserved)         |
//! | `0x73CF60..0x73CF70`  | 16 B | `reseed-shuffle` deck shuffle trampoline   |
//! | `0x73CF80..0x73CF92`  | 18 B | `reseed-shuffle` hand deal trampoline      |
//! | `0x73CFA0..0x73CFB0`  | 16 B | `reseed-shuffle` shared `srand(rdtsc)`     |
//!
//! ## Legacy Patch Cave-Migration Invariant (`0x73CF00`)
//!
//! Standalone Python `pazaak_patcher.py` installed its `reseed-shuffle` helper at `0x73CF00`,
//! overlapping `release-held-keys`'s cave (`0x73CF00..0x73CF1A`). To preserve safety without
//! forcing two-step upgrades:
//!
//! 1. **Same-batch migration**: Whenever a batch contains `PazaakReseedShuffle` in `Legacy` state
//!    (occupying `0x73CF00`), [`ExeImage::apply`] and [`ExeImage::restore`] deterministically
//!    execute `PazaakReseedShuffle` ahead of other patches on a staged working copy, zeroing
//!    `0x73CF00..0x73CF10` before `ReleaseHeldKeys` is evaluated. Single-batch applies and
//!    restores containing both patches therefore succeed regardless of caller-supplied order.
//! 2. **No silent mutation of unselected patches**: Requesting `ReleaseHeldKeys` alone while
//!    **Legacy Patch** `PazaakReseedShuffle` still occupies `0x73CF00` refuses the edit with an
//!    actionable error hinting that upgrading or restoring `reseed-shuffle` frees `0x73cf00`.

mod catalog;
mod pe;
mod x86;

use self::pe::PeImage;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// Logical group of a binary **Patch** in the suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchCategory {
    Widescreen,
    Pazaak,
    Stability,
}

impl PatchCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Widescreen => "Widescreen & HUD",
            Self::Pazaak => "Pazaak",
            Self::Stability => "Stability",
        }
    }
}

/// Stable identifier for every binary **Patch** in the suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PatchId {
    ResolutionGate,
    HudRouting,
    TooltipRouting,
    PazaakAlternateFirstTurn,
    PazaakReseedShuffle,
    LargeAddressAware,
    ReleaseHeldKeys,
    MoviesKeepScreen,
}

impl PatchId {
    /// Every patch in canonical display/inspection order.
    pub const ALL: &'static [PatchId] = &[
        PatchId::ResolutionGate,
        PatchId::HudRouting,
        PatchId::TooltipRouting,
        PatchId::PazaakAlternateFirstTurn,
        PatchId::PazaakReseedShuffle,
        PatchId::LargeAddressAware,
        PatchId::ReleaseHeldKeys,
        PatchId::MoviesKeepScreen,
    ];

    pub const WIDESCREEN: &'static [PatchId] = &[
        PatchId::ResolutionGate,
        PatchId::HudRouting,
        PatchId::TooltipRouting,
    ];

    pub const PAZAAK: &'static [PatchId] = &[
        PatchId::PazaakAlternateFirstTurn,
        PatchId::PazaakReseedShuffle,
    ];

    pub const STABILITY: &'static [PatchId] = &[
        PatchId::LargeAddressAware,
        PatchId::ReleaseHeldKeys,
        PatchId::MoviesKeepScreen,
    ];

    /// Returns static, zero-allocation metadata for this **Patch** from the `OnceLock` catalog.
    pub fn meta(self) -> &'static PatchMeta {
        &catalog::entry(self).meta
    }
}

/// Temporary compatibility group slices (migrated to `PatchId::*` in #8).
pub const ALL_PATCH_IDS: &[PatchId] = PatchId::ALL;
pub const WIDESCREEN_PATCH_IDS: &[PatchId] = PatchId::WIDESCREEN;
pub const PAZAAK_PATCH_IDS: &[PatchId] = PatchId::PAZAAK;
pub const STABILITY_PATCH_IDS: &[PatchId] = PatchId::STABILITY;

const EXPERIMENT_PATCH_IDS: &[PatchId] = &[
    PatchId::ReleaseHeldKeys,
    PatchId::MoviesKeepScreen,
];

/// Static zero-allocation metadata for one binary **Patch**.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchMeta {
    pub id: PatchId,
    pub slug: &'static str,
    pub name: &'static str,
    pub short_name: &'static str,
    pub category: PatchCategory,
    pub experimental: bool,
    pub explanation: &'static str,
    pub addresses: &'static str,
    #[allow(dead_code)] // Consumed by UI callers in #8
    pub hook_addresses: &'static str,
    pub cave_addresses: Option<&'static str>,
}

/// Temporary compatibility site descriptor for `definition()`; removed in #8.
#[derive(Clone, Debug)]
pub struct Site {
    pub virtual_address: u32,
    #[cfg(test)]
    pub file_offset: usize,
}

/// Temporary compatibility view for `definition()`; removed in #8.
#[derive(Clone, Debug)]
pub struct PatchDef {
    #[allow(dead_code)]
    pub id: PatchId,
    pub slug: &'static str,
    pub name: &'static str,
    pub short_name: &'static str,
    pub category: PatchCategory,
    pub experimental: bool,
    pub explanation: &'static str,
    pub sites: Vec<Site>,
    addresses_str: &'static str,
    cave_addresses_str: &'static str,
}

impl PatchDef {
    /// Formatted list of virtual addresses touched by this patch.
    pub fn addresses(&self) -> &'static str {
        self.addresses_str
    }

    /// Formatted list of cave virtual addresses (empty if no caves are used).
    pub fn cave_addresses(&self) -> &'static str {
        self.cave_addresses_str
    }
}

/// Temporary compatibility lookup backed by the `OnceLock` catalog (never re-assembles x86 caves);
/// removed in #8 in favor of [`PatchId::meta`].
pub fn definition(id: PatchId) -> PatchDef {
    let entry = catalog::entry(id);
    let meta = &entry.meta;
    let sites = entry
        .sites
        .iter()
        .map(|s| Site {
            virtual_address: s.virtual_address,
            #[cfg(test)]
            file_offset: (s.virtual_address - catalog::IMAGE_BASE) as usize,
        })
        .collect();
    PatchDef {
        id: meta.id,
        slug: meta.slug,
        name: meta.name,
        short_name: meta.short_name,
        category: meta.category,
        experimental: meta.experimental,
        explanation: meta.explanation,
        sites,
        addresses_str: meta.addresses,
        cave_addresses_str: meta.cave_addresses.unwrap_or(""),
    }
}

/// Current byte-level status of a **Patch** in `swkotor.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchState {
    Original,
    Patched,
    /// Installed by an earlier version or standalone script; can be cleanly upgraded or reverted.
    Legacy,
    /// Some sites original, some patched (e.g. interrupted edit); still safe to finish or undo.
    Partial,
    /// Unexpected bytes at one or more sites (different build or conflicting mod). Never modified.
    Unknown,
}

impl PatchState {
    pub fn is_applied(self) -> bool {
        matches!(self, Self::Patched | Self::Legacy)
    }

    pub fn is_modifiable(self) -> bool {
        !matches!(self, Self::Unknown)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Stock",
            Self::Patched => "Applied",
            Self::Legacy => "Legacy",
            Self::Partial => "Partial",
            Self::Unknown => "Conflict",
        }
    }
}

/// Complete inspection report for `swkotor.exe`.
#[derive(Clone, Debug)]
pub struct ExeReport {
    pub sha256: String,
    pub states: Vec<(PatchId, PatchState)>,
    pub backup_path: Option<PathBuf>,
    pub checksum_valid: bool,
}

impl ExeReport {
    pub fn is_known_original(&self) -> bool {
        self.sha256 == catalog::KNOWN_ORIGINAL_SHA256
    }

    pub fn state(&self, id: PatchId) -> PatchState {
        self.states
            .iter()
            .find(|(k, _)| *k == id)
            .map(|(_, s)| *s)
            .unwrap_or(PatchState::Unknown)
    }

    pub fn category_recognised(&self, ids: &[PatchId]) -> bool {
        ids.iter().all(|id| self.state(*id).is_modifiable())
    }

    pub fn all_widescreen_recognised(&self) -> bool {
        self.category_recognised(PatchId::WIDESCREEN)
    }

    pub fn all_pazaak_recognised(&self) -> bool {
        self.category_recognised(PatchId::PAZAAK)
    }

    pub fn applied_count(&self, ids: &[PatchId]) -> usize {
        ids.iter().filter(|id| self.state(**id).is_applied()).count()
    }

    pub fn total_applied(&self) -> usize {
        self.applied_count(PatchId::ALL)
    }

    pub fn any_legacy(&self) -> bool {
        self.states.iter().any(|(_, s)| *s == PatchState::Legacy)
    }

    #[cfg(test)]
    pub fn all_original(&self) -> bool {
        self.states.iter().all(|(_, s)| *s == PatchState::Original)
    }
}

/// In-memory transactional binary-patch engine over a parsed 32-bit x86 PE image (`swkotor.exe`).
#[derive(Clone, Debug)]
pub struct ExeImage {
    pe: PeImage,
}

impl ExeImage {
    /// Parses a 32-bit x86 PE executable buffer into an in-memory patchable image.
    ///
    /// # Errors
    /// Returns the exact PE parse error if `bytes` is truncated or not a valid 32-bit x86 PE image.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        Ok(Self { pe: PeImage::parse(bytes)? })
    }

    /// Returns whether the PE optional-header checksum matches the computed checksum.
    pub fn checksum_valid(&self) -> bool {
        self.pe.stored_checksum() == self.pe.compute_checksum()
    }

    /// Returns the current byte-level state of `id` inside this image.
    pub fn state(&self, id: PatchId) -> PatchState {
        state_in(&self.pe, id)
    }

    /// Inspects all patches, computes SHA-256, and verifies the PE checksum directly over the
    /// in-memory buffer with zero buffer cloning.
    pub fn inspect(&self) -> ExeReport {
        let sha256 = hex(&Sha256::digest(&self.pe.data));
        let states = PatchId::ALL.iter().map(|&id| (id, self.state(id))).collect();
        ExeReport {
            sha256,
            states,
            backup_path: None,
            checksum_valid: self.checksum_valid(),
        }
    }

    /// Applies the requested patches in one transactional batch.
    pub fn apply(&mut self, ids: &[PatchId]) -> Result<Vec<PatchId>, String> {
        self.run_batch(ids, true)
    }

    /// Restores the requested patches back to stock bytes in one transactional batch.
    pub fn restore(&mut self, ids: &[PatchId]) -> Result<Vec<PatchId>, String> {
        self.run_batch(ids, false)
    }

    /// **Full Undo**: restores every applied, legacy, and partial **Patch** back to stock bytes,
    /// leaving stock and unrelated conflicting patches untouched.
    pub fn restore_all(&mut self) -> Result<Vec<PatchId>, String> {
        let removable: Vec<PatchId> = PatchId::ALL
            .iter()
            .copied()
            .filter(|&id| matches!(self.state(id), PatchState::Patched | PatchState::Legacy | PatchState::Partial))
            .collect();
        self.restore(&removable)
    }

    /// Borrows the underlying executable bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.pe.data
    }

    /// Consumes the image and returns the underlying executable bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.pe.data
    }

    fn run_batch(&mut self, ids: &[PatchId], enable: bool) -> Result<Vec<PatchId>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let ordered = order_batch(&self.pe, ids);
        let mut staged: Option<PeImage> = None;
        let mut changed = Vec::new();

        for id in ordered {
            let entry = catalog::entry(id);
            let current_pe = staged.as_ref().unwrap_or(&self.pe);
            let st = state_in(current_pe, id);
            if st == PatchState::Unknown {
                let verb = if enable { "applied" } else { "reverted" };
                if id == PatchId::ReleaseHeldKeys && is_legacy_python_reseed(current_pe) {
                    return Err(format!(
                        "\"{}\" cannot be {verb}: unexpected bytes found at {} because Legacy Patch reseed-shuffle occupies 0x73cf00. Upgrade or restore reseed-shuffle to free 0x73cf00. Nothing was written.",
                        entry.meta.name, entry.meta.addresses
                    ));
                }
                return Err(format!(
                    "\"{}\" cannot be {verb}: unexpected bytes found at {}. This may be a different game build or a conflicting mod. Nothing was written.",
                    entry.meta.name, entry.meta.addresses
                ));
            }
            if enable && st == PatchState::Patched {
                continue;
            }
            if !enable && st == PatchState::Original {
                continue;
            }

            let target_pe = staged.get_or_insert_with(|| self.pe.clone());

            if id == PatchId::PazaakReseedShuffle && st == PatchState::Legacy {
                let legacy_len = catalog::legacy_python_reseed().helper.len();
                let old_off = target_pe
                    .va_to_file_offset(catalog::VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER, legacy_len)
                    .ok_or("Legacy Pazaak cave offset is outside PE sections.")?;
                target_pe.data[old_off..old_off + legacy_len].fill(0);
            }

            for s in &entry.sites {
                let payload = if enable { &s.patched } else { &s.original };
                let off = target_pe
                    .va_to_file_offset(s.virtual_address, payload.len())
                    .ok_or_else(|| format!("Address 0x{:x} is not backed by PE file data.", s.virtual_address))?;
                target_pe.data[off..off + payload.len()].copy_from_slice(payload);
            }
            changed.push(id);
        }

        if let Some(mut next_pe) = staged {
            next_pe.update_checksum();
            self.pe = next_pe;
        }
        Ok(changed)
    }
}

/// Resolves a CLI slug or category alias (`widescreen`, `pazaak`, `stability`, `experiments`, `all`)
/// to patch IDs.
pub fn resolve_selector(spec: &str) -> Result<Vec<PatchId>, String> {
    let mut out = Vec::new();
    for raw in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        let batch: Vec<PatchId> = match lower.as_str() {
            "all" => PatchId::ALL.to_vec(),
            "widescreen" => PatchId::WIDESCREEN.to_vec(),
            "pazaak" => PatchId::PAZAAK.to_vec(),
            "stability" => PatchId::STABILITY.to_vec(),
            "experiments" => EXPERIMENT_PATCH_IDS.to_vec(),
            slug => {
                let found = PatchId::ALL
                    .iter()
                    .copied()
                    .find(|id| id.meta().slug == slug);
                match found {
                    Some(id) => vec![id],
                    None => {
                        let valid: Vec<&str> = PatchId::ALL.iter().map(|id| id.meta().slug).collect();
                        return Err(format!(
                            "Unknown patch \"{raw}\". Valid names: all, widescreen, pazaak, stability, {}.",
                            valid.join(", ")
                        ));
                    }
                }
            }
        };
        for id in batch {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    if out.is_empty() {
        return Err("No patches selected.".into());
    }
    Ok(out)
}

// --- Byte-level state inspection (exclusively via PE section translation) -------------------------

/// Deduplicates `ids` preserving first-seen order, lifting **Legacy Patch**es that vacate shared
/// `.text` cave slots (specifically `PazaakReseedShuffle` in `Legacy` state occupying `0x73CF00`)
/// ahead of other patches in the batch.
fn order_batch(pe: &PeImage, ids: &[PatchId]) -> Vec<PatchId> {
    let mut legacy_first = Vec::with_capacity(ids.len());
    let mut rest = Vec::with_capacity(ids.len());
    for &id in ids {
        if legacy_first.contains(&id) || rest.contains(&id) {
            continue;
        }
        if id == PatchId::PazaakReseedShuffle && is_legacy_python_reseed(pe) {
            legacy_first.push(id);
        } else {
            rest.push(id);
        }
    }
    legacy_first.extend(rest);
    legacy_first
}

fn slice_at_va(pe: &PeImage, va: u32, len: usize) -> Option<&[u8]> {
    let off = pe.va_to_file_offset(va, len)?;
    pe.data.get(off..off + len)
}

/// Checks whether standalone Python `pazaak_patcher.py`'s `reseed-shuffle` layout (helper at
/// `0x73CF00`) is installed in `pe`.
fn is_legacy_python_reseed(pe: &PeImage) -> bool {
    let entry = catalog::entry(PatchId::PazaakReseedShuffle);
    let legacy = catalog::legacy_python_reseed();

    let deck_hook_ok = slice_at_va(pe, entry.sites[0].virtual_address, entry.sites[0].patched.len())
        == Some(entry.sites[0].patched.as_slice());
    let hand_hook_ok = slice_at_va(pe, entry.sites[1].virtual_address, entry.sites[1].patched.len())
        == Some(entry.sites[1].patched.as_slice());
    let deck_cave_ok = slice_at_va(pe, entry.sites[2].virtual_address, legacy.deck_cave.len())
        == Some(legacy.deck_cave.as_slice());
    let hand_cave_ok = slice_at_va(pe, entry.sites[3].virtual_address, legacy.hand_cave.len())
        == Some(legacy.hand_cave.as_slice());
    let helper_old_ok = slice_at_va(pe, catalog::VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER, legacy.helper.len())
        == Some(legacy.helper.as_slice());
    let helper_new_empty = slice_at_va(pe, entry.sites[4].virtual_address, entry.sites[4].original.len())
        == Some(entry.sites[4].original.as_slice());

    deck_hook_ok && hand_hook_ok && deck_cave_ok && hand_cave_ok && helper_old_ok && helper_new_empty
}

fn state_in(pe: &PeImage, id: PatchId) -> PatchState {
    if id == PatchId::PazaakReseedShuffle && is_legacy_python_reseed(pe) {
        return PatchState::Legacy;
    }
    let entry = catalog::entry(id);
    let mut originals = 0usize;
    let mut patched = 0usize;
    let mut legacy = 0usize;
    for s in &entry.sites {
        match slice_at_va(pe, s.virtual_address, s.original.len()) {
            Some(found) if found == s.original.as_slice() => originals += 1,
            Some(found) if found == s.patched.as_slice() => patched += 1,
            Some(found) if catalog::is_legacy_site(id, s.virtual_address, found) => legacy += 1,
            _ => return PatchState::Unknown,
        }
    }
    if patched + legacy == 0 {
        PatchState::Original
    } else if originals == 0 && legacy > 0 {
        PatchState::Legacy
    } else if originals == 0 {
        PatchState::Patched
    } else {
        PatchState::Partial
    }
}

// --- Thin Disk Wrappers ---------------------------------------------------------------------------

/// Primary one-time **Stock Backup** path written next to `swkotor.exe`.
pub fn backup_path(exe: &Path) -> PathBuf {
    exe.with_file_name("swkotor.exe.suite-backup")
}

/// Finds any existing **Stock Backup** written by this suite or either legacy standalone patcher.
pub fn find_backup(exe: &Path) -> Option<PathBuf> {
    for name in [
        "swkotor.exe.suite-backup",
        "swkotor.exe.widescreen-backup",
        "swkotor.exe.pazaak-backup",
    ] {
        let p = exe.with_file_name(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Inspects `swkotor.exe` in a single read with zero buffer cloning, failing fast on invalid PE32
/// images.
pub fn inspect(exe: &Path) -> Result<ExeReport, String> {
    let bytes = fs::read(exe).map_err(|e| format!("Couldn't read {}: {e}", exe.display()))?;
    let image = ExeImage::from_bytes(bytes)?;
    let mut report = image.inspect();
    report.backup_path = find_backup(exe);
    Ok(report)
}

/// Pre-validated in-memory executable patch transaction ready to commit to disk.
pub struct PatchPlan {
    changed: Vec<PatchId>,
    needs_stock_backup: bool,
    patched_bytes: Option<Vec<u8>>,
}

/// Validates and computes executable edits entirely in memory without touching disk.
pub fn plan_patches(exe: &Path, ids: &[PatchId], enable: bool) -> Result<PatchPlan, String> {
    let bytes = fs::read(exe).map_err(|e| format!("Couldn't read {}: {e}", exe.display()))?;
    let mut image = ExeImage::from_bytes(bytes)?;

    let all_stock = PatchId::ALL.iter().all(|&id| image.state(id) == PatchState::Original);
    let changed = if enable { image.apply(ids)? } else { image.restore(ids)? };

    if changed.is_empty() {
        return Ok(PatchPlan { changed, needs_stock_backup: false, patched_bytes: None });
    }

    let needs_stock_backup = enable && all_stock && find_backup(exe).is_none();
    Ok(PatchPlan { changed, needs_stock_backup, patched_bytes: Some(image.into_bytes()) })
}

/// Commits a previously validated [`PatchPlan`] to disk, backing up stock bytes first if needed.
pub fn commit_patches(exe: &Path, plan: PatchPlan) -> Result<Vec<PatchId>, String> {
    let Some(bytes) = plan.patched_bytes else {
        return Ok(plan.changed);
    };
    if plan.needs_stock_backup && find_backup(exe).is_none() {
        let bpath = backup_path(exe);
        fs::copy(exe, &bpath)
            .map_err(|e| format!("Couldn't create backup {}: {e}", bpath.display()))?;
    }
    pe::write_atomic(exe, &bytes)?;
    Ok(plan.changed)
}

/// **Full Undo** on disk: reads `swkotor.exe` once without SHA-256 hashing, restores every
/// modifiable patch back to stock bytes, and atomically replaces the file only if bytes changed.
pub fn restore_all(exe: &Path) -> Result<Vec<PatchId>, String> {
    let bytes = fs::read(exe).map_err(|e| format!("Couldn't read {}: {e}", exe.display()))?;
    let mut image = ExeImage::from_bytes(bytes)?;
    let restored = image.restore_all()?;
    if !restored.is_empty() {
        pe::write_atomic(exe, image.as_bytes())?;
    }
    Ok(restored)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a minimal synthetic PE32 image with `.text` mapped at `text_rva` -> `text_raw_offset`,
    /// populated with stock GOG v1.03 bytes for all 8 patches and a valid PE checksum.
    ///
    /// Populates stock bytes using explicit PE layout arithmetic (independent of `PeImage::va_to_file_offset`)
    /// so non-1:1 section mapping tests cannot be tautological.
    fn synthetic_stock_pe_with_layout(text_rva: u32, text_raw_offset: u32) -> Vec<u8> {
        const BASE: u32 = 0x0040_0000;
        let text_len = 0x34_0000u32;
        let total_size = text_raw_offset as usize + text_len as usize;
        let mut d = vec![0u8; total_size];
        d[0..2].copy_from_slice(b"MZ");
        let pe_off = 0x80usize;
        d[0x3C..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
        d[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
        // Machine = i386 (0x014C), NumberOfSections = 1
        d[pe_off + 4..pe_off + 6].copy_from_slice(&0x014Cu16.to_le_bytes());
        d[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes());
        // SizeOfOptionalHeader = 0xE0
        d[pe_off + 20..pe_off + 22].copy_from_slice(&0x00E0u16.to_le_bytes());
        let opt = pe_off + 24;
        // Optional header magic = PE32 (0x010B), ImageBase = 0x00400000
        d[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
        d[opt + 28..opt + 32].copy_from_slice(&BASE.to_le_bytes());
        // Section header 0: .text
        let sec = opt + 0xE0;
        d[sec..sec + 5].copy_from_slice(b".text");
        d[sec + 8..sec + 12].copy_from_slice(&text_len.to_le_bytes());
        d[sec + 12..sec + 16].copy_from_slice(&text_rva.to_le_bytes());
        d[sec + 16..sec + 20].copy_from_slice(&text_len.to_le_bytes());
        d[sec + 20..sec + 24].copy_from_slice(&text_raw_offset.to_le_bytes());

        let text_va = BASE + text_rva;
        for &id in PatchId::ALL {
            let entry = catalog::entry(id);
            for s in &entry.sites {
                let off = if s.virtual_address < text_va {
                    (s.virtual_address - BASE) as usize
                } else {
                    text_raw_offset as usize + (s.virtual_address - text_va) as usize
                };
                d[off..off + s.original.len()].copy_from_slice(&s.original);
            }
        }
        let mut pe = PeImage::parse(d).unwrap();
        pe.update_checksum();
        pe.data
    }

    fn synthetic_stock_pe() -> Vec<u8> {
        synthetic_stock_pe_with_layout(0x1000, 0x1000)
    }

    /// Writes a synthetic stock PE32 `swkotor.exe` into `dir` (shared fixture for `install::tests`).
    pub(crate) fn fake_stock_exe(dir: &Path) -> PathBuf {
        let path = dir.join("swkotor.exe");
        fs::write(&path, synthetic_stock_pe()).unwrap();
        path
    }

    #[test]
    fn from_bytes_fails_fast_on_invalid_truncated_overflowing_and_non_x86_buffers() {
        // Empty / non-MZ
        assert!(ExeImage::from_bytes(Vec::new()).is_err());
        assert!(ExeImage::from_bytes(vec![0u8; 0x100]).is_err());

        // Missing PE signature
        let mut no_pe = vec![0u8; 0x200];
        no_pe[0..2].copy_from_slice(b"MZ");
        no_pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        assert!(ExeImage::from_bytes(no_pe).is_err());

        // Overflowing PE header offset must return Err, never panic
        let mut overflow_pe = vec![0u8; 0x200];
        overflow_pe[0..2].copy_from_slice(b"MZ");
        overflow_pe[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(ExeImage::from_bytes(overflow_pe).is_err());

        // Non-x86 (AMD64 = 0x8664)
        let mut amd64 = synthetic_stock_pe();
        amd64[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        let err = ExeImage::from_bytes(amd64).unwrap_err();
        assert!(err.contains("0x8664"), "unexpected error: {err}");

        // Truncated optional header / section table
        let stock = synthetic_stock_pe();
        assert!(ExeImage::from_bytes(stock[..0xB0].to_vec()).is_err());
        assert!(ExeImage::from_bytes(stock[..0x188].to_vec()).is_err());
    }

    #[test]
    fn all_eight_patches_coexist_are_idempotent_and_round_trip_byte_identically() {
        let stock = synthetic_stock_pe();
        let mut img = ExeImage::from_bytes(stock.clone()).unwrap();

        let initial = img.inspect();
        assert!(initial.all_original());
        assert!(initial.checksum_valid);
        assert!(initial.backup_path.is_none());
        assert_eq!(initial.sha256.len(), 64);

        let applied = img.apply(PatchId::ALL).unwrap();
        assert_eq!(applied, PatchId::ALL);
        let after = img.inspect();
        assert_eq!(after.total_applied(), PatchId::ALL.len());
        assert!(after.checksum_valid);
        assert!(img.checksum_valid());
        assert_ne!(img.as_bytes(), stock.as_slice());

        // Idempotent second apply changes nothing
        assert!(img.apply(PatchId::ALL).unwrap().is_empty());

        // Full Undo returns byte-identical stock image including PE checksum
        let restored = img.restore_all().unwrap();
        assert_eq!(restored, PatchId::ALL);
        assert!(img.inspect().all_original());
        assert!(img.checksum_valid());
        assert_eq!(img.into_bytes(), stock);
    }

    #[test]
    fn non_one_to_one_pe_section_mapping_translates_header_and_text_sites_exclusively_via_sections() {
        // .text mapped at RVA 0x1000 -> RawOffset 0x5000 (shift +0x4000).
        // MoviesKeepScreen (0x403D87, 0x403EA7) sits inside [0x401000, 0x405000), catching
        // header-range bugs where raw_offset > rva falsely masks low .text VAs.
        let stock = synthetic_stock_pe_with_layout(0x1000, 0x5000);
        let mut img = ExeImage::from_bytes(stock.clone()).unwrap();

        assert!(img.inspect().all_original());
        let applied = img.apply(PatchId::ALL).unwrap();
        assert_eq!(applied.len(), PatchId::ALL.len());
        assert!(img.checksum_valid());

        // Header patch LargeAddressAware (0x400926) stays at raw offset 0x0926
        assert_eq!(&img.as_bytes()[0x0926..0x0928], &[0x2F, 0x01]);
        // .text patch MoviesKeepScreen site 1 (0x403D87) lives at 0x5000 + (0x3D87 - 0x1000) = 0x7D87
        assert_eq!(&img.as_bytes()[0x7D87..0x7D89], &[0xEB, 0x1D]);
        assert_eq!(&img.as_bytes()[0x3D87..0x3D89], &[0x00, 0x00]);
        // .text patch ResolutionGate (0x5F0C60) lives at 0x5000 + (0x1F0C60 - 0x1000) = 0x1F4C60
        assert_eq!(
            &img.as_bytes()[0x1F_4C60..0x1F_4C68],
            &[0xB8, 0x01, 0x00, 0x00, 0x00, 0xC2, 0x08, 0x00]
        );

        img.restore_all().unwrap();
        assert_eq!(img.into_bytes(), stock);
    }

    #[test]
    fn pazaak_apply_emits_golden_hooks_and_code_cave_bytes() {
        let mut img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        img.apply(PatchId::PAZAAK).unwrap();
        let bytes = img.as_bytes();

        // alternate-first-turn hook at 0x67E783 (file offset 0x27E783)
        assert_eq!(
            &bytes[0x27_E783..0x27_E783 + 10],
            &[0xE9, 0x98, 0xE7, 0x0B, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90]
        );
        // alternate-first-turn cave at 0x73CF20 (47 bytes)
        assert_eq!(
            &bytes[0x33_CF20..0x33_CF20 + 47],
            &[
                0x8B, 0x86, 0xDC, 0x86, 0x00, 0x00, // mov eax, [esi+0x86dc]
                0xF6, 0xC4, 0x01, // test ah, 1
                0xC7, 0x86, 0xD4, 0x86, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov [esi+0x86d4], 0
                0x74, 0x0A, // jz +10
                0xC7, 0x86, 0xD4, 0x86, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, // mov [esi+0x86d4], 5
                0x35, 0x00, 0x01, 0x00, 0x00, // xor eax, 0x100
                0x89, 0x86, 0xDC, 0x86, 0x00, 0x00, // mov [esi+0x86dc], eax
                0xE9, 0x3E, 0x18, 0xF4, 0xFF, // jmp 0x67E78D
            ]
        );

        // reseed-shuffle deck hook at 0x6E4730 (6 bytes) & hand hook at 0x6E4580 (8 bytes)
        assert_eq!(&bytes[0x2E_4730..0x2E_4730 + 6], &[0xE9, 0x2B, 0x88, 0x05, 0x00, 0x90]);
        assert_eq!(
            &bytes[0x2E_4580..0x2E_4580 + 8],
            &[0xE9, 0xFB, 0x89, 0x05, 0x00, 0x90, 0x90, 0x90]
        );
        // reseed-shuffle deck trampoline at 0x73CF60 (16 bytes)
        assert_eq!(
            &bytes[0x33_CF60..0x33_CF60 + 16],
            &[
                0xE8, 0x3B, 0x00, 0x00, 0x00, // call 0x73CFA0
                0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00, // sub esp, 0x14c
                0xE9, 0xC6, 0x77, 0xFA, 0xFF, // jmp 0x6E4736
            ]
        );
        // reseed-shuffle hand trampoline at 0x73CF80 (18 bytes)
        assert_eq!(
            &bytes[0x33_CF80..0x33_CF80 + 18],
            &[
                0xE8, 0x1B, 0x00, 0x00, 0x00, // call 0x73CFA0
                0x53, 0x55, 0x56, 0x57, 0x8B, 0x7C, 0x24, 0x14, // prologue
                0xE9, 0xF6, 0x75, 0xFA, 0xFF, // jmp 0x6E4588
            ]
        );
        // reseed-shuffle shared helper at 0x73CFA0 (16 bytes)
        assert_eq!(
            &bytes[0x33_CFA0..0x33_CFA0 + 16],
            &[
                0x51, 0x52, 0x0F, 0x31, 0x50, // push ecx; push edx; rdtsc; push eax
                0xE8, 0x90, 0xF4, 0xFB, 0xFF, // call 0x6FC43A (srand)
                0x83, 0xC4, 0x04, 0x5A, 0x59, 0xC3, // add esp, 4; pop edx; pop ecx; ret
            ]
        );
    }

    /// Plants standalone Python `pazaak_patcher.py`'s `reseed-shuffle` layout (helper at `0x73CF00`,
    /// colliding with `release-held-keys`) into a 1:1 synthetic PE32 image.
    fn plant_legacy_python_reseed(bytes: &mut [u8]) {
        bytes[0x2E_4730..0x2E_4730 + 6].copy_from_slice(&[0xE9, 0x2B, 0x88, 0x05, 0x00, 0x90]);
        bytes[0x2E_4580..0x2E_4580 + 8]
            .copy_from_slice(&[0xE9, 0xFB, 0x89, 0x05, 0x00, 0x90, 0x90, 0x90]);
        bytes[0x33_CF60..0x33_CF60 + 16].copy_from_slice(&[
            0xE8, 0x9B, 0xFF, 0xFF, 0xFF, // call 0x73CF00
            0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00, // sub esp, 0x14c
            0xE9, 0xC6, 0x77, 0xFA, 0xFF, // jmp 0x6E4736
        ]);
        bytes[0x33_CF80..0x33_CF80 + 18].copy_from_slice(&[
            0xE8, 0x7B, 0xFF, 0xFF, 0xFF, // call 0x73CF00
            0x53, 0x55, 0x56, 0x57, 0x8B, 0x7C, 0x24, 0x14, // prologue
            0xE9, 0xF6, 0x75, 0xFA, 0xFF, // jmp 0x6E4588
        ]);
        bytes[0x33_CF00..0x33_CF00 + 16].copy_from_slice(&[
            0x51, 0x52, 0x0F, 0x31, 0x50, // push ecx; push edx; rdtsc; push eax
            0xE8, 0x30, 0xF5, 0xFB, 0xFF, // call 0x6FC43A (srand)
            0x83, 0xC4, 0x04, 0x5A, 0x59, 0xC3, // add esp, 4; pop edx; pop ecx; ret
        ]);
    }

    #[test]
    fn single_batch_legacy_python_reseed_and_release_keys_succeed_in_both_orders_for_apply_and_restore() {
        let stock = synthetic_stock_pe();
        let mut legacy_bytes = stock.clone();
        plant_legacy_python_reseed(&mut legacy_bytes);

        let orders = [
            [PatchId::PazaakReseedShuffle, PatchId::ReleaseHeldKeys],
            [PatchId::ReleaseHeldKeys, PatchId::PazaakReseedShuffle],
        ];

        for order in orders {
            // Single-batch apply relocates legacy reseed-shuffle and applies release-held-keys
            let mut img = ExeImage::from_bytes(legacy_bytes.clone()).unwrap();
            assert_eq!(img.state(PatchId::PazaakReseedShuffle), PatchState::Legacy);
            assert_eq!(img.state(PatchId::ReleaseHeldKeys), PatchState::Unknown);

            let changed = img.apply(&order).unwrap();
            assert_eq!(changed, vec![PatchId::PazaakReseedShuffle, PatchId::ReleaseHeldKeys]);
            assert_eq!(img.state(PatchId::PazaakReseedShuffle), PatchState::Patched);
            assert_eq!(img.state(PatchId::ReleaseHeldKeys), PatchState::Patched);
            assert!(img.checksum_valid());

            // Single-batch restore from the legacy state clears 0x73CF00 without aborting on release-held-keys
            let mut img_restore = ExeImage::from_bytes(legacy_bytes.clone()).unwrap();
            let restored = img_restore.restore(&order).unwrap();
            assert_eq!(restored, vec![PatchId::PazaakReseedShuffle]);
            assert_eq!(img_restore.state(PatchId::PazaakReseedShuffle), PatchState::Original);
            assert_eq!(img_restore.state(PatchId::ReleaseHeldKeys), PatchState::Original);
            assert!(img_restore.checksum_valid());
            assert_eq!(img_restore.into_bytes(), stock);
        }
    }

    #[test]
    fn single_patch_release_keys_refuses_when_legacy_reseed_occupies_cave_with_actionable_hint() {
        let mut legacy_bytes = synthetic_stock_pe();
        plant_legacy_python_reseed(&mut legacy_bytes);

        let mut img = ExeImage::from_bytes(legacy_bytes.clone()).unwrap();
        let apply_err = img.apply(&[PatchId::ReleaseHeldKeys]).unwrap_err();
        assert!(apply_err.contains("unexpected bytes"), "missing conflict detail: {apply_err}");
        assert!(apply_err.contains("reseed-shuffle"), "missing reseed-shuffle hint: {apply_err}");
        assert!(apply_err.contains("0x73cf00"), "missing 0x73cf00 hint: {apply_err}");
        assert_eq!(img.as_bytes(), legacy_bytes.as_slice());

        let restore_err = img.restore(&[PatchId::ReleaseHeldKeys]).unwrap_err();
        assert!(restore_err.contains("unexpected bytes"), "missing conflict detail: {restore_err}");
        assert!(restore_err.contains("reseed-shuffle"), "missing reseed-shuffle hint: {restore_err}");
        assert!(restore_err.contains("0x73cf00"), "missing 0x73cf00 hint: {restore_err}");
        assert_eq!(img.as_bytes(), legacy_bytes.as_slice());
    }

    /// Plants earlier-suite `release-held-keys` (mouse-clearing cave) and `movies-keep-screen`
    /// (`EB 1F` jump at `0x403EA7`) legacy bytes into a 1:1 synthetic PE32 image.
    fn plant_earlier_suite_legacy_patches(bytes: &mut [u8]) {
        // ReleaseHeldKeys: patched hook at 0x5E3CA7 + legacy cave at 0x73CF00
        bytes[0x1E_3CA7..0x1E_3CA7 + 5].copy_from_slice(&[0xE8, 0x54, 0x92, 0x15, 0x00]);
        bytes[0x33_CF00..0x33_CF00 + 26].copy_from_slice(&[
            0x83, 0x25, 0xF0, 0x38, 0x83, 0x00, 0x00,
            0x83, 0x25, 0xF4, 0x38, 0x83, 0x00, 0x00,
            0x83, 0x25, 0xF8, 0x38, 0x83, 0x00, 0x00,
            0xE9, 0xF6, 0x60, 0xEA, 0xFF,
        ]);
        // MoviesKeepScreen: patched site 1 at 0x403D87 + legacy site 2 at 0x403EA7
        bytes[0x00_3D87..0x00_3D87 + 2].copy_from_slice(&[0xEB, 0x1D]);
        bytes[0x00_3EA7..0x00_3EA7 + 33].copy_from_slice(&[
            0xEB, 0x1F, 0xF0, 0xD1, 0x78, 0x00, 0x80, 0x02, 0x00, 0x00, 0x75, 0x1E, 0x81, 0x3D,
            0xF4, 0xD1, 0x78, 0x00, 0xE0, 0x01, 0x00, 0x00, 0x75, 0x12, 0x80, 0x3D, 0xF8, 0xD1,
            0x78, 0x00, 0x20, 0x75, 0x09,
        ]);
    }

    #[test]
    fn earlier_suite_legacy_patches_upgrade_and_restore_cleanly() {
        let stock = synthetic_stock_pe();
        let mut legacy = stock.clone();
        plant_earlier_suite_legacy_patches(&mut legacy);

        // Upgrade via apply
        let mut img_up = ExeImage::from_bytes(legacy.clone()).unwrap();
        assert_eq!(img_up.state(PatchId::ReleaseHeldKeys), PatchState::Legacy);
        assert_eq!(img_up.state(PatchId::MoviesKeepScreen), PatchState::Legacy);
        assert!(img_up.inspect().any_legacy());

        let upgraded = img_up
            .apply(&[PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen])
            .unwrap();
        assert_eq!(upgraded, vec![PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen]);
        assert_eq!(img_up.state(PatchId::ReleaseHeldKeys), PatchState::Patched);
        assert_eq!(img_up.state(PatchId::MoviesKeepScreen), PatchState::Patched);
        assert!(img_up.checksum_valid());

        // Restore directly from legacy returns byte-identical stock image
        let mut img_down = ExeImage::from_bytes(legacy).unwrap();
        let restored = img_down
            .restore(&[PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen])
            .unwrap();
        assert_eq!(restored, vec![PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen]);
        assert_eq!(img_down.state(PatchId::ReleaseHeldKeys), PatchState::Original);
        assert_eq!(img_down.state(PatchId::MoviesKeepScreen), PatchState::Original);
        assert!(img_down.checksum_valid());
        assert_eq!(img_down.into_bytes(), stock);
    }

    #[test]
    fn mid_batch_conflict_rolls_back_all_prior_mutations_in_memory() {
        // Apply rollback: ResolutionGate succeeds first, then HudRouting conflicts
        let mut bytes = synthetic_stock_pe();
        bytes[0x28_C4DE..0x28_C4DE + 4].copy_from_slice(&[0xCC; 4]);
        let before = bytes.clone();
        let mut img = ExeImage::from_bytes(bytes).unwrap();

        let err = img
            .apply(&[PatchId::ResolutionGate, PatchId::HudRouting])
            .unwrap_err();
        assert!(err.contains("unexpected bytes"), "unexpected error: {err}");
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Original);
        assert_eq!(img.as_bytes(), before.as_slice());

        // Restore rollback: ResolutionGate is applied, then HudRouting conflicts
        img.apply(&[PatchId::ResolutionGate]).unwrap();
        let before_restore = img.as_bytes().to_vec();
        let err = img
            .restore(&[PatchId::ResolutionGate, PatchId::HudRouting])
            .unwrap_err();
        assert!(err.contains("unexpected bytes"), "unexpected error: {err}");
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Patched);
        assert_eq!(img.as_bytes(), before_restore.as_slice());

        // Legacy-first rollback: legacy reseed-shuffle runs first, then corrupted ResolutionGate aborts
        let mut legacy_conflict = synthetic_stock_pe();
        plant_legacy_python_reseed(&mut legacy_conflict);
        legacy_conflict[0x1F_0C60..0x1F_0C68].copy_from_slice(&[0xCC; 8]);
        let before_legacy = legacy_conflict.clone();
        let mut legacy_img = ExeImage::from_bytes(legacy_conflict).unwrap();
        assert!(legacy_img
            .apply(&[PatchId::ReleaseHeldKeys, PatchId::PazaakReseedShuffle, PatchId::ResolutionGate])
            .is_err());
        assert_eq!(legacy_img.state(PatchId::PazaakReseedShuffle), PatchState::Legacy);
        assert_eq!(legacy_img.as_bytes(), before_legacy.as_slice());
    }

    #[test]
    fn restore_all_skips_unrelated_conflicts_while_restoring_applied_legacy_and_partial_patches() {
        let mut img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        img.apply(&[PatchId::HudRouting, PatchId::LargeAddressAware]).unwrap();

        let mut bytes = img.into_bytes();
        // Legacy Python reseed-shuffle at 0x73CF00
        plant_legacy_python_reseed(&mut bytes);
        // Earlier-suite legacy MoviesKeepScreen
        bytes[0x00_3D87..0x00_3D87 + 2].copy_from_slice(&[0xEB, 0x1D]);
        bytes[0x00_3EA7..0x00_3EA7 + 33].copy_from_slice(&[
            0xEB, 0x1F, 0xF0, 0xD1, 0x78, 0x00, 0x80, 0x02, 0x00, 0x00, 0x75, 0x1E, 0x81, 0x3D,
            0xF4, 0xD1, 0x78, 0x00, 0xE0, 0x01, 0x00, 0x00, 0x75, 0x12, 0x80, 0x3D, 0xF8, 0xD1,
            0x78, 0x00, 0x20, 0x75, 0x09,
        ]);
        // Partial PazaakAlternateFirstTurn: patched hook at 0x67E783, stock zeros at 0x73CF20
        bytes[0x27_E783..0x27_E783 + 10]
            .copy_from_slice(&[0xE9, 0x98, 0xE7, 0x0B, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90]);
        // Unrelated third-party mod conflict at ResolutionGate (0x5F0C60)
        let foreign = [0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22, 0x33, 0x44];
        bytes[0x1F_0C60..0x1F_0C68].copy_from_slice(&foreign);

        let mut img = ExeImage::from_bytes(bytes).unwrap();
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Unknown);
        assert_eq!(img.state(PatchId::HudRouting), PatchState::Patched);
        assert_eq!(img.state(PatchId::LargeAddressAware), PatchState::Patched);
        assert_eq!(img.state(PatchId::PazaakAlternateFirstTurn), PatchState::Partial);
        assert_eq!(img.state(PatchId::PazaakReseedShuffle), PatchState::Legacy);
        assert_eq!(img.state(PatchId::MoviesKeepScreen), PatchState::Legacy);
        assert_eq!(img.state(PatchId::ReleaseHeldKeys), PatchState::Unknown);
        assert_eq!(img.state(PatchId::TooltipRouting), PatchState::Original);

        let restored = img.restore_all().unwrap();
        assert_eq!(restored.len(), 5);
        for expected in [
            PatchId::HudRouting,
            PatchId::LargeAddressAware,
            PatchId::PazaakAlternateFirstTurn,
            PatchId::PazaakReseedShuffle,
            PatchId::MoviesKeepScreen,
        ] {
            assert!(restored.contains(&expected), "expected {expected:?} in restored: {restored:?}");
        }

        // Unrelated conflict bytes remain untouched; every other patch returns to stock
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Unknown);
        assert_eq!(&img.as_bytes()[0x1F_0C60..0x1F_0C68], &foreign);
        for &id in PatchId::ALL {
            if id != PatchId::ResolutionGate {
                assert_eq!(img.state(id), PatchState::Original, "{id:?} should be stock");
            }
        }
        assert!(img.checksum_valid());
    }

    #[test]
    fn empty_diff_operations_are_strict_no_ops_preserving_stale_pe_checksum() {
        // Checksum field in synthetic_stock_pe() sits at pe_off (0x80) + 24 + 64 = 0xD8.
        let mut stale_stock = synthetic_stock_pe();
        for b in &mut stale_stock[0xD8..0xDC] {
            *b ^= 0xFF;
        }
        let mut img = ExeImage::from_bytes(stale_stock.clone()).unwrap();
        assert!(!img.checksum_valid());

        assert!(img.restore(&[PatchId::ResolutionGate]).unwrap().is_empty());
        assert_eq!(img.as_bytes(), stale_stock.as_slice());
        assert!(!img.checksum_valid());

        assert!(img.restore_all().unwrap().is_empty());
        assert_eq!(img.as_bytes(), stale_stock.as_slice());
        assert!(!img.checksum_valid());

        assert!(img.apply(&[]).unwrap().is_empty());
        assert_eq!(img.as_bytes(), stale_stock.as_slice());
        assert!(!img.checksum_valid());

        // Apply one patch, then invalidate its checksum and re-apply the same patch
        img.apply(&[PatchId::ResolutionGate]).unwrap();
        assert!(img.checksum_valid());
        let mut stale_applied = img.into_bytes();
        for b in &mut stale_applied[0xD8..0xDC] {
            *b ^= 0xFF;
        }
        let mut img2 = ExeImage::from_bytes(stale_applied.clone()).unwrap();
        assert!(!img2.checksum_valid());
        assert!(img2.apply(&[PatchId::ResolutionGate]).unwrap().is_empty());
        assert_eq!(img2.as_bytes(), stale_applied.as_slice());
        assert!(!img2.checksum_valid());
    }

    #[test]
    fn catalog_layout_is_disjoint_and_metadata_is_cached_once() {
        catalog::validate_layout().unwrap();

        for &id in PatchId::ALL {
            let meta = id.meta();
            assert!(std::ptr::eq(meta, id.meta()), "PatchMeta must be served from static OnceLock");
            assert_eq!(meta.id, id);
            assert!(!meta.slug.is_empty());
            assert!(!meta.name.is_empty());
            assert!(!meta.short_name.is_empty());
            assert!(!meta.explanation.is_empty());
            assert!(!meta.addresses.is_empty());
            assert!(!meta.hook_addresses.is_empty());
        }

        let reseed = PatchId::PazaakReseedShuffle.meta();
        assert_eq!(reseed.hook_addresses, "0x6e4730, 0x6e4580");
        assert_eq!(reseed.cave_addresses, Some("0x73cf60, 0x73cf80, 0x73cfa0"));
        assert_eq!(reseed.addresses, "0x6e4730, 0x6e4580, 0x73cf60, 0x73cf80, 0x73cfa0");

        let alt = PatchId::PazaakAlternateFirstTurn.meta();
        assert_eq!(alt.hook_addresses, "0x67e783");
        assert_eq!(alt.cave_addresses, Some("0x73cf20"));

        assert_eq!(PatchId::ResolutionGate.meta().cave_addresses, None);
    }

    #[test]
    fn resolve_selector_expands_aliases_deduplicates_and_rejects_invalid_inputs() {
        assert_eq!(resolve_selector("all").unwrap(), PatchId::ALL);
        assert_eq!(resolve_selector("widescreen").unwrap(), PatchId::WIDESCREEN);
        assert_eq!(resolve_selector("pazaak").unwrap(), PatchId::PAZAAK);
        assert_eq!(resolve_selector("stability").unwrap(), PatchId::STABILITY);
        assert_eq!(
            resolve_selector("experiments").unwrap(),
            vec![PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen]
        );
        assert_eq!(
            resolve_selector("  PAZAAK , release-held-keys , reseed-shuffle , ").unwrap(),
            vec![
                PatchId::PazaakAlternateFirstTurn,
                PatchId::PazaakReseedShuffle,
                PatchId::ReleaseHeldKeys,
            ]
        );
        assert!(resolve_selector("").is_err());
        assert!(resolve_selector(" , , ").is_err());
        let err = resolve_selector("widescreen,not-a-patch").unwrap_err();
        assert!(err.contains("not-a-patch"), "unexpected error: {err}");
        assert!(err.contains("resolution-gate"), "error should list valid slugs: {err}");
    }

    // --- Focused thin disk-seam tests (temp directories only for disk-boundary behavior) ---------

    fn temp_dir(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-patch-disk-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn disk_inspect_fails_fast_on_non_pe_and_truncated_files() {
        let dir = temp_dir("inspect-invalid");
        let exe = dir.join("swkotor.exe");
        fs::write(&exe, b"not a valid pe executable").unwrap();

        let err = inspect(&exe).unwrap_err();
        assert!(err.contains("Not a PE executable"), "unexpected error: {err}");

        fs::write(&exe, &synthetic_stock_pe()[..0xB0]).unwrap();
        let err = inspect(&exe).unwrap_err();
        assert!(err.contains("truncated"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_find_backup_recognizes_suite_and_legacy_backups_in_precedence_order() {
        let dir = temp_dir("find-backup");
        let exe = dir.join("swkotor.exe");
        fs::write(&exe, b"").unwrap();
        assert_eq!(find_backup(&exe), None);

        let pz = dir.join("swkotor.exe.pazaak-backup");
        fs::write(&pz, b"pz").unwrap();
        assert_eq!(find_backup(&exe), Some(pz.clone()));

        let ws = dir.join("swkotor.exe.widescreen-backup");
        fs::write(&ws, b"ws").unwrap();
        assert_eq!(find_backup(&exe), Some(ws.clone()));

        let suite = dir.join("swkotor.exe.suite-backup");
        fs::write(&suite, b"suite").unwrap();
        assert_eq!(find_backup(&exe), Some(suite));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_plan_and_commit_replace_atomically_and_create_stock_backup_only_on_first_diff_from_stock() {
        let dir = temp_dir("commit-backup");
        let exe = fake_stock_exe(&dir);
        let stock = fs::read(&exe).unwrap();

        // Empty diff on stock (with stale checksum) skips both backup creation and disk writes
        let mut stale = stock.clone();
        for b in &mut stale[0xD8..0xDC] {
            *b ^= 0xFF;
        }
        fs::write(&exe, &stale).unwrap();
        let noop_plan = plan_patches(&exe, &[PatchId::ResolutionGate], false).unwrap();
        assert!(commit_patches(&exe, noop_plan).unwrap().is_empty());
        assert!(find_backup(&exe).is_none());
        assert_eq!(fs::read(&exe).unwrap(), stale);

        // First actual diff from stock creates swkotor.exe.suite-backup and leaves zero .tmp files
        fs::write(&exe, &stock).unwrap();
        let plan = plan_patches(&exe, &[PatchId::ResolutionGate], true).unwrap();
        let changed = commit_patches(&exe, plan).unwrap();
        assert_eq!(changed, vec![PatchId::ResolutionGate]);
        let bpath = backup_path(&exe);
        assert_eq!(fs::read(&bpath).unwrap(), stock);
        assert_eq!(inspect(&exe).unwrap().backup_path, Some(bpath.clone()));
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2, "expected only exe and suite-backup, got {entries:?}");

        // Already-patched exe without a backup does NOT create a misleading stock backup on later edits
        fs::remove_file(&bpath).unwrap();
        let plan2 = plan_patches(&exe, &[PatchId::TooltipRouting], true).unwrap();
        assert_eq!(commit_patches(&exe, plan2).unwrap(), vec![PatchId::TooltipRouting]);
        assert!(find_backup(&exe).is_none());

        // Existing legacy backup prevents creating a redundant .suite-backup from stock
        fs::write(&exe, &stock).unwrap();
        let legacy_backup = dir.join("swkotor.exe.widescreen-backup");
        fs::write(&legacy_backup, &stock).unwrap();
        let plan3 = plan_patches(&exe, &[PatchId::ResolutionGate], true).unwrap();
        assert_eq!(commit_patches(&exe, plan3).unwrap(), vec![PatchId::ResolutionGate]);
        assert!(!bpath.exists());
        assert_eq!(find_backup(&exe), Some(legacy_backup));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_restore_all_restores_atomically_and_is_no_op_when_already_stock() {
        let dir = temp_dir("restore-all");
        let exe = fake_stock_exe(&dir);
        let stock = fs::read(&exe).unwrap();

        let plan = plan_patches(&exe, PatchId::ALL, true).unwrap();
        commit_patches(&exe, plan).unwrap();
        assert_ne!(fs::read(&exe).unwrap(), stock);

        let restored = restore_all(&exe).unwrap();
        assert_eq!(restored.len(), PatchId::ALL.len());
        assert_eq!(fs::read(&exe).unwrap(), stock);
        let tmp_count = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(tmp_count, 0);

        // No-op restore_all on stock with stale checksum leaves bytes untouched
        let mut stale = stock;
        for b in &mut stale[0xD8..0xDC] {
            *b ^= 0xFF;
        }
        fs::write(&exe, &stale).unwrap();
        assert!(restore_all(&exe).unwrap().is_empty());
        assert_eq!(fs::read(&exe).unwrap(), stale);

        let _ = fs::remove_dir_all(&dir);
    }
}
