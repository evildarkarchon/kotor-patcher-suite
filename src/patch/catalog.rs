//! Static GOG v1.03 binary **Patch** catalog, x86 code-cave builders, and **Legacy Patch**
//! byte signatures initialized once in a private [`OnceLock`].

use super::x86::{self, Assembler};
use super::{PatchCategory, PatchId, PatchMeta};
use std::sync::OnceLock;

/// SHA-256 of the stock GOG v1.03 `swkotor.exe` (4,042,752 bytes).
pub(super) const KNOWN_ORIGINAL_SHA256: &str =
    "9c10e0450a6eeca417e036e3cde7474fed1f0a92aab018446d156944dea91435";

/// Verified zero-padding region at the end of executable `.text` (`0x401000..0x73D000`).
const CAVE_REGION_START: u32 = 0x0073_C1D0;
const CAVE_REGION_END: u32 = 0x0073_D000;

// --- Pazaak addresses (GOG v1.03, verified via REA/Ghidra) ----------------------------------------

/// CRT `srand(unsigned int)` (`cdecl`, one argument).
const VA_SRAND: u32 = 0x006F_C43A;
/// `CSWGuiPazaakGame` new-set state initialization: `MOV dword ptr [ESI+0x86d4], 0`.
const VA_NEW_SET_STATE: u32 = 0x0067_E783;
const VA_NEW_SET_RESUME: u32 = 0x0067_E78D;
const GUI_STATE_OFFSET: u32 = 0x86D4;
const GUI_FLAGS_OFFSET: u32 = 0x86DC;
const TOGGLE_BIT: u32 = 0x100;
const STATE_PLAYER_TURN: i32 = 0;
const STATE_OPPONENT_TURN: i32 = 5;

/// Main-deck Fisher–Yates shuffle prologue (`SUB ESP, 0x14c`).
const VA_DECK_SHUFFLE: u32 = 0x006E_4730;
const DECK_SHUFFLE_ORIG: [u8; 6] = [0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00];
/// 4-card hand deal prologue (`PUSH EBX; PUSH EBP; PUSH ESI; PUSH EDI; MOV EDI, [ESP+0x14]`).
const VA_HAND_DEAL: u32 = 0x006E_4580;
const HAND_DEAL_ORIG: [u8; 8] = [0x53, 0x55, 0x56, 0x57, 0x8B, 0x7C, 0x24, 0x14];

// --- Non-overlapping code cave addresses ----------------------------------------------------------

const VA_CAVE_RELEASE_HELD_KEYS: u32 = 0x0073_CF00;
const VA_CAVE_PAZAAK_ALTERNATE: u32 = 0x0073_CF20;
const VA_CAVE_PAZAAK_DECK_SHUFFLE: u32 = 0x0073_CF60;
const VA_CAVE_PAZAAK_HAND_DEAL: u32 = 0x0073_CF80;
const VA_CAVE_PAZAAK_RESEED_HELPER: u32 = 0x0073_CFA0;
/// Legacy cave address used by standalone Python `pazaak_patcher.py` for the reseed helper.
const VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER: u32 = 0x0073_CF00;

/// Earlier-suite `release-held-keys` cave at `0x73CF00` (cleared mouse button flag at `0x8338f4`).
const LEGACY_RELEASE_CAVE: &[u8] = &[
    0x83, 0x25, 0xF0, 0x38, 0x83, 0x00, 0x00,
    0x83, 0x25, 0xF4, 0x38, 0x83, 0x00, 0x00,
    0x83, 0x25, 0xF8, 0x38, 0x83, 0x00, 0x00,
    0xE9, 0xF6, 0x60, 0xEA, 0xFF,
];

/// Earlier-suite `movies-keep-screen` site 2 at `0x403EA7`.
const LEGACY_MOVIES_SITE2: &[u8] = &[
    0xEB, 0x1F, 0xF0, 0xD1, 0x78, 0x00, 0x80, 0x02, 0x00, 0x00, 0x75, 0x1E, 0x81, 0x3D, 0xF4, 0xD1,
    0x78, 0x00, 0xE0, 0x01, 0x00, 0x00, 0x75, 0x12, 0x80, 0x3D, 0xF8, 0xD1, 0x78, 0x00, 0x20, 0x75,
    0x09,
];

/// One contiguous byte replacement inside `swkotor.exe` keyed purely by virtual address.
pub(super) struct CatalogSite {
    pub virtual_address: u32,
    pub is_cave: bool,
    pub original: Vec<u8>,
    pub patched: Vec<u8>,
}

/// Static catalog record for one **Patch**: preformatted metadata plus site byte tables.
pub(super) struct CatalogEntry {
    pub meta: PatchMeta,
    pub sites: Vec<CatalogSite>,
}

