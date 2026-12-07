//! Unified binary patch engine for `swkotor.exe` (GOG v1.03, x86 PE, image base `0x400000`).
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
//! Legacy installs of `kotor-widescreen` and Python `pazaak_patcher.py` (whose reseed helper lived
//! at `0x73CF00`) are recognized automatically so they can be cleanly upgraded or reverted.

use crate::pe::{self, PeImage};
use crate::x86::{self, Assembler};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// SHA-256 of the stock GOG v1.03 `swkotor.exe` (4,042,752 bytes).
pub const KNOWN_ORIGINAL_SHA256: &str =
    "9c10e0450a6eeca417e036e3cde7474fed1f0a92aab018446d156944dea91435";

/// Image base of `swkotor.exe` v1.03.
pub const IMAGE_BASE: u32 = 0x0040_0000;

/// Verified zero-padding region at the end of executable `.text` (`0x401000..0x73D000`).
pub const CAVE_REGION_START: u32 = 0x0073_C1D0;
pub const CAVE_REGION_END: u32 = 0x0073_D000;

// --- Pazaak addresses (GOG v1.03, verified via REA/Ghidra) ----------------------------------------

/// CRT `srand(unsigned int)` (`cdecl`, one argument).
pub const VA_SRAND: u32 = 0x006F_C43A;
/// `CSWGuiPazaakGame` new-set state initialization: `MOV dword ptr [ESI+0x86d4], 0`.
pub const VA_NEW_SET_STATE: u32 = 0x0067_E783;
pub const VA_NEW_SET_RESUME: u32 = 0x0067_E78D;
const GUI_STATE_OFFSET: u32 = 0x86D4;
const GUI_FLAGS_OFFSET: u32 = 0x86DC;
const TOGGLE_BIT: u32 = 0x100;
const STATE_PLAYER_TURN: i32 = 0;
const STATE_OPPONENT_TURN: i32 = 5;

/// Main-deck Fisher–Yates shuffle prologue (`SUB ESP, 0x14c`).
pub const VA_DECK_SHUFFLE: u32 = 0x006E_4730;
/// 4-card hand deal prologue (`PUSH EBX; PUSH EBP; PUSH ESI; PUSH EDI; MOV EDI, [ESP+0x14]`).
pub const VA_HAND_DEAL: u32 = 0x006E_4580;

// --- Non-overlapping code cave addresses ----------------------------------------------------------

pub const VA_CAVE_RELEASE_HELD_KEYS: u32 = 0x0073_CF00;
pub const VA_CAVE_PAZAAK_ALTERNATE: u32 = 0x0073_CF20;
pub const VA_CAVE_PAZAAK_DECK_SHUFFLE: u32 = 0x0073_CF60;
pub const VA_CAVE_PAZAAK_HAND_DEAL: u32 = 0x0073_CF80;
pub const VA_CAVE_PAZAAK_RESEED_HELPER: u32 = 0x0073_CFA0;
/// Legacy cave address used by standalone Python `pazaak_patcher.py` for the reseed helper.
const VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER: u32 = 0x0073_CF00;

/// Logical group of a binary patch in the suite.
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

/// Stable identifier for every binary patch in the suite.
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

/// Every patch in canonical display/inspection order.
pub const ALL_PATCH_IDS: &[PatchId] = &[
    PatchId::ResolutionGate,
    PatchId::HudRouting,
    PatchId::TooltipRouting,
    PatchId::PazaakAlternateFirstTurn,
    PatchId::PazaakReseedShuffle,
    PatchId::LargeAddressAware,
    PatchId::ReleaseHeldKeys,
    PatchId::MoviesKeepScreen,
];

pub const WIDESCREEN_PATCH_IDS: &[PatchId] = &[
    PatchId::ResolutionGate,
    PatchId::HudRouting,
    PatchId::TooltipRouting,
];

pub const PAZAAK_PATCH_IDS: &[PatchId] = &[
    PatchId::PazaakAlternateFirstTurn,
    PatchId::PazaakReseedShuffle,
];

pub const STABILITY_PATCH_IDS: &[PatchId] = &[
    PatchId::LargeAddressAware,
    PatchId::ReleaseHeldKeys,
    PatchId::MoviesKeepScreen,
];

pub const EXPERIMENT_PATCH_IDS: &[PatchId] = &[
    PatchId::ReleaseHeldKeys,
    PatchId::MoviesKeepScreen,
];

/// One contiguous byte replacement inside `swkotor.exe`.
#[derive(Clone, Debug)]
pub struct Site {
    pub virtual_address: u32,
    pub file_offset: usize,
    pub is_cave: bool,
    pub original: Vec<u8>,
    pub patched: Vec<u8>,
}

/// Definition of one user-selectable binary patch.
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
}

