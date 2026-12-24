# KotOR Patcher Suite

Desktop and CLI patching suite for *Star Wars: Knights of the Old Republic* (`swkotor.exe` GOG v1.03), coordinating binary executable patches, dynamic HUD layouts, configuration files, and diagnostics.

## Language

**Game Installation**:
A KotOR game directory containing `swkotor.exe`, `swkotor.ini`, the `Override/` directory, and the base resource archives (`chitin.key` and `data/gui.bif`).
_Avoid_: game folder, game root, exe dir, parent

**Patch**:
A verified, reversible binary modification to `swkotor.exe`—grouped under Widescreen, Pazaak, or Stability—that preserves a valid PE checksum and restores byte-identically to stock GOG v1.03.
_Avoid_: fix, tweak, hack

**Legacy Patch**:
A **Patch** installed in `swkotor.exe` by an earlier revision of this suite or by standalone `kotor-widescreen` or `pazaak_patcher.py`, recognized so it can be cleanly upgraded or reverted.
_Avoid_: legacy layout, legacy script, old patch

**Stock Backup**:
The one-time untouched copy of `swkotor.exe` or `swkotor.ini` saved in a **Game Installation** before the suite's first edit, including compatible backups left by standalone `kotor-widescreen` or `pazaak_patcher.py`.
_Avoid_: exe backup, INI backup, safety copy

**Built-in HUD**:
One of KotOR's five stock archive HUD layouts (`800×600`, `1024×768`, `1280×960`, `1280×1024`, and `1600×1200`), used natively by the game without an **Override HUD**.
_Avoid_: native HUD, original HUD, default HUD

**HUD Template**:
The edge-anchoring layout model extracted from a **Game Installation**'s base archive GUI files (`mipc28x6.gui`, `mipc216x12.gui`, `tooltip6X4.gui`, and optional **Built-in HUD** layouts) to preview layouts and generate an **Override HUD** for any resolution.
_Avoid_: base rects, HUD cache, layout extractor

**Override HUD**:
Resolution-fitted GUI files (`mipc28x6.gui` and `tooltip6X4.gui`) generated from a **Game Installation**'s base archives into its `Override/` directory and tracked by a suite marker so foreign mods are never overwritten.
_Avoid_: custom HUD, generated GUI, HUD files

**Patch History**:
The timestamped log of active **Patch**es and **Override HUD** state recorded whenever a **Game Installation** changes, used to correlate Windows crash events with what was active at crash time.
_Avoid_: state log, audit trail, prefs history

**Apply Suite**:
The combined desktop workflow that applies all Widescreen **Patch**es, updates the **Override HUD** (or removes it for a **Built-in HUD** size) and `swkotor.ini` display settings, and optionally includes Pazaak **Patch**es and user-opted-in Stability **Patch**es in a single **Game Installation** update.
_Avoid_: play with, suite extras, suite batch

**Full Undo**:
Restoring every suite-applied **Patch** back to stock bytes and removing any suite-owned **Override HUD** from a **Game Installation**, while leaving the player's `swkotor.ini` edits intact unless explicitly restored from its **Stock Backup**.
_Avoid_: reset, wipe, revert all

**Crash Report**:
A Windows Application Event Log crash for `swkotor.exe` correlated with **Patch History** to identify the faulting module, repeated fault occurrences, and active **Patch**es and **Override HUD** at crash time.
_Avoid_: crash note, crash event, crash log entry

**Interfering Overlay**:
A running overlay, screen-capture, or recording process known to steal focus from full-screen KotOR or intercept DirectInput keys.
_Avoid_: suspect, overlay app, capture hook

**NVIDIA Driver Profile**:
The machine-wide NVAPI per-application profile for `swkotor.exe` that controls KotOR's OpenGL driver settings (`Threaded optimization` and `Vulkan/OpenGL present method`), independent of any single **Game Installation**.
_Avoid_: driver profile, GPU profile, NVAPI profile

**Driver Undo Snapshot**:
The one-time record of a user's pre-change **NVIDIA Driver Profile** settings saved before applying safe values, used to restore prior settings and cleared once restored (distinct from a **Stock Backup**, since prior values may already be customized).
_Avoid_: nvidia undo, undo file, previous settings
