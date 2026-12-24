# KotOR Patcher Suite

A unified desktop and CLI patcher suite in Rust (`egui` / `eframe`) for **Star Wars: Knights of the Old Republic** (`swkotor.exe` GOG v1.03), combining:

- **Widescreen & Edge-Anchored HUD** (from `kotor-widescreen`)
- **Pazaak Mini-Game Fixes** (from `kotor-pazaak-patcher`)
- **Stability, NVIDIA OpenGL Profile & Diagnostics**

Every binary patch is verified byte-for-byte before writing, written atomically with a recomputed PE optional-header checksum, backed up once before first modification, and 100% reversible back to the exact stock GOG v1.03 executable.

---

## Features

### 1. Widescreen & HUD
- **Resolution Gate (`resolution-gate`, `0x5f0c60`)**: Bypasses the 5-resolution whitelist so both `swkotor.ini` and the in-game Options menu accept every 32-bit mode supported by your monitor.
- **HUD Routing (`hud-routing`, `0x68c4de`, `0x68c529`)**: Rewrites the width-only HUD chooser in `sub_68c100` to match width and height together. Built-in sizes keep native layouts; all other sizes load the generated `Override/` HUD.
- **1280-Wide Tooltips (`tooltip-routing`, `0x62785f`)**: Routes `1280×720` and `1280×800` to the generated full-screen tooltip panel instead of skipping tooltips.
- **Dynamic Edge-Anchored HUD Generator**: Reads `mipc28x6.gui` (`800×600`) and `mipc216x12.gui` (`1600×1200`) directly from `chitin.key` / `data/gui.bif`, measures each control's anchor fraction (`0`, `½`, `1`), and writes resolution-fitted `mipc28x6.gui` and `tooltip6X4.gui` into `Override/`.
- **Interactive HUD Preview**: Toggle between **Original Game** and **With Suite HUD**, and hover any HUD control to inspect its tag and generated pixel rectangle.
- **Careful `swkotor.ini` Editing**: Preserves formatting, comments, ordering, and line endings; defaults to `60 Hz` with `V-Sync=1`, sets `AllowHighMonitorFrequency=1` above `85 Hz`, and enables windowed mode only when the desktop is strictly larger in both dimensions.

### 2. Pazaak Mini-Game Fixes
- **Alternate First Turn (`alternate-first-turn`, `0x67e783` → cave `0x73cf20`)**: Stock KotOR makes you open every set, giving the AI a permanent second-mover information advantage. This patch alternates who opens each set (you open Set 1, opponent opens Set 2, including after ties) using unused bit `0x100` in `CSWGuiPazaakGame` flags (`+0x86dc`).
- **Reseed Deck & Hand Shuffle (`reseed-shuffle`, `0x6e4730` → `0x73cf60`, `0x6e4580` → `0x73cf80`, helper `0x73cfa0`)**: Reseeds CRT `rand()` via CPU `RDTSC` immediately before each 40-card main deck shuffle and 4-card side-hand deal so card order no longer depends on the grass renderer's shared RNG state.
- **Legacy Migration**: Automatically detects executables previously patched with standalone Python `pazaak_patcher.py` (whose helper occupied `0x73cf00`) and cleanly upgrades or restores them without colliding with stability caves.

### 3. Stability, Driver & Diagnostics
- **NVIDIA OpenGL Driver Profile (NVAPI DRS)**: Inspects and sets per-program `swkotor.exe` OpenGL settings (`Threaded optimization = Off`, `Vulkan/OpenGL present method = Prefer native`) with saved undo state.
- **Large Address Aware (`large-address-aware`, `0x400926`)**: Sets `IMAGE_FILE_LARGE_ADDRESS_AWARE` (`0x0020`) so 64-bit Windows grants KotOR 4 GB instead of 2 GB.
- **Release Held Keys on Focus Return (`release-held-keys`, `0x5e3ca7` → cave `0x73cf00`)**: Experimental fix clearing stuck Ctrl (mouse-look) and Shift flags after window rebuilds or Alt-Tab.
- **Keep Screen Size for Movies & Area Loads (`movies-keep-screen`, `0x403d87`, `0x403ea7`)**: Experimental fix skipping redundant `640×480` mode switches and OpenGL context rebuilds during movies, cutscenes, and area loads.
- **Diagnostics**: Unified 8-patch inspector, keyboard/mouse-look check, Windows Snipping Tool & overlay detection, `GUIsInScreenShot=1`, folder write-permission probe, and Windows Event Log crash correlation.

---

## Unified `.text` Code Cave Allocation

Both original standalone tools previously placed a code cave at `0x73cf00`. In this suite every cave lives in a dedicated, 16-byte-aligned, non-overlapping slot inside the verified zero-padding tail of `.text` (`0x73c1d0..0x73d000`):

| Virtual Address Range | Size | Patch |
|---|---|---|
| `0x73cf00..0x73cf1a` | 26 B | `release-held-keys` |
| `0x73cf20..0x73cf4f` | 47 B | `alternate-first-turn` |
| `0x73cf60..0x73cf70` | 16 B | `reseed-shuffle` (deck shuffle trampoline) |
| `0x73cf80..0x73cf92` | 18 B | `reseed-shuffle` (hand deal trampoline) |
| `0x73cfa0..0x73cfb0` | 16 B | `reseed-shuffle` (shared `srand(rdtsc)` helper) |

---

## Building & Running

Requires **Rust 1.85+** (Edition 2024) on Windows (primary target).

```powershell
# Launch desktop UI
cargo run --release

# Build standalone binary (target\release\kotor-patcher-suite.exe)
cargo build --release
```

### CLI Usage

```powershell
# Inspect executable status and all 8 patches
kotor-patcher-suite status --exe "E:\Games\KotOR REA"

# Apply specific groups or individual patches
kotor-patcher-suite apply --exe "E:\Games\KotOR REA" --only pazaak
kotor-patcher-suite apply --exe "E:\Games\KotOR REA" --only widescreen --size 2560x1440 --refresh 60
kotor-patcher-suite apply --exe "E:\Games\KotOR REA" --only widescreen,pazaak --size 1920x1080 --windowed
kotor-patcher-suite apply --exe "E:\Games\KotOR REA" --only alternate-first-turn,large-address-aware

# Restore selected patches or run Full Undo (leaves swkotor.ini edits intact)
kotor-patcher-suite restore --exe "E:\Games\KotOR REA" --only widescreen
kotor-patcher-suite restore --exe "E:\Games\KotOR REA"

# Launch GUI pre-pointed at a specific game folder and tab
kotor-patcher-suite --game "E:\Games\KotOR REA" --tab pazaak
```

---

## Testing

```powershell
# Run all unit tests
cargo test

# Include read-only real-game HUD generation test
$env:KOTOR_DIR = "E:\Games\KotOR REA"
cargo test

# Include full end-to-end patch/HUD/INI/undo test on a throwaway scratch copy
$env:KOTOR_SCRATCH = "C:\path\to\throwaway-kotor-copy"
cargo test
```
