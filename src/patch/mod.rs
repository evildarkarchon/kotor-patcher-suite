//! Unified in-memory binary **Patch** engine for `swkotor.exe` (GOG v1.03, x86 PE, image base
//! `0x400000`).
//!
//! Combines:
//! - Widescreen & HUD routing patches (from `kotor-widescreen`)
//! - Pazaak mini-game patches (from `kotor-pazaak-patcher`)
//! - Large Address Aware & experimental input/video stability patches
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
use crate::atomic_fs::{self, AtomicWriteError};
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
    pub fn meta(&self) -> &'static PatchMeta {
        &catalog::entry(*self).meta
    }
}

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
    pub hook_label: &'static str,
    pub hook_addresses: &'static str,
    pub cave_addresses: Option<&'static str>,
}

/// Current byte-level status of a **Patch** in `swkotor.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatchState {
    Stock,
    Applied,
    /// Installed by an earlier version or standalone script; can be cleanly upgraded or reverted.
    Legacy,
    /// Some sites stock, some applied (e.g. interrupted edit); still safe to finish or undo.
    Partial,
    /// Unexpected bytes at one or more sites (different build or conflicting mod). Never modified.
    Conflict,
}

impl PatchState {
    pub fn is_applied(self) -> bool {
        matches!(self, Self::Applied | Self::Legacy)
    }

    pub fn is_modifiable(self) -> bool {
        !matches!(self, Self::Conflict)
    }

    /// Returns `true` when this state has non-stock patch bytes that **Full Undo** can revert.
    pub fn is_removable(self) -> bool {
        matches!(self, Self::Applied | Self::Legacy | Self::Partial)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Stock => "Stock",
            Self::Applied => "Applied",
            Self::Legacy => "Legacy",
            Self::Partial => "Partial",
            Self::Conflict => "Conflict",
        }
    }
}

/// Canonical build classification of `swkotor.exe` derived from [`ExeReport::build_status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExeBuildStatus {
    /// Exact SHA-256 match for stock GOG v1.03 `swkotor.exe`.
    StockOriginal,
    /// One or more **Legacy Patch**es are present (`applied` counts `PatchState::Applied`
    /// separately from `legacy` and `partial`).
    LegacyPatched { applied: usize, legacy: usize, partial: usize },
    /// No **Legacy Patch**es, but one or more interrupted `Partial` **Patch**es are present.
    PartiallyPatched { applied: usize, partial: usize },
    /// No `Legacy` or `Partial` **Patch**es, and one or more `Applied` **Patch**es are active.
    Patched { applied: usize },
    /// Zero `Applied`, `Legacy`, or `Partial` **Patch**es, non-stock SHA-256, and all Widescreen
    /// and Pazaak **Patch** sites still match stock GOG v1.03.
    Recognised,
    /// Incompatible build or conflicting bytes at core Widescreen/Pazaak **Patch** sites.
    Unrecognised,
}

/// Pure in-memory inspection report for `swkotor.exe`.
#[derive(Clone, Debug)]
pub struct ExeReport {
    pub sha256: String,
    pub states: Vec<(PatchId, PatchState)>,
    pub checksum_valid: bool,
}

impl ExeReport {
    pub fn is_known_original(&self) -> bool {
        self.sha256 == catalog::KNOWN_ORIGINAL_SHA256
    }

    /// Classifies `swkotor.exe` in strict precedence order:
    /// `StockOriginal` → `LegacyPatched` → `PartiallyPatched` → `Patched` → `Recognised` → `Unrecognised`.
    pub fn build_status(&self) -> ExeBuildStatus {
        if self.is_known_original() {
            return ExeBuildStatus::StockOriginal;
        }
        let mut applied = 0usize;
        let mut legacy = 0usize;
        let mut partial = 0usize;
        for &id in PatchId::ALL {
            match self.state(id) {
                PatchState::Applied => applied += 1,
                PatchState::Legacy => legacy += 1,
                PatchState::Partial => partial += 1,
                PatchState::Stock | PatchState::Conflict => {}
            }
        }
        if legacy > 0 {
            ExeBuildStatus::LegacyPatched { applied, legacy, partial }
        } else if partial > 0 {
            ExeBuildStatus::PartiallyPatched { applied, partial }
        } else if applied > 0 {
            ExeBuildStatus::Patched { applied }
        } else if self.all_widescreen_recognised() && self.all_pazaak_recognised() {
            ExeBuildStatus::Recognised
        } else {
            ExeBuildStatus::Unrecognised
        }
    }