impl PatchDef {
    /// Formatted list of virtual addresses touched by this patch.
    pub fn addresses(&self) -> String {
        self.sites
            .iter()
            .map(|s| format!("0x{:x}", s.virtual_address))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Formatted list of cave virtual addresses (empty if no caves are used).
    pub fn cave_addresses(&self) -> String {
        self.sites
            .iter()
            .filter(|s| s.is_cave)
            .map(|s| format!("0x{:x}", s.virtual_address))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Current byte-level status of a patch in `swkotor.exe`.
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
        self.sha256 == KNOWN_ORIGINAL_SHA256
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
        self.category_recognised(WIDESCREEN_PATCH_IDS)
    }

    #[cfg(test)]
    pub fn all_widescreen_patched(&self) -> bool {
        WIDESCREEN_PATCH_IDS.iter().all(|id| self.state(*id).is_applied())
    }

    pub fn all_pazaak_recognised(&self) -> bool {
        self.category_recognised(PAZAAK_PATCH_IDS)
    }

    pub fn applied_count(&self, ids: &[PatchId]) -> usize {
        ids.iter().filter(|id| self.state(**id).is_applied()).count()
    }

    pub fn total_applied(&self) -> usize {
        self.applied_count(ALL_PATCH_IDS)
    }

    pub fn any_legacy(&self) -> bool {
        self.states.iter().any(|(_, s)| *s == PatchState::Legacy)
    }

    #[cfg(test)]
    pub fn all_original(&self) -> bool {
        self.states.iter().all(|(_, s)| *s == PatchState::Original)
    }
}

// --- Cave builders (x86) --------------------------------------------------------------------------

/// Builds the shared `srand(rdtsc_low32)` subroutine preserving `ECX` (`this`) and `EDX`.
pub fn build_reseed_helper(base_va: u32) -> Vec<u8> {
    let mut a = Assembler::new(base_va);
    a.raw(&[0x51]); // push ecx
    a.raw(&[0x52]); // push edx
    a.raw(&[0x0F, 0x31]); // rdtsc -> EDX:EAX
    a.raw(&[0x50]); // push eax
    a.call(VA_SRAND); // call srand
    a.raw(&[0x83, 0xC4, 0x04]); // add esp, 4
    a.raw(&[0x5A]); // pop edx
    a.raw(&[0x59]); // pop ecx
    a.raw(&[0xC3]); // ret
    a.finish()
}

/// Builds the `alternate-first-turn` cave at `base_va`.
pub fn build_pazaak_alternate_cave(base_va: u32) -> Vec<u8> {
    let mut a = Assembler::new(base_va);
    // mov eax, [esi + 0x86dc]
    a.raw(&[0x8B, 0x86]).raw(&GUI_FLAGS_OFFSET.to_le_bytes());
    // test ah, 1 (bit 0x100)
    a.raw(&[0xF6, 0xC4, (TOGGLE_BIT >> 8) as u8]);
    // mov dword ptr [esi + 0x86d4], 0  (player opens; flags preserved)
    a.raw(&x86::mov_esi_disp32_imm32(GUI_STATE_OFFSET, STATE_PLAYER_TURN));
    let set_opponent = x86::mov_esi_disp32_imm32(GUI_STATE_OFFSET, STATE_OPPONENT_TURN);
    // jz skip
    a.raw(&[0x74, set_opponent.len() as u8]);
    // mov dword ptr [esi + 0x86d4], 5  (opponent opens)
    a.raw(&set_opponent);
    // xor eax, 0x100
    a.raw(&[0x35]).raw(&TOGGLE_BIT.to_le_bytes());
    // mov [esi + 0x86dc], eax
    a.raw(&[0x89, 0x86]).raw(&GUI_FLAGS_OFFSET.to_le_bytes());
    // jmp back into new-set routine
    a.jmp(VA_NEW_SET_RESUME);
    a.finish()
}

/// Builds the `reseed-shuffle` deck-shuffle trampoline calling `helper_va`.
pub fn build_deck_shuffle_cave(base_va: u32, helper_va: u32) -> Vec<u8> {
    let mut a = Assembler::new(base_va);
    a.call(helper_va);
    a.raw(&[0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00]); // sub esp, 0x14c
    a.jmp(VA_DECK_SHUFFLE + 6);
    a.finish()
}

/// Builds the `reseed-shuffle` hand-deal trampoline calling `helper_va`.
pub fn build_hand_deal_cave(base_va: u32, helper_va: u32) -> Vec<u8> {
    let mut a = Assembler::new(base_va);
    a.call(helper_va);
    a.raw(&[0x53, 0x55, 0x56, 0x57]); // push ebx; push ebp; push esi; push edi
    a.raw(&[0x8B, 0x7C, 0x24, 0x14]); // mov edi, [esp + 0x14]
    a.jmp(VA_HAND_DEAL + 8);
    a.finish()
}

fn site(va: u32, is_cave: bool, original: &[u8], patched: &[u8]) -> Site {
    Site {
        virtual_address: va,
        file_offset: (va - IMAGE_BASE) as usize,
        is_cave,
        original: original.to_vec(),
        patched: patched.to_vec(),
    }
}

/// Returns the full definition of patch `id`.
pub fn definition(id: PatchId) -> PatchDef {
    match id {
        PatchId::ResolutionGate => PatchDef {
            id,
            slug: "resolution-gate",
            name: "Allow every screen size",
            short_name: "Resolution gate",
            category: PatchCategory::Widescreen,
            experimental: false,
            explanation: "Bypasses the 5-resolution whitelist in sub_5f0c60 so both swkotor.ini and the in-game Options menu accept every 32-bit mode your monitor reports.",
            sites: vec![site(
                0x005F_0C60,
                false,
                &[0x8B, 0x44, 0x24, 0x04, 0x3D, 0x20, 0x03, 0x00],
                &[0xB8, 0x01, 0x00, 0x00, 0x00, 0xC2, 0x08, 0x00],
            )],
        },
        PatchId::HudRouting => PatchDef {
            id,
            slug: "hud-routing",
            name: "Use made-to-fit HUD for non-standard sizes",
            short_name: "HUD routing",
            category: PatchCategory::Widescreen,
            experimental: false,
            explanation: "Rewrites the width-only HUD chooser in sub_68c100 to match width and height together. Built-in sizes keep native layouts; all other sizes load the generated Override HUD.",
            sites: vec![
                site(
                    0x0068_C4DE,
                    false,
                    &[
                        0x0F, 0xBF, 0x41, 0x6C, 0x3D, 0x00, 0x04, 0x00, 0x00, 0xB3, 0x29, 0x88, 0x9C, 0x24,
                        0xD4, 0x01, 0x00, 0x00, 0x74, 0x71, 0x3D, 0x00, 0x05, 0x00, 0x00, 0x74, 0x30, 0x3D,
                        0x40, 0x06, 0x00, 0x00, 0x74, 0x15,
                    ],
                    &[
                        0xB3, 0x29, 0x88, 0x9C, 0x24, 0xD4, 0x01, 0x00, 0x00, 0x8B, 0x41, 0x6C, 0x3D, 0x00,
                        0x04, 0x00, 0x03, 0x74, 0x72, 0x3D, 0x40, 0x06, 0xB0, 0x04, 0x74, 0x1D, 0xEB, 0x2F,
                        0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
                    ],
                ),
                site(
                    0x0068_C529,
                    false,
                    &[
                        0x0F, 0xBF, 0x41, 0x6E, 0x2D, 0xC0, 0x03, 0x00, 0x00, 0x74, 0x1A, 0x83, 0xE8, 0x40,
                        0x75, 0x44,
                    ],
                    &[
                        0x3D, 0x00, 0x05, 0xC0, 0x03, 0x74, 0x1E, 0x3D, 0x00, 0x05, 0x00, 0x04, 0x75, 0xC9,
                        0x90, 0x90,
                    ],
                ),
            ],
        },
        PatchId::TooltipRouting => PatchDef {
            id,
            slug: "tooltip-routing",
            name: "Load tooltips at 1280-wide sizes",
            short_name: "1280px tooltips",
            category: PatchCategory::Widescreen,
            experimental: false,
            explanation: "Fixes sub_6277c0 skipping tooltip panel loading at 1280x720 and 1280x800 by routing them to the generated full-screen tooltip panel.",
            sites: vec![site(0x0062_785F, false, &[0x75, 0x59], &[0x75, 0x3F])],
        },
        PatchId::PazaakAlternateFirstTurn => {
            let orig = [0xC7, 0x86, 0xD4, 0x86, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
            let hook = x86::detour_site(VA_NEW_SET_STATE, VA_CAVE_PAZAAK_ALTERNATE, orig.len());
            let cave = build_pazaak_alternate_cave(VA_CAVE_PAZAAK_ALTERNATE);
            let zeros = vec![0u8; cave.len()];
            PatchDef {
                id,
                slug: "alternate-first-turn",
                name: "Alternate who opens each Pazaak set",
                short_name: "Alternate first turn",
                category: PatchCategory::Pazaak,
                experimental: false,
                explanation: "In stock KotOR you open every Pazaak set, handing the AI a permanent second-mover advantage. This alternates who opens each set (you open set 1, opponent opens set 2, including after ties).",
                sites: vec![
                    site(VA_NEW_SET_STATE, false, &orig, &hook),
                    site(VA_CAVE_PAZAAK_ALTERNATE, true, &zeros, &cave),
                ],
            }
        }
        PatchId::PazaakReseedShuffle => {
            let deck_orig = [0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00];
            let deck_hook = x86::detour_site(VA_DECK_SHUFFLE, VA_CAVE_PAZAAK_DECK_SHUFFLE, deck_orig.len());
            let deck_cave = build_deck_shuffle_cave(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_PAZAAK_RESEED_HELPER);

            let hand_orig = [0x53, 0x55, 0x56, 0x57, 0x8B, 0x7C, 0x24, 0x14];
            let hand_hook = x86::detour_site(VA_HAND_DEAL, VA_CAVE_PAZAAK_HAND_DEAL, hand_orig.len());
            let hand_cave = build_hand_deal_cave(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_PAZAAK_RESEED_HELPER);

            let helper = build_reseed_helper(VA_CAVE_PAZAAK_RESEED_HELPER);
            PatchDef {
                id,
                slug: "reseed-shuffle",
                name: "Reseed RNG before Pazaak shuffles and deals",
                short_name: "Reseed deck & hand",
                category: PatchCategory::Pazaak,
                experimental: false,
                explanation: "Reseeds CRT rand() from the CPU timestamp counter (RDTSC) immediately before each 40-card main deck shuffle and 4-card side-hand deal, isolating Pazaak from the shared grass-renderer RNG.",
                sites: vec![
                    site(VA_DECK_SHUFFLE, false, &deck_orig, &deck_hook),
                    site(VA_HAND_DEAL, false, &hand_orig, &hand_hook),
                    site(VA_CAVE_PAZAAK_DECK_SHUFFLE, true, &vec![0u8; deck_cave.len()], &deck_cave),
                    site(VA_CAVE_PAZAAK_HAND_DEAL, true, &vec![0u8; hand_cave.len()], &hand_cave),
                    site(VA_CAVE_PAZAAK_RESEED_HELPER, true, &vec![0u8; helper.len()], &helper),
                ],
            }
        }
        PatchId::LargeAddressAware => PatchDef {
            id,
            slug: "large-address-aware",
            name: "Allow up to 4 GB of memory (Large Address Aware)",
            short_name: "4 GB memory (LAA)",
            category: PatchCategory::Stability,
            experimental: false,
            explanation: "Sets IMAGE_FILE_LARGE_ADDRESS_AWARE (0x0020) in the PE header so 64-bit Windows gives KotOR 4 GB instead of 2 GB, reducing out-of-memory crashes at high resolutions and during screenshots.",
            sites: vec![site(0x0040_0926, false, &[0x0F, 0x01], &[0x2F, 0x01])],
        },
        PatchId::ReleaseHeldKeys => PatchDef {
            id,
            slug: "release-held-keys",
            name: "Release held Ctrl/Shift keys on focus return",
            short_name: "Release held keys",
            category: PatchCategory::Stability,
            experimental: true,
            explanation: "Clears stuck Ctrl (mouse-look, 0x8338F0) and Shift (0x8338F8) hold flags whenever the game regains input focus after window rebuilds or Alt-Tab. Mouse buttons are left untouched.",
            sites: vec![
                site(
                    0x005E_3CA7,
                    false,
                    &[0xE8, 0x64, 0xF3, 0xFF, 0xFF],
                    &[0xE8, 0x54, 0x92, 0x15, 0x00],
                ),
                site(
                    VA_CAVE_RELEASE_HELD_KEYS,
                    true,
                    &[0u8; 26],
                    &[
                        0x83, 0x25, 0xF0, 0x38, 0x83, 0x00, 0x00, // and dword [0x8338f0], 0
                        0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, // (mouse flag untouched)
                        0x83, 0x25, 0xF8, 0x38, 0x83, 0x00, 0x00, // and dword [0x8338f8], 0
                        0xE9, 0xF6, 0x60, 0xEA, 0xFF, // jmp 0x5e3010
                    ],
                ),
            ],
        },
        PatchId::MoviesKeepScreen => PatchDef {
            id,
            slug: "movies-keep-screen",
            name: "Keep screen size for movies, cutscenes & area loads",
            short_name: "Keep size for movies",
            category: PatchCategory::Stability,
            experimental: true,
            explanation: "Skips redundant 640x480 resolution switches and OpenGL context rebuilds before/after movies, cutscenes, and area loads while keeping the initial startup switch. Helps prevent NVIDIA driver crashes.",
            sites: vec![
                site(0x0040_3D87, false, &[0x6A, 0x00], &[0xEB, 0x1D]),
                site(
                    0x0040_3EA7,
                    false,
                    &[
                        0x81, 0x3D, 0xF0, 0xD1, 0x78, 0x00, 0x80, 0x02, 0x00, 0x00, 0x75, 0x1E, 0x81, 0x3D,
                        0xF4, 0xD1, 0x78, 0x00, 0xE0, 0x01, 0x00, 0x00, 0x75, 0x12, 0x80, 0x3D, 0xF8, 0xD1,
                        0x78, 0x00, 0x20, 0x75, 0x09,
                    ],
                    &[
                        0xA1, 0xD4, 0xD1, 0x78, 0x00, // mov eax, [0x78d1d4]
                        0x3B, 0x05, 0xF0, 0xD1, 0x78, 0x00, // cmp eax, [0x78d1f0]
                        0x75, 0x1D, // jne 0x403ed1
                        0xA1, 0xD8, 0xD1, 0x78, 0x00, // mov eax, [0x78d1d8]
                        0x3B, 0x05, 0xF4, 0xD1, 0x78, 0x00, // cmp eax, [0x78d1f4]
                        0x75, 0x10, // jne 0x403ed1
                        0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
                    ],
                ),
            ],
        },
    }
}

/// Resolves a CLI slug or category alias (`widescreen`, `pazaak`, `stability`, `all`) to patch IDs.
pub fn resolve_selector(spec: &str) -> Result<Vec<PatchId>, String> {
    let mut out = Vec::new();
    for raw in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        let batch: Vec<PatchId> = match lower.as_str() {
            "all" => ALL_PATCH_IDS.to_vec(),
            "widescreen" => WIDESCREEN_PATCH_IDS.to_vec(),
            "pazaak" => PAZAAK_PATCH_IDS.to_vec(),
            "stability" => STABILITY_PATCH_IDS.to_vec(),
            "experiments" => EXPERIMENT_PATCH_IDS.to_vec(),
            slug => {
                let found = ALL_PATCH_IDS
                    .iter()
                    .copied()
                    .find(|id| definition(*id).slug == slug);
                match found {
                    Some(id) => vec![id],
                    None => {
                        let valid: Vec<&str> = ALL_PATCH_IDS.iter().map(|id| definition(*id).slug).collect();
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

/// Verifies every patch's sites and caves fit within the padding region and never overlap.
pub fn validate_layout() -> Result<(), String> {
    let mut spans: Vec<(u32, u32, &'static str)> = Vec::new();
    for &id in ALL_PATCH_IDS {
        let def = definition(id);
        for s in &def.sites {
            if s.original.len() != s.patched.len() {
                return Err(format!("{} site 0x{:x} length mismatch", def.slug, s.virtual_address));
            }
            let start = s.virtual_address;
            let end = start + s.patched.len() as u32;
            if s.is_cave && (start < CAVE_REGION_START || end > CAVE_REGION_END) {
                return Err(format!(
                    "{} cave 0x{:x}-0x{:x} lies outside padding region 0x{:x}-0x{:x}",
                    def.slug, start, end, CAVE_REGION_START, CAVE_REGION_END
                ));
            }
            spans.push((start, end, def.slug));
        }
    }
    spans.sort_by_key(|&(start, _, _)| start);
    for pair in spans.windows(2) {
        let (s1, e1, n1) = pair[0];
        let (s2, _, n2) = pair[1];
        if e1 > s2 {
            return Err(format!("Patch site collision between {n1} (0x{s1:x}-0x{e1:x}) and {n2} (0x{s2:x})"));
        }
    }
    Ok(())
}

// --- Legacy byte detection ------------------------------------------------------------------------

const LEGACY_RELEASE_CAVE: &[u8] = &[
    0x83, 0x25, 0xF0, 0x38, 0x83, 0x00, 0x00,
    0x83, 0x25, 0xF4, 0x38, 0x83, 0x00, 0x00,
    0x83, 0x25, 0xF8, 0x38, 0x83, 0x00, 0x00,
    0xE9, 0xF6, 0x60, 0xEA, 0xFF,
];

const LEGACY_MOVIES_SITE2: &[u8] = &[
    0xEB, 0x1F, 0xF0, 0xD1, 0x78, 0x00, 0x80, 0x02, 0x00, 0x00, 0x75, 0x1E, 0x81, 0x3D, 0xF4, 0xD1,
    0x78, 0x00, 0xE0, 0x01, 0x00, 0x00, 0x75, 0x12, 0x80, 0x3D, 0xF8, 0xD1, 0x78, 0x00, 0x20, 0x75,
    0x09,
];

fn slice_at(bytes: &[u8], file_offset: usize, len: usize) -> Option<&[u8]> {
    bytes.get(file_offset..file_offset + len)
}

/// Checks whether standalone Python `pazaak_patcher.py`'s `reseed-shuffle` layout (helper at
/// `0x73CF00`) is installed in `bytes`.
fn is_legacy_python_reseed(bytes: &[u8]) -> bool {
    let def = definition(PatchId::PazaakReseedShuffle);
    let legacy_deck_cave = build_deck_shuffle_cave(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
    let legacy_hand_cave = build_hand_deal_cave(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
    let legacy_helper = build_reseed_helper(VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);

    let deck_hook_ok = slice_at(bytes, def.sites[0].file_offset, def.sites[0].patched.len()) == Some(&def.sites[0].patched);
    let hand_hook_ok = slice_at(bytes, def.sites[1].file_offset, def.sites[1].patched.len()) == Some(&def.sites[1].patched);
    let deck_cave_ok = slice_at(bytes, def.sites[2].file_offset, legacy_deck_cave.len()) == Some(&legacy_deck_cave);
    let hand_cave_ok = slice_at(bytes, def.sites[3].file_offset, legacy_hand_cave.len()) == Some(&legacy_hand_cave);
    let helper_old_ok = slice_at(bytes, (VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER - IMAGE_BASE) as usize, legacy_helper.len()) == Some(&legacy_helper);
    let helper_new_empty = slice_at(bytes, def.sites[4].file_offset, def.sites[4].original.len()) == Some(&def.sites[4].original);

    deck_hook_ok && hand_hook_ok && deck_cave_ok && hand_cave_ok && helper_old_ok && helper_new_empty
}

fn is_legacy_site(id: PatchId, s: &Site, found: &[u8]) -> bool {
    match (id, s.virtual_address) {
        (PatchId::ReleaseHeldKeys, VA_CAVE_RELEASE_HELD_KEYS) => found == LEGACY_RELEASE_CAVE,
        (PatchId::MoviesKeepScreen, 0x0040_3EA7) => found == LEGACY_MOVIES_SITE2,
        _ => false,
    }
}

fn state_in(bytes: &[u8], id: PatchId) -> PatchState {
    if id == PatchId::PazaakReseedShuffle && is_legacy_python_reseed(bytes) {
        return PatchState::Legacy;
    }
    let def = definition(id);
    let mut originals = 0usize;
    let mut patched = 0usize;
    let mut legacy = 0usize;
    for s in &def.sites {
        match slice_at(bytes, s.file_offset, s.original.len()) {
            Some(found) if found == s.original.as_slice() => originals += 1,
            Some(found) if found == s.patched.as_slice() => patched += 1,
            Some(found) if is_legacy_site(id, s, found) => legacy += 1,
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

// --- Backups & Inspection -------------------------------------------------------------------------

/// Primary one-time backup path written next to `swkotor.exe`.
pub fn backup_path(exe: &Path) -> PathBuf {
    exe.with_file_name("swkotor.exe.suite-backup")
}

/// Finds any existing stock backup written by this suite or either legacy standalone patcher.
pub fn find_existing_backup(exe: &Path) -> Option<PathBuf> {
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

/// Inspects `swkotor.exe` and returns its SHA-256, patch states, backup status, and checksum status.
pub fn inspect(exe: &Path) -> Result<ExeReport, String> {
    let bytes = fs::read(exe).map_err(|e| format!("Couldn't read {}: {e}", exe.display()))?;
    let sha256 = hex(&Sha256::digest(&bytes));
    let checksum_valid = PeImage::parse(bytes.clone())
        .map(|pe| pe.stored_checksum() == pe.compute_checksum())
        .unwrap_or(false);
    let states = ALL_PATCH_IDS.iter().map(|&id| (id, state_in(&bytes, id))).collect();
    Ok(ExeReport {
        sha256,
        states,
        backup_path: find_existing_backup(exe),
        checksum_valid,
    })
}

// --- Applying & Restoring -------------------------------------------------------------------------

/// Applies (`enable = true`) or reverts (`enable = false`) the selected patches in one atomic
/// transaction, updating the PE optional-header checksum.
///
/// Returns the list of patch IDs that actually changed (or upgraded from legacy).
pub fn apply_patches(exe: &Path, ids: &[PatchId], enable: bool) -> Result<Vec<PatchId>, String> {
    validate_layout()?;
    let bytes = fs::read(exe).map_err(|e| format!("Couldn't read {}: {e}", exe.display()))?;
    let mut img = PeImage::parse(bytes)?;

    // Verify backup before mutating an untouched stock binary.
    if enable && find_existing_backup(exe).is_none() {
        let untouched = ALL_PATCH_IDS.iter().all(|&id| state_in(&img.data, id) == PatchState::Original);
        if untouched {
            let bpath = backup_path(exe);
            fs::copy(exe, &bpath)
                .map_err(|e| format!("Couldn't create backup {}: {e}", bpath.display()))?;
        }
    }

    // Plan every write from the current image before mutating anything.
    let mut writes: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut changed: Vec<PatchId> = Vec::new();

    for &id in ids {
        let def = definition(id);
        let st = state_in(&img.data, id);
        if st == PatchState::Unknown {
            return Err(format!(
                "\"{}\" cannot be {}: unexpected bytes found at {}. This may be a different game build or a conflicting mod. Nothing was written.",
                def.name,
                if enable { "applied" } else { "reverted" },
                def.addresses()
            ));
        }
        if enable && st == PatchState::Patched {
            continue;
        }
        if !enable && st == PatchState::Original {
            continue;
        }

        // Special handling for legacy Python reseed-shuffle helper occupying 0x73CF00.
        if id == PatchId::PazaakReseedShuffle && st == PatchState::Legacy {
            let old_helper_len = build_reseed_helper(VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER).len();
            let old_off = img
                .va_to_file_offset(VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER, old_helper_len)
                .ok_or("Legacy Pazaak cave offset is outside PE sections.")?;
            writes.push((old_off, vec![0u8; old_helper_len]));
        }

        for s in &def.sites {
            let off = img
                .va_to_file_offset(s.virtual_address, s.original.len())
                .ok_or_else(|| format!("Address 0x{:x} is not backed by PE file data.", s.virtual_address))?;
            if off != s.file_offset {
                return Err(format!(
                    "PE section mapping mismatch at 0x{:x} (got offset 0x{off:x}, expected 0x{:x}). Nothing was written.",
                    s.virtual_address, s.file_offset
                ));
            }
            let target = if enable { &s.patched } else { &s.original };
            writes.push((off, target.clone()));
        }
        changed.push(id);
    }

    if changed.is_empty() {
        return Ok(changed);
    }

    for (off, payload) in writes {
        img.data[off..off + payload.len()].copy_from_slice(&payload);
    }
    img.update_checksum();
    pe::write_atomic(exe, &img.data)?;
    Ok(changed)
}

/// Convenience helper for toggling a single patch with a human-readable status message.
pub fn toggle_one(exe: &Path, id: PatchId, enable: bool) -> Result<String, String> {
    let def = definition(id);
    let changed = apply_patches(exe, &[id], enable)?;
    if changed.is_empty() {
        Ok(format!("{}: already {}.", def.name, if enable { "applied" } else { "stock" }))
    } else {
        Ok(format!("{}: {}.", def.name, if enable { "applied" } else { "restored to stock" }))
    }
}

/// Applies or restores all core widescreen patches.
pub fn apply_widescreen(exe: &Path, enable: bool) -> Result<String, String> {
    let changed = apply_patches(exe, WIDESCREEN_PATCH_IDS, enable)?;
    Ok(if enable {
        if changed.is_empty() {
            "Widescreen patches are already applied.".into()
        } else {
            "Applied widescreen & HUD routing patches.".into()
        }
    } else if changed.is_empty() {
        "Widescreen patches are already at stock.".into()
    } else {
        "Restored original widescreen & HUD routing code.".into()
    })
}

/// Applies or restores all Pazaak patches.
pub fn apply_pazaak(exe: &Path, enable: bool) -> Result<String, String> {
    let changed = apply_patches(exe, PAZAAK_PATCH_IDS, enable)?;
    Ok(if enable {
        if changed.is_empty() {
            "Pazaak patches are already applied.".into()
        } else {
            "Applied Pazaak fixes (alternate first turn & RDTSC shuffle reseed).".into()
        }
    } else if changed.is_empty() {
        "Pazaak patches are already at stock.".into()
    } else {
        "Restored original Pazaak code.".into()
    })
}

/// Restores every modifiable patch in the suite back to stock bytes.
pub fn restore_all(exe: &Path) -> Result<Vec<PatchId>, String> {
    let report = inspect(exe)?;
    let removable: Vec<PatchId> = ALL_PATCH_IDS
        .iter()
        .copied()
        .filter(|&id| report.state(id).is_applied() || report.state(id) == PatchState::Partial)
        .collect();
    apply_patches(exe, &removable, false)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a valid PE32 image large enough to hold every patch site with stock bytes populated.
    fn fake_stock_exe(dir: &Path) -> PathBuf {
        let mut data = crate::pe::tests::minimal_pe(0x34_0000);
        for &id in ALL_PATCH_IDS {
            let def = definition(id);
            for s in &def.sites {
                data[s.file_offset..s.file_offset + s.original.len()].copy_from_slice(&s.original);
            }
        }
        let mut img = PeImage::parse(data).unwrap();
        img.update_checksum();
        let path = dir.join("swkotor.exe");
        fs::write(&path, &img.data).unwrap();
        path
    }

    #[test]
    fn layout_is_valid_and_disjoint() {
        validate_layout().unwrap();
    }

    #[test]
    fn pazaak_alternate_cave_matches_golden_bytes() {
        let cave = build_pazaak_alternate_cave(VA_CAVE_PAZAAK_ALTERNATE);
        let expected_prefix: Vec<u8> = [
            0x8B, 0x86, 0xDC, 0x86, 0x00, 0x00, // mov eax, [esi+0x86dc]
            0xF6, 0xC4, 0x01, // test ah, 1
            0xC7, 0x86, 0xD4, 0x86, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov [esi+0x86d4], 0
            0x74, 0x0A, // jz +10
            0xC7, 0x86, 0xD4, 0x86, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, // mov [esi+0x86d4], 5
            0x35, 0x00, 0x01, 0x00, 0x00, // xor eax, 0x100
            0x89, 0x86, 0xDC, 0x86, 0x00, 0x00, // mov [esi+0x86dc], eax
        ]
        .to_vec();
        assert_eq!(&cave[..expected_prefix.len()], expected_prefix.as_slice());
        let jmp_va = VA_CAVE_PAZAAK_ALTERNATE + expected_prefix.len() as u32;
        assert_eq!(&cave[expected_prefix.len()..], &x86::jmp(jmp_va, VA_NEW_SET_RESUME));
    }

    #[test]
    fn pazaak_reseed_helper_and_trampolines_encode_correctly() {
        let helper = build_reseed_helper(VA_CAVE_PAZAAK_RESEED_HELPER);
        assert_eq!(&helper[..5], &[0x51, 0x52, 0x0F, 0x31, 0x50]);
        assert_eq!(&helper[5..10], &x86::call(VA_CAVE_PAZAAK_RESEED_HELPER + 5, VA_SRAND));
        assert_eq!(&helper[10..], &[0x83, 0xC4, 0x04, 0x5A, 0x59, 0xC3]);

        let deck = build_deck_shuffle_cave(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_PAZAAK_RESEED_HELPER);
        assert_eq!(&deck[..5], &x86::call(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_PAZAAK_RESEED_HELPER));
        assert_eq!(&deck[5..11], &[0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00]);
        assert_eq!(&deck[11..], &x86::jmp(VA_CAVE_PAZAAK_DECK_SHUFFLE + 11, VA_DECK_SHUFFLE + 6));

        let hand = build_hand_deal_cave(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_PAZAAK_RESEED_HELPER);
        assert_eq!(&hand[..5], &x86::call(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_PAZAAK_RESEED_HELPER));
        assert_eq!(&hand[5..13], &[0x53, 0x55, 0x56, 0x57, 0x8B, 0x7C, 0x24, 0x14]);
        assert_eq!(&hand[13..], &x86::jmp(VA_CAVE_PAZAAK_HAND_DEAL + 13, VA_HAND_DEAL + 8));
    }

    #[test]
    fn all_patches_coexist_and_round_trip_byte_identically() {
        let dir = std::env::temp_dir().join(format!("kotor-suite-all-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = fake_stock_exe(&dir);
        let original = fs::read(&exe).unwrap();

        assert!(inspect(&exe).unwrap().all_original());
        let applied = apply_patches(&exe, ALL_PATCH_IDS, true).unwrap();
        assert_eq!(applied.len(), ALL_PATCH_IDS.len());
        let rep = inspect(&exe).unwrap();
        assert_eq!(rep.total_applied(), ALL_PATCH_IDS.len());
        assert!(rep.checksum_valid);
        assert!(backup_path(&exe).exists());

        // Idempotent second apply
        assert!(apply_patches(&exe, ALL_PATCH_IDS, true).unwrap().is_empty());

        // Full restore must produce byte-identical original file (including PE checksum)
        let restored = restore_all(&exe).unwrap();
        assert_eq!(restored.len(), ALL_PATCH_IDS.len());
        assert_eq!(fs::read(&exe).unwrap(), original);
        assert!(inspect(&exe).unwrap().all_original());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn legacy_python_reseed_is_detected_upgraded_and_coexists_with_release_keys() {
        let dir = std::env::temp_dir().join(format!("kotor-suite-legacy-pz-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = fake_stock_exe(&dir);
        let original = fs::read(&exe).unwrap();

        // Simulate standalone Python pazaak_patcher.py installing reseed-shuffle at 0x73CF00
        let mut bytes = original.clone();
        let def = definition(PatchId::PazaakReseedShuffle);
        bytes[def.sites[0].file_offset..def.sites[0].file_offset + def.sites[0].patched.len()]
            .copy_from_slice(&def.sites[0].patched);
        bytes[def.sites[1].file_offset..def.sites[1].file_offset + def.sites[1].patched.len()]
            .copy_from_slice(&def.sites[1].patched);
        let old_deck = build_deck_shuffle_cave(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
        let old_hand = build_hand_deal_cave(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
        let old_helper = build_reseed_helper(VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
        bytes[def.sites[2].file_offset..def.sites[2].file_offset + old_deck.len()].copy_from_slice(&old_deck);
        bytes[def.sites[3].file_offset..def.sites[3].file_offset + old_hand.len()].copy_from_slice(&old_hand);
        let old_helper_off = (VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER - IMAGE_BASE) as usize;
        bytes[old_helper_off..old_helper_off + old_helper.len()].copy_from_slice(&old_helper);
        fs::write(&exe, &bytes).unwrap();

        let rep = inspect(&exe).unwrap();
        assert_eq!(rep.state(PatchId::PazaakReseedShuffle), PatchState::Legacy);
        // ReleaseHeldKeys must see 0x73CF00 occupied and refuse to clobber it
        assert_eq!(rep.state(PatchId::ReleaseHeldKeys), PatchState::Unknown);

        // Upgrading PazaakReseedShuffle moves helper to 0x73CFA0 and frees 0x73CF00
        apply_patches(&exe, &[PatchId::PazaakReseedShuffle], true).unwrap();
        let rep = inspect(&exe).unwrap();
        assert_eq!(rep.state(PatchId::PazaakReseedShuffle), PatchState::Patched);
        assert_eq!(rep.state(PatchId::ReleaseHeldKeys), PatchState::Original);

        // Now ReleaseHeldKeys applies cleanly alongside PazaakReseedShuffle
        apply_patches(&exe, &[PatchId::ReleaseHeldKeys], true).unwrap();
        let rep = inspect(&exe).unwrap();
        assert_eq!(rep.state(PatchId::ReleaseHeldKeys), PatchState::Patched);
        assert_eq!(rep.state(PatchId::PazaakReseedShuffle), PatchState::Patched);

        // Restoring both returns exact stock bytes
        restore_all(&exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), original);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_bytes_abort_without_writing() {
        let dir = std::env::temp_dir().join(format!("kotor-suite-unknown-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = fake_stock_exe(&dir);
        let mut b = fs::read(&exe).unwrap();
        let off = definition(PatchId::ResolutionGate).sites[0].file_offset;
        b[off..off + 8].copy_from_slice(&[0x90; 8]);
        fs::write(&exe, &b).unwrap();

        assert!(apply_patches(&exe, WIDESCREEN_PATCH_IDS, true).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b);
        assert!(!backup_path(&exe).exists());
        fs::remove_dir_all(&dir).ok();
    }
}
