# KotOR Patcher Suite

Desktop and CLI patching suite for *Star Wars: Knights of the Old Republic* (`swkotor.exe` GOG v1.03), coordinating binary executable patches, dynamic HUD layouts, configuration files, and diagnostics.

## Language

**Game Installation**:
A KotOR game directory containing `swkotor.exe`, `swkotor.ini`, the `Override/` directory, and the base resource archives (`chitin.key` and `data/gui.bif`).
_Avoid_: game folder, game root, exe dir, parent

**Patch**:
A verified, reversible binary modification to `swkotor.exe`—grouped under Widescreen, Pazaak, or Stability—that preserves a valid PE checksum and restores byte-identically to stock GOG v1.03.
_Avoid_: fix, tweak, hack

**Override HUD**:
Resolution-fitted GUI files (`mipc28x6.gui` and `tooltip6X4.gui`) generated from a **Game Installation**'s base archives into its `Override/` directory and tracked by a suite marker so foreign mods are never overwritten.
_Avoid_: custom HUD, generated GUI, HUD files

**Patch History**:
The timestamped log of active **Patch**es and **Override HUD** state recorded whenever a **Game Installation** changes, used to correlate Windows crash events with what was active at crash time.
_Avoid_: state log, audit trail, prefs history

**Full Undo**:
Restoring every suite-applied **Patch** back to stock bytes and removing any suite-owned **Override HUD** from a **Game Installation**, while leaving the player's `swkotor.ini` edits intact unless explicitly restored from backup.
_Avoid_: reset, wipe, revert all

**Crash Report**:
A Windows Application Event Log crash for `swkotor.exe` correlated with **Patch History** to identify the faulting module, repeated fault occurrences, and active **Patch**es and **Override HUD** at crash time.
_Avoid_: crash note, crash event, crash log entry

**Interfering Overlay**:
A running overlay, screen-capture, or recording process known to steal focus from full-screen KotOR or intercept DirectInput keys.
_Avoid_: suspect, overlay app, capture hook