/// Pre-assembled `(virtual_address, expected_bytes)` spans identifying standalone Python
/// `pazaak_patcher.py`'s legacy `reseed-shuffle` layout (helper placed at `0x73CF00`), plus the
/// legacy cave span to zero on migration or restore.
struct LegacyPythonReseed {
    expected_spans: [(u32, Vec<u8>); 6],
    cave_to_clear: (u32, usize),
}

struct Catalog {
    entries: [CatalogEntry; 8],
    legacy_python_reseed: LegacyPythonReseed,
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();

fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| {
        let entries = [
            build_resolution_gate(),
            build_hud_routing(),
            build_tooltip_routing(),
            build_pazaak_alternate(),
            build_pazaak_reseed(),
            build_large_address_aware(),
            build_release_held_keys(),
            build_movies_keep_screen(),
        ];
        for (idx, entry) in entries.iter().enumerate() {
            assert_eq!(entry.meta.id as usize, idx, "PatchId catalog index mismatch");
        }
        if let Err(err) = validate_entries(&entries) {
            panic!("invalid binary patch catalog: {err}");
        }
        Catalog { entries, legacy_python_reseed: build_legacy_python_reseed() }
    })
}

/// Returns the cached static catalog record for `id`.
pub(super) fn entry(id: PatchId) -> &'static CatalogEntry {
    &catalog().entries[id as usize]
}

/// Checks whether standalone Python `pazaak_patcher.py`'s `reseed-shuffle` layout (helper at
/// `0x73CF00`) matches the bytes supplied by `read_va`.
pub(super) fn matches_legacy_python_reseed<'a>(
    mut read_va: impl FnMut(u32, usize) -> Option<&'a [u8]>,
) -> bool {
    catalog()
        .legacy_python_reseed
        .expected_spans
        .iter()
        .all(|(va, expected)| read_va(*va, expected.len()) == Some(expected.as_slice()))
}

/// Returns `(virtual_address, len)` of any legacy code cave that must be zeroed when migrating
/// or restoring `id` from `PatchState::Legacy`.
pub(super) fn legacy_cave_to_clear(id: PatchId) -> Option<(u32, usize)> {
    match id {
        PatchId::PazaakReseedShuffle => Some(catalog().legacy_python_reseed.cave_to_clear),
        _ => None,
    }
}

/// Checks whether `found` matches an earlier-suite **Legacy Patch** site signature.
pub(super) fn is_legacy_site(id: PatchId, virtual_address: u32, found: &[u8]) -> bool {
    match (id, virtual_address) {
        (PatchId::ReleaseHeldKeys, VA_CAVE_RELEASE_HELD_KEYS) => found == LEGACY_RELEASE_CAVE,
        (PatchId::MoviesKeepScreen, 0x0040_3EA7) => found == LEGACY_MOVIES_SITE2,
        _ => false,
    }
}

/// Verifies every patch's sites and caves fit within the padding region and never overlap.
#[cfg(test)]
pub(super) fn validate_layout() -> Result<(), String> {
    validate_entries(&catalog().entries)
}