    pub fn state(&self, id: PatchId) -> PatchState {
        self.states
            .iter()
            .find(|(k, _)| *k == id)
            .map(|(_, s)| *s)
            .unwrap_or(PatchState::Conflict)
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

    /// Returns `true` when any **Patch** is `Applied`, `Legacy`, or `Partial` and can therefore be
    /// reverted by [`ExeImage::restore_all`].
    pub fn has_removable_patches(&self) -> bool {
        PatchId::ALL.iter().any(|&id| self.state(id).is_removable())
    }

    #[cfg(test)]
    pub fn all_stock(&self) -> bool {
        self.states.iter().all(|(_, s)| *s == PatchState::Stock)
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
            .filter(|&id| self.state(id).is_removable())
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
            if st == PatchState::Conflict {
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
            if enable && st == PatchState::Applied {
                continue;
            }
            if !enable && st == PatchState::Stock {
                continue;
            }

            let target_pe = staged.get_or_insert_with(|| self.pe.clone());

            if st == PatchState::Legacy
                && let Some((va, len)) = catalog::legacy_cave_to_clear(id)
            {
                let old_off = target_pe
                    .va_to_file_offset(va, len)
                    .ok_or("Legacy Pazaak cave offset is outside PE sections.")?;
                target_pe.data[old_off..old_off + len].fill(0);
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
    const EXPERIMENT_PATCH_IDS: &[PatchId] = &[
        PatchId::ReleaseHeldKeys,
        PatchId::MoviesKeepScreen,
    ];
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
                            "Unknown patch \"{raw}\". Valid names: all, widescreen, pazaak, stability, experiments, {}.",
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
    catalog::matches_legacy_python_reseed(|va, len| slice_at_va(pe, va, len))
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
            _ => return PatchState::Conflict,
        }
    }
    if patched + legacy == 0 {
        PatchState::Stock
    } else if originals == 0 && legacy > 0 {
        PatchState::Legacy
    } else if originals == 0 {
        PatchState::Applied
    } else {
        PatchState::Partial
    }
}

// --- Thin Disk Wrappers ---------------------------------------------------------------------------

/// Primary one-time **Stock Backup** path written next to `swkotor.exe`.
fn backup_path(exe: &Path) -> PathBuf {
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
    Ok(ExeImage::from_bytes(bytes)?.inspect())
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

    let all_stock = PatchId::ALL.iter().all(|&id| image.state(id) == PatchState::Stock);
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
    write_exe_atomic(exe, &bytes)?;
    Ok(plan.changed)
}

/// **Full Undo** on disk: reads `swkotor.exe` once without SHA-256 hashing, restores every
/// modifiable patch back to stock bytes, and atomically replaces the file only if bytes changed.
pub fn restore_all(exe: &Path) -> Result<Vec<PatchId>, String> {
    let bytes = fs::read(exe).map_err(|e| format!("Couldn't read {}: {e}", exe.display()))?;
    let mut image = ExeImage::from_bytes(bytes)?;
    let restored = image.restore_all()?;
    if !restored.is_empty() {
        write_exe_atomic(exe, image.as_bytes())?;
    }
    Ok(restored)
}

fn write_exe_atomic(exe: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_fs::write_atomic(exe, bytes).map_err(|err| match err {
        AtomicWriteError::Stage(e) => {
            format!("Couldn't write temporary file for {}: {e}", exe.display())
        }
        AtomicWriteError::Commit(e) => format!(
            "Couldn't update {} (is the game still running, or is the folder read-only?): {e}",
            exe.display()
        ),
    })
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

    /// Writes a synthetic PE32 `swkotor.exe` containing standalone `pazaak_patcher.py`'s legacy
    /// `reseed-shuffle` cave at `0x73CF00` (with a valid PE checksum).
    pub(crate) fn write_legacy_pazaak_reseed_exe(dir: &Path) -> PathBuf {
        let mut bytes = synthetic_stock_pe();
        plant_legacy_python_reseed(&mut bytes);
        let mut pe = PeImage::parse(bytes).unwrap();
        pe.update_checksum();
        let path = dir.join("swkotor.exe");
        fs::write(&path, &pe.data).unwrap();
        path
    }

    /// Overwrites the first site of `id` in `exe` with `0x90` NOPs via PE section translation so
    /// `GameInstall` integration tests can induce a `Conflict` without coupling to raw site offsets.
    pub(crate) fn corrupt_patch_site(exe: &Path, id: PatchId) {
        let bytes = fs::read(exe).unwrap();
        let mutated = with_corrupted_site(bytes, id);
        fs::write(exe, &mutated).unwrap();
    }

    /// Applies only the first site of multi-site **Patch** `id` in `exe` (updating the PE
    /// checksum) so integration tests can induce `PatchState::Partial` without coupling to raw
    /// offsets.
    pub(crate) fn make_partial_patch_site(exe: &Path, id: PatchId) {
        let bytes = fs::read(exe).unwrap();
        let mutated = with_partial_patch(bytes, id);
        fs::write(exe, &mutated).unwrap();
    }

    /// Builds an in-memory [`ExeReport`] carrying `KNOWN_ORIGINAL_SHA256` and all-stock patch
    /// states (for verifying `ExeBuildStatus::StockOriginal` formatting without forging a SHA-256
    /// preimage on disk).
    pub(crate) fn stock_original_report() -> ExeReport {
        ExeReport {
            sha256: catalog::KNOWN_ORIGINAL_SHA256.to_string(),
            states: PatchId::ALL.iter().map(|&id| (id, PatchState::Stock)).collect(),
            checksum_valid: true,
        }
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
    fn from_bytes_fails_fast_on_non_pe32_optional_header_even_with_x86_machine() {
        // PE32+ (0x020B) optional header with machine == i386 (0x014C)
        let mut pe32_plus = synthetic_stock_pe();
        assert_eq!(&pe32_plus[0x84..0x86], &0x014Cu16.to_le_bytes());
        pe32_plus[0x98..0x9A].copy_from_slice(&0x020Bu16.to_le_bytes());
        let err = ExeImage::from_bytes(pe32_plus).unwrap_err();
        assert!(err.contains("0x020b"), "unexpected error: {err}");

        // Invalid optional header magic with machine == i386 (0x014C)
        let mut invalid_magic = synthetic_stock_pe();
        invalid_magic[0x98..0x9A].copy_from_slice(&0x0000u16.to_le_bytes());
        let err = ExeImage::from_bytes(invalid_magic).unwrap_err();
        assert!(err.contains("0x0000"), "unexpected error: {err}");
    }

    #[test]
    fn all_eight_patches_coexist_are_idempotent_and_round_trip_byte_identically() {
        let stock = synthetic_stock_pe();
        let mut img = ExeImage::from_bytes(stock.clone()).unwrap();

        let initial = img.inspect();
        assert!(initial.all_stock());
        assert!(initial.checksum_valid);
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
        assert!(img.inspect().all_stock());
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

        assert!(img.inspect().all_stock());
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
            assert_eq!(img.state(PatchId::ReleaseHeldKeys), PatchState::Conflict);

            let changed = img.apply(&order).unwrap();
            assert_eq!(changed, vec![PatchId::PazaakReseedShuffle, PatchId::ReleaseHeldKeys]);
            assert_eq!(img.state(PatchId::PazaakReseedShuffle), PatchState::Applied);
            assert_eq!(img.state(PatchId::ReleaseHeldKeys), PatchState::Applied);
            assert!(img.checksum_valid());

            // Single-batch restore from the legacy state clears 0x73CF00 without aborting on release-held-keys
            let mut img_restore = ExeImage::from_bytes(legacy_bytes.clone()).unwrap();
            let restored = img_restore.restore(&order).unwrap();
            assert_eq!(restored, vec![PatchId::PazaakReseedShuffle]);
            assert_eq!(img_restore.state(PatchId::PazaakReseedShuffle), PatchState::Stock);
            assert_eq!(img_restore.state(PatchId::ReleaseHeldKeys), PatchState::Stock);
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

    /// Plants earlier-suite `movies-keep-screen` (`EB 1F` jump at `0x403EA7`) legacy bytes into a
    /// 1:1 synthetic PE32 image.
    fn plant_legacy_movies_keep_screen(bytes: &mut [u8]) {
        bytes[0x00_3D87..0x00_3D87 + 2].copy_from_slice(&[0xEB, 0x1D]);
        bytes[0x00_3EA7..0x00_3EA7 + 33].copy_from_slice(&[
            0xEB, 0x1F, 0xF0, 0xD1, 0x78, 0x00, 0x80, 0x02, 0x00, 0x00, 0x75, 0x1E, 0x81, 0x3D,
            0xF4, 0xD1, 0x78, 0x00, 0xE0, 0x01, 0x00, 0x00, 0x75, 0x12, 0x80, 0x3D, 0xF8, 0xD1,
            0x78, 0x00, 0x20, 0x75, 0x09,
        ]);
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
        plant_legacy_movies_keep_screen(bytes);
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
        assert!(img_up.inspect().states.iter().any(|(_, s)| *s == PatchState::Legacy));

        let upgraded = img_up
            .apply(&[PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen])
            .unwrap();
        assert_eq!(upgraded, vec![PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen]);
        assert_eq!(img_up.state(PatchId::ReleaseHeldKeys), PatchState::Applied);
        assert_eq!(img_up.state(PatchId::MoviesKeepScreen), PatchState::Applied);
        assert!(img_up.checksum_valid());

        // Restore directly from legacy returns byte-identical stock image
        let mut img_down = ExeImage::from_bytes(legacy).unwrap();
        let restored = img_down
            .restore(&[PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen])
            .unwrap();
        assert_eq!(restored, vec![PatchId::ReleaseHeldKeys, PatchId::MoviesKeepScreen]);
        assert_eq!(img_down.state(PatchId::ReleaseHeldKeys), PatchState::Stock);
        assert_eq!(img_down.state(PatchId::MoviesKeepScreen), PatchState::Stock);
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
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Stock);
        assert_eq!(img.as_bytes(), before.as_slice());

        // Restore rollback: ResolutionGate is applied, then HudRouting conflicts
        img.apply(&[PatchId::ResolutionGate]).unwrap();
        let before_restore = img.as_bytes().to_vec();
        let err = img
            .restore(&[PatchId::ResolutionGate, PatchId::HudRouting])
            .unwrap_err();
        assert!(err.contains("unexpected bytes"), "unexpected error: {err}");
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Applied);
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
        plant_legacy_movies_keep_screen(&mut bytes);
        // Partial PazaakAlternateFirstTurn: patched hook at 0x67E783, stock zeros at 0x73CF20
        bytes[0x27_E783..0x27_E783 + 10]
            .copy_from_slice(&[0xE9, 0x98, 0xE7, 0x0B, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90]);
        // Unrelated third-party mod conflict at ResolutionGate (0x5F0C60)
        let foreign = [0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22, 0x33, 0x44];
        bytes[0x1F_0C60..0x1F_0C68].copy_from_slice(&foreign);

        let mut img = ExeImage::from_bytes(bytes).unwrap();
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Conflict);
        assert_eq!(img.state(PatchId::HudRouting), PatchState::Applied);
        assert_eq!(img.state(PatchId::LargeAddressAware), PatchState::Applied);
        assert_eq!(img.state(PatchId::PazaakAlternateFirstTurn), PatchState::Partial);
        assert_eq!(img.state(PatchId::PazaakReseedShuffle), PatchState::Legacy);
        assert_eq!(img.state(PatchId::MoviesKeepScreen), PatchState::Legacy);
        assert_eq!(img.state(PatchId::ReleaseHeldKeys), PatchState::Conflict);
        assert_eq!(img.state(PatchId::TooltipRouting), PatchState::Stock);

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
        assert_eq!(img.state(PatchId::ResolutionGate), PatchState::Conflict);
        assert_eq!(&img.as_bytes()[0x1F_0C60..0x1F_0C68], &foreign);
        for &id in PatchId::ALL {
            if id != PatchId::ResolutionGate {
                assert_eq!(img.state(id), PatchState::Stock, "{id:?} should be stock");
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

        let mut grouped = Vec::new();
        grouped.extend_from_slice(PatchId::WIDESCREEN);
        grouped.extend_from_slice(PatchId::PAZAAK);
        grouped.extend_from_slice(PatchId::STABILITY);
        assert_eq!(grouped, PatchId::ALL);

        let metas: Vec<&'static PatchMeta> = PatchId::ALL.iter().map(PatchId::meta).collect();
        assert_eq!(metas.len(), 8);
        for (&id, meta) in PatchId::ALL.iter().zip(metas) {
            assert!(std::ptr::eq(meta, id.meta()), "PatchMeta must be served from static OnceLock");
            assert_eq!(meta.id, id);
            assert!(!meta.slug.is_empty());
            assert!(!meta.name.is_empty());
            assert!(!meta.short_name.is_empty());
            assert!(!meta.explanation.is_empty());
            assert!(!meta.addresses.is_empty());
            assert!(meta.hook_label == "hook: " || meta.hook_label == "hooks: ");
            assert!(!meta.hook_addresses.is_empty());
        }

        let reseed = PatchId::PazaakReseedShuffle.meta();
        assert_eq!(reseed.hook_label, "hooks: ");
        assert_eq!(reseed.hook_addresses, "0x6e4730, 0x6e4580");
        assert_eq!(reseed.cave_addresses, Some("0x73cf60, 0x73cf80, 0x73cfa0"));
        assert_eq!(reseed.addresses, "0x6e4730, 0x6e4580, 0x73cf60, 0x73cf80, 0x73cfa0");

        let alt = PatchId::PazaakAlternateFirstTurn.meta();
        assert_eq!(alt.hook_label, "hook: ");
        assert_eq!(alt.hook_addresses, "0x67e783");
        assert_eq!(alt.cave_addresses, Some("0x73cf20"));

        assert_eq!(PatchId::HudRouting.meta().hook_label, "hooks: ");
        assert_eq!(PatchId::ResolutionGate.meta().hook_label, "hook: ");
        assert_eq!(PatchId::ResolutionGate.meta().cave_addresses, None);

        // Glossary-aligned PatchState labels and predicates
        for (state, label, applied, modifiable, removable) in [
            (PatchState::Stock, "Stock", false, true, false),
            (PatchState::Applied, "Applied", true, true, true),
            (PatchState::Legacy, "Legacy", true, true, true),
            (PatchState::Partial, "Partial", false, true, true),
            (PatchState::Conflict, "Conflict", false, false, false),
        ] {
            assert_eq!(state.label(), label);
            assert_eq!(state.is_applied(), applied);
            assert_eq!(state.is_modifiable(), modifiable);
            assert_eq!(state.is_removable(), removable);
        }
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
        assert!(
            err.contains("Valid names: all, widescreen, pazaak, stability, experiments,"),
            "error should list all valid groups including experiments: {err}"
        );
        assert!(err.contains("resolution-gate"), "error should list valid slugs: {err}");
    }

    fn with_partial_patch(bytes: Vec<u8>, id: PatchId) -> Vec<u8> {
        let entry = catalog::entry(id);
        assert!(entry.sites.len() >= 2, "{id:?} must have at least 2 sites to be made Partial");
        let mut pe = PeImage::parse(bytes).unwrap();
        let site = &entry.sites[0];
        let off = pe
            .va_to_file_offset(site.virtual_address, site.patched.len())
            .expect("patch site must map into PE image");
        pe.data[off..off + site.patched.len()].copy_from_slice(&site.patched);
        pe.update_checksum();
        assert_eq!(state_in(&pe, id), PatchState::Partial);
        pe.data
    }

    fn with_corrupted_site(bytes: Vec<u8>, id: PatchId) -> Vec<u8> {
        let mut pe = PeImage::parse(bytes).unwrap();
        let site = &catalog::entry(id).sites[0];
        let off = pe
            .va_to_file_offset(site.virtual_address, site.original.len())
            .expect("patch site must map into PE image");
        pe.data[off..off + site.original.len()].fill(0x90);
        assert_eq!(state_in(&pe, id), PatchState::Conflict);
        pe.data
    }

    #[test]
    fn has_removable_patches_tracks_applied_legacy_and_partial_states_and_ignores_stock_or_conflict() {
        // All stock -> false, restore_all is a no-op
        let mut stock_img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        assert!(!stock_img.inspect().has_removable_patches());
        assert!(stock_img.restore_all().unwrap().is_empty());

        // Applied -> true, then false after restore_all
        let mut applied_img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        applied_img.apply(&[PatchId::LargeAddressAware]).unwrap();
        assert!(applied_img.inspect().has_removable_patches());
        assert_eq!(applied_img.restore_all().unwrap(), vec![PatchId::LargeAddressAware]);
        assert!(!applied_img.inspect().has_removable_patches());

        // Legacy Patch -> true, then false after restore_all
        let mut legacy_bytes = synthetic_stock_pe();
        plant_legacy_python_reseed(&mut legacy_bytes);
        let mut legacy_img = ExeImage::from_bytes(legacy_bytes).unwrap();
        assert!(legacy_img.inspect().has_removable_patches());
        assert_eq!(legacy_img.restore_all().unwrap(), vec![PatchId::PazaakReseedShuffle]);
        assert!(!legacy_img.inspect().has_removable_patches());

        // Partial-only -> true, then false after restore_all
        let partial_bytes = with_partial_patch(synthetic_stock_pe(), PatchId::PazaakAlternateFirstTurn);
        let mut partial_img = ExeImage::from_bytes(partial_bytes).unwrap();
        assert_eq!(partial_img.inspect().total_applied(), 0);
        assert!(partial_img.inspect().has_removable_patches());
        assert_eq!(partial_img.restore_all().unwrap(), vec![PatchId::PazaakAlternateFirstTurn]);
        assert!(!partial_img.inspect().has_removable_patches());

        // Conflict-only -> false, restore_all is a no-op
        let conflict_bytes = with_corrupted_site(synthetic_stock_pe(), PatchId::ResolutionGate);
        let mut conflict_img = ExeImage::from_bytes(conflict_bytes).unwrap();
        assert!(!conflict_img.inspect().has_removable_patches());
        assert!(conflict_img.restore_all().unwrap().is_empty());
    }

    #[test]
    fn build_status_classifies_all_six_variants_from_inspected_images_and_stock_hash() {
        // 1. StockOriginal: exact known stock GOG v1.03 SHA-256
        let stock_report = ExeReport {
            sha256: catalog::KNOWN_ORIGINAL_SHA256.to_string(),
            states: PatchId::ALL.iter().map(|&id| (id, PatchState::Stock)).collect(),
            checksum_valid: true,
        };
        assert_eq!(stock_report.build_status(), ExeBuildStatus::StockOriginal);

        // 2. LegacyPatched: standalone Python reseed-shuffle alone
        let mut legacy_bytes = synthetic_stock_pe();
        plant_legacy_python_reseed(&mut legacy_bytes);
        let legacy_report = ExeImage::from_bytes(legacy_bytes).unwrap().inspect();
        assert_eq!(
            legacy_report.build_status(),
            ExeBuildStatus::LegacyPatched { applied: 0, legacy: 1, partial: 0 }
        );

        // 3. PartiallyPatched: single Partial patch alone
        let partial_bytes = with_partial_patch(synthetic_stock_pe(), PatchId::PazaakAlternateFirstTurn);
        let partial_report = ExeImage::from_bytes(partial_bytes).unwrap().inspect();
        assert_eq!(
            partial_report.build_status(),
            ExeBuildStatus::PartiallyPatched { applied: 0, partial: 1 }
        );

        // 4. Patched: Applied patches alone
        let mut patched_img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        patched_img.apply(PatchId::WIDESCREEN).unwrap();
        assert_eq!(
            patched_img.inspect().build_status(),
            ExeBuildStatus::Patched { applied: 3 }
        );

        // 5a. Recognised: all-stock synthetic PE (non-stock SHA-256, intact Widescreen & Pazaak)
        let synthetic_report = ExeImage::from_bytes(synthetic_stock_pe()).unwrap().inspect();
        assert!(!synthetic_report.is_known_original());
        assert_eq!(synthetic_report.build_status(), ExeBuildStatus::Recognised);

        // 5b. Recognised: Stability-only conflict with intact Widescreen & Pazaak
        let stability_conflict = with_corrupted_site(synthetic_stock_pe(), PatchId::LargeAddressAware);
        let stability_report = ExeImage::from_bytes(stability_conflict).unwrap().inspect();
        assert_eq!(stability_report.state(PatchId::LargeAddressAware), PatchState::Conflict);
        assert_eq!(stability_report.build_status(), ExeBuildStatus::Recognised);

        // 6a. Unrecognised: corrupted Widescreen site
        let ws_conflict = with_corrupted_site(synthetic_stock_pe(), PatchId::ResolutionGate);
        assert_eq!(
            ExeImage::from_bytes(ws_conflict).unwrap().inspect().build_status(),
            ExeBuildStatus::Unrecognised
        );

        // 6b. Unrecognised: corrupted Pazaak site
        let pz_conflict = with_corrupted_site(synthetic_stock_pe(), PatchId::PazaakAlternateFirstTurn);
        assert_eq!(
            ExeImage::from_bytes(pz_conflict).unwrap().inspect().build_status(),
            ExeBuildStatus::Unrecognised
        );
    }

    #[test]
    fn build_status_enforces_strict_precedence_and_separate_counts_on_mixed_patch_states() {
        // Legacy + Applied + Partial -> LegacyPatched with separate counts (Applied does NOT include Legacy)
        let mut mixed_img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        mixed_img.apply(&[PatchId::ResolutionGate, PatchId::LargeAddressAware]).unwrap();
        let mut bytes = mixed_img.into_bytes();
        plant_legacy_python_reseed(&mut bytes);
        plant_legacy_movies_keep_screen(&mut bytes);
        let bytes = with_partial_patch(bytes, PatchId::PazaakAlternateFirstTurn);
        let legacy_mixed = ExeImage::from_bytes(bytes).unwrap().inspect();
        assert_eq!(legacy_mixed.total_applied(), 4); // 2 Applied + 2 Legacy
        assert_eq!(
            legacy_mixed.build_status(),
            ExeBuildStatus::LegacyPatched { applied: 2, legacy: 2, partial: 1 }
        );

        // Applied + Partial (no Legacy) -> PartiallyPatched takes precedence over Patched
        let mut applied_partial_img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        applied_partial_img.apply(&[PatchId::ResolutionGate, PatchId::TooltipRouting]).unwrap();
        let applied_partial_bytes =
            with_partial_patch(applied_partial_img.into_bytes(), PatchId::HudRouting);
        let applied_partial = ExeImage::from_bytes(applied_partial_bytes).unwrap().inspect();
        assert_eq!(
            applied_partial.build_status(),
            ExeBuildStatus::PartiallyPatched { applied: 2, partial: 1 }
        );

        // Applied + unrelated Widescreen Conflict (no Legacy/Partial) -> Patched takes precedence over Unrecognised
        let mut applied_conflict_img = ExeImage::from_bytes(synthetic_stock_pe()).unwrap();
        applied_conflict_img.apply(&[PatchId::LargeAddressAware]).unwrap();
        let applied_conflict_bytes =
            with_corrupted_site(applied_conflict_img.into_bytes(), PatchId::ResolutionGate);
        let applied_conflict = ExeImage::from_bytes(applied_conflict_bytes).unwrap().inspect();
        assert_eq!(applied_conflict.state(PatchId::ResolutionGate), PatchState::Conflict);
        assert_eq!(
            applied_conflict.build_status(),
            ExeBuildStatus::Patched { applied: 1 }
        );

        // StockOriginal SHA-256 takes top precedence unconditionally
        let stock_precedence = ExeReport {
            sha256: catalog::KNOWN_ORIGINAL_SHA256.to_string(),
            states: vec![(PatchId::PazaakReseedShuffle, PatchState::Legacy)],
            checksum_valid: true,
        };
        assert_eq!(stock_precedence.build_status(), ExeBuildStatus::StockOriginal);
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

        // Error path 1: corrupted patch site aborts plan_patches with zero disk writes, no .tmp, and no Stock Backup
        fs::write(&exe, &stock).unwrap();
        corrupt_patch_site(&exe, PatchId::HudRouting);
        let corrupted = fs::read(&exe).unwrap();
        let err = plan_patches(&exe, &[PatchId::ResolutionGate, PatchId::HudRouting], true)
            .err()
            .expect("plan_patches must fail on corrupted site");
        assert!(err.contains("unexpected bytes"), "unexpected error: {err}");
        assert_eq!(fs::read(&exe).unwrap(), corrupted);
        assert!(find_backup(&exe).is_none());
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["swkotor.exe"]);

        // Error path 2: single-patch ReleaseHeldKeys against Legacy Patch reseed-shuffle leaves disk untouched
        let mut legacy_reseed = stock.clone();
        plant_legacy_python_reseed(&mut legacy_reseed);
        fs::write(&exe, &legacy_reseed).unwrap();
        let err = plan_patches(&exe, &[PatchId::ReleaseHeldKeys], true)
            .err()
            .expect("plan_patches must refuse ReleaseHeldKeys when legacy reseed occupies 0x73cf00");
        assert!(err.contains("reseed-shuffle"), "missing reseed-shuffle hint: {err}");
        assert!(err.contains("0x73cf00"), "missing 0x73cf00 hint: {err}");
        assert_eq!(fs::read(&exe).unwrap(), legacy_reseed);
        assert!(find_backup(&exe).is_none());
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["swkotor.exe"]);

        // First actual diff from stock creates swkotor.exe.suite-backup and leaves zero .tmp files
        fs::write(&exe, &stock).unwrap();
        let plan = plan_patches(&exe, &[PatchId::ResolutionGate], true).unwrap();
        let changed = commit_patches(&exe, plan).unwrap();
        assert_eq!(changed, vec![PatchId::ResolutionGate]);
        let bpath = backup_path(&exe);
        assert_eq!(fs::read(&bpath).unwrap(), stock);
        assert_eq!(find_backup(&exe), Some(bpath.clone()));
        assert_eq!(inspect(&exe).unwrap().state(PatchId::ResolutionGate), PatchState::Applied);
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

    #[test]
    fn disk_commit_and_restore_preserve_stage_vs_commit_error_copy_with_zero_tmp_leftovers() {
        let dir = temp_dir("error-copy");
        let exe = fake_stock_exe(&dir);
        // Pre-create Stock Backup so commit_patches goes straight to atomic replacement.
        fs::write(backup_path(&exe), fs::read(&exe).unwrap()).unwrap();

        // 1. Commit error (obstructed target) preserves the game-running / read-only hint and cleans up .tmp.
        let plan_obstructed = plan_patches(&exe, &[PatchId::ResolutionGate], true).unwrap();
        fs::remove_file(&exe).unwrap();
        fs::create_dir(&exe).unwrap();
        let commit_err = commit_patches(&exe, plan_obstructed).unwrap_err();
        assert!(
            commit_err.contains("Couldn't update")
                && commit_err.contains("is the game still running, or is the folder read-only?"),
            "unexpected commit error: {commit_err}"
        );
        let tmp_count = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(tmp_count, 0);

        // 2. Stage error (missing parent directory) preserves temporary-file copy without recreating dir.
        fs::remove_dir(&exe).unwrap();
        fake_stock_exe(&dir);
        let plan_missing_dir = plan_patches(&exe, &[PatchId::ResolutionGate], true).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        let stage_err = commit_patches(&exe, plan_missing_dir).unwrap_err();
        assert!(
            stage_err.contains("Couldn't write temporary file for"),
            "unexpected stage error: {stage_err}"
        );
        assert!(!dir.exists(), "failed commit must not recreate a deleted Game Installation dir");

        // 3. On Windows, restore_all against a read-only-shared open swkotor.exe surfaces the commit hint
        //    and leaves zero .tmp files.
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let lock_dir = temp_dir("restore-locked");
            let lock_exe = fake_stock_exe(&lock_dir);
            let plan = plan_patches(&lock_exe, &[PatchId::ResolutionGate], true).unwrap();
            commit_patches(&lock_exe, plan).unwrap();

            // Hold swkotor.exe open with FILE_SHARE_READ (1) only so fs::read succeeds while rename fails.
            let _running_handle = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&lock_exe)
                .unwrap();
            let err = restore_all(&lock_exe).unwrap_err();
            assert!(
                err.contains("Couldn't update")
                    && err.contains("is the game still running, or is the folder read-only?"),
                "unexpected restore_all commit error: {err}"
            );
            let tmp_count = fs::read_dir(&lock_dir)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp"))
                .count();
            assert_eq!(tmp_count, 0);
            drop(_running_handle);
            let _ = fs::remove_dir_all(&lock_dir);
        }
    }
}