fn validate_entries(entries: &[CatalogEntry]) -> Result<(), String> {
    let mut spans: Vec<(u32, u32, &'static str)> = Vec::new();
    for entry in entries {
        for s in &entry.sites {
            if s.original.len() != s.patched.len() {
                return Err(format!("{} site 0x{:x} length mismatch", entry.meta.slug, s.virtual_address));
            }
            let start = s.virtual_address;
            let end = start + s.patched.len() as u32;
            if s.is_cave && (start < CAVE_REGION_START || end > CAVE_REGION_END) {
                return Err(format!(
                    "{} cave 0x{:x}-0x{:x} lies outside padding region 0x{:x}-0x{:x}",
                    entry.meta.slug, start, end, CAVE_REGION_START, CAVE_REGION_END
                ));
            }
            spans.push((start, end, entry.meta.slug));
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

// --- Cave builders (x86) --------------------------------------------------------------------------

/// Builds the shared `srand(rdtsc_low32)` subroutine preserving `ECX` (`this`) and `EDX`.
fn build_reseed_helper(base_va: u32) -> Vec<u8> {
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
fn build_pazaak_alternate_cave(base_va: u32) -> Vec<u8> {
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
fn build_deck_shuffle_cave(base_va: u32, helper_va: u32) -> Vec<u8> {
    let mut a = Assembler::new(base_va);
    a.call(helper_va);
    a.raw(&[0x81, 0xEC, 0x4C, 0x01, 0x00, 0x00]); // sub esp, 0x14c
    a.jmp(VA_DECK_SHUFFLE + 6);
    a.finish()
}

/// Builds the `reseed-shuffle` hand-deal trampoline calling `helper_va`.
fn build_hand_deal_cave(base_va: u32, helper_va: u32) -> Vec<u8> {
    let mut a = Assembler::new(base_va);
    a.call(helper_va);
    a.raw(&[0x53, 0x55, 0x56, 0x57]); // push ebx; push ebp; push esi; push edi
    a.raw(&[0x8B, 0x7C, 0x24, 0x14]); // mov edi, [esp + 0x14]
    a.jmp(VA_HAND_DEAL + 8);
    a.finish()
}

fn site(va: u32, is_cave: bool, original: &[u8], patched: &[u8]) -> CatalogSite {
    CatalogSite {
        virtual_address: va,
        is_cave,
        original: original.to_vec(),
        patched: patched.to_vec(),
    }
}

fn format_addrs(sites: &[CatalogSite], filter: impl Fn(&CatalogSite) -> bool) -> Option<&'static str> {
    let parts: Vec<String> = sites
        .iter()
        .filter(|s| filter(s))
        .map(|s| format!("0x{:x}", s.virtual_address))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(Box::leak(parts.join(", ").into_boxed_str()))
    }
}

#[allow(clippy::too_many_arguments)]
fn make_entry(
    id: PatchId,
    slug: &'static str,
    name: &'static str,
    short_name: &'static str,
    category: PatchCategory,
    experimental: bool,
    explanation: &'static str,
    sites: Vec<CatalogSite>,
) -> CatalogEntry {
    let addresses = format_addrs(&sites, |_| true).unwrap_or("");
    let hook_label = if sites.iter().filter(|s| !s.is_cave).count() == 1 {
        "hook: "
    } else {
        "hooks: "
    };
    let hook_addresses = format_addrs(&sites, |s| !s.is_cave).unwrap_or("");
    let cave_addresses = format_addrs(&sites, |s| s.is_cave);
    CatalogEntry {
        meta: PatchMeta {
            id,
            slug,
            name,
            short_name,
            category,
            experimental,
            explanation,
            addresses,
            hook_label,
            hook_addresses,
            cave_addresses,
        },
        sites,
    }
}

fn build_resolution_gate() -> CatalogEntry {
    make_entry(
        PatchId::ResolutionGate,
        "resolution-gate",
        "Allow every screen size",
        "Resolution gate",
        PatchCategory::Widescreen,
        false,
        "Bypasses the 5-resolution whitelist in sub_5f0c60 so both swkotor.ini and the in-game Options menu accept every 32-bit mode your monitor reports.",
        vec![site(
            0x005F_0C60,
            false,
            &[0x8B, 0x44, 0x24, 0x04, 0x3D, 0x20, 0x03, 0x00],
            &[0xB8, 0x01, 0x00, 0x00, 0x00, 0xC2, 0x08, 0x00],
        )],
    )
}

fn build_hud_routing() -> CatalogEntry {
    make_entry(
        PatchId::HudRouting,
        "hud-routing",
        "Use made-to-fit HUD for non-standard sizes",
        "HUD routing",
        PatchCategory::Widescreen,
        false,
        "Rewrites the width-only HUD chooser in sub_68c100 to match width and height together. Built-in sizes keep native layouts; all other sizes load the generated Override HUD.",
        vec![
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
    )
}

fn build_tooltip_routing() -> CatalogEntry {
    make_entry(
        PatchId::TooltipRouting,
        "tooltip-routing",
        "Load tooltips at 1280-wide sizes",
        "1280px tooltips",
        PatchCategory::Widescreen,
        false,
        "Fixes sub_6277c0 skipping tooltip panel loading at 1280x720 and 1280x800 by routing them to the generated full-screen tooltip panel.",
        vec![site(0x0062_785F, false, &[0x75, 0x59], &[0x75, 0x3F])],
    )
}

fn build_pazaak_alternate() -> CatalogEntry {
    let orig = [0xC7, 0x86, 0xD4, 0x86, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    let hook = x86::detour_site(VA_NEW_SET_STATE, VA_CAVE_PAZAAK_ALTERNATE, orig.len());
    let cave = build_pazaak_alternate_cave(VA_CAVE_PAZAAK_ALTERNATE);
    let zeros = vec![0u8; cave.len()];
    make_entry(
        PatchId::PazaakAlternateFirstTurn,
        "alternate-first-turn",
        "Alternate who opens each Pazaak set",
        "Alternate first turn",
        PatchCategory::Pazaak,
        false,
        "In stock KotOR you open every Pazaak set, handing the AI a permanent second-mover advantage. This alternates who opens each set (you open set 1, opponent opens set 2, including after ties).",
        vec![
            site(VA_NEW_SET_STATE, false, &orig, &hook),
            site(VA_CAVE_PAZAAK_ALTERNATE, true, &zeros, &cave),
        ],
    )
}

fn build_pazaak_reseed() -> CatalogEntry {
    let deck_hook = x86::detour_site(VA_DECK_SHUFFLE, VA_CAVE_PAZAAK_DECK_SHUFFLE, DECK_SHUFFLE_ORIG.len());
    let deck_cave = build_deck_shuffle_cave(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_PAZAAK_RESEED_HELPER);

    let hand_hook = x86::detour_site(VA_HAND_DEAL, VA_CAVE_PAZAAK_HAND_DEAL, HAND_DEAL_ORIG.len());
    let hand_cave = build_hand_deal_cave(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_PAZAAK_RESEED_HELPER);

    let helper = build_reseed_helper(VA_CAVE_PAZAAK_RESEED_HELPER);
    make_entry(
        PatchId::PazaakReseedShuffle,
        "reseed-shuffle",
        "Reseed RNG before Pazaak shuffles and deals",
        "Reseed deck & hand",
        PatchCategory::Pazaak,
        false,
        "Reseeds CRT rand() from the CPU timestamp counter (RDTSC) immediately before each 40-card main deck shuffle and 4-card side-hand deal, isolating Pazaak from the shared grass-renderer RNG.",
        vec![
            site(VA_DECK_SHUFFLE, false, &DECK_SHUFFLE_ORIG, &deck_hook),
            site(VA_HAND_DEAL, false, &HAND_DEAL_ORIG, &hand_hook),
            site(VA_CAVE_PAZAAK_DECK_SHUFFLE, true, &vec![0u8; deck_cave.len()], &deck_cave),
            site(VA_CAVE_PAZAAK_HAND_DEAL, true, &vec![0u8; hand_cave.len()], &hand_cave),
            site(VA_CAVE_PAZAAK_RESEED_HELPER, true, &vec![0u8; helper.len()], &helper),
        ],
    )
}

fn build_legacy_python_reseed() -> LegacyPythonReseed {
    let deck_hook = x86::detour_site(VA_DECK_SHUFFLE, VA_CAVE_PAZAAK_DECK_SHUFFLE, DECK_SHUFFLE_ORIG.len());
    let hand_hook = x86::detour_site(VA_HAND_DEAL, VA_CAVE_PAZAAK_HAND_DEAL, HAND_DEAL_ORIG.len());
    let deck_cave = build_deck_shuffle_cave(VA_CAVE_PAZAAK_DECK_SHUFFLE, VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
    let hand_cave = build_hand_deal_cave(VA_CAVE_PAZAAK_HAND_DEAL, VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
    let helper = build_reseed_helper(VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER);
    let helper_len = helper.len();
    LegacyPythonReseed {
        expected_spans: [
            (VA_DECK_SHUFFLE, deck_hook),
            (VA_HAND_DEAL, hand_hook),
            (VA_CAVE_PAZAAK_DECK_SHUFFLE, deck_cave),
            (VA_CAVE_PAZAAK_HAND_DEAL, hand_cave),
            (VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER, helper),
            (VA_CAVE_PAZAAK_RESEED_HELPER, vec![0u8; helper_len]),
        ],
        cave_to_clear: (VA_CAVE_LEGACY_PAZAAK_RESEED_HELPER, helper_len),
    }
}

fn build_large_address_aware() -> CatalogEntry {
    make_entry(
        PatchId::LargeAddressAware,
        "large-address-aware",
        "Allow up to 4 GB of memory (Large Address Aware)",
        "4 GB memory (LAA)",
        PatchCategory::Stability,
        false,
        "Sets IMAGE_FILE_LARGE_ADDRESS_AWARE (0x0020) in the PE header so 64-bit Windows gives KotOR 4 GB instead of 2 GB, reducing out-of-memory crashes at high resolutions and during screenshots.",
        vec![site(0x0040_0926, false, &[0x0F, 0x01], &[0x2F, 0x01])],
    )
}

fn build_release_held_keys() -> CatalogEntry {
    make_entry(
        PatchId::ReleaseHeldKeys,
        "release-held-keys",
        "Release held Ctrl/Shift keys on focus return",
        "Release held keys",
        PatchCategory::Stability,
        true,
        "Clears stuck Ctrl (mouse-look, 0x8338F0) and Shift (0x8338F8) hold flags whenever the game regains input focus after window rebuilds or Alt-Tab. Mouse buttons are left untouched.",
        vec![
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
    )
}

fn build_movies_keep_screen() -> CatalogEntry {
    make_entry(
        PatchId::MoviesKeepScreen,
        "movies-keep-screen",
        "Keep screen size for movies, cutscenes & area loads",
        "Keep size for movies",
        PatchCategory::Stability,
        true,
        "Skips redundant 640x480 resolution switches and OpenGL context rebuilds before/after movies, cutscenes, and area loads while keeping the initial startup switch. Helps prevent NVIDIA driver crashes.",
        vec![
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
    )
}
