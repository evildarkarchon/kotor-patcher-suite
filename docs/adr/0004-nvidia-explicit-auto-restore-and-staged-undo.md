# Restore NVIDIA Driver Profile via explicit Auto values and stage Driver Undo Snapshots before driver writes

Restoring `"default"` entries from a **Driver Undo Snapshot** writes explicit Auto values (`Threaded optimization = 0`, `Vulkan/OpenGL present method = 2`) into the `swkotor.exe` **NVIDIA Driver Profile** via `NvAPI_DRS_SetSetting` and leaves the profile in place rather than deleting settings or profiles, while applying safe values stages a sibling `.tmp` snapshot (`sync_all`) *before* calling NVAPI and atomically promotes it to `nvidia-undo.txt` only after post-save readback verification succeeds. Explicit Auto writes reuse the proven, readback-verifiable NVAPI path and guarantee that restoring never wipes unrelated settings a player later added in NVIDIA Control Panel; pre-staging `.tmp` catches unwritable config storage before mutating the GPU driver without ever exposing a bogus snapshot if the driver write or readback fails.

## Considered Options

- **Call `NvAPI_DRS_RestoreProfileDefaultSetting` / `NvAPI_DRS_DeleteProfile` on restore**: rejected because it introduces untested NVAPI deletion semantics, cannot be uniformly readback-verified the same way, and deleting a suite-created profile risks wiping unrelated per-application settings the user later customized in NVIDIA Control Panel.
- **Write `nvidia-undo.txt` directly before calling NVAPI (previous behavior)**: rejected because any NVAPI error or readback mismatch leaves a bogus **Driver Undo Snapshot** on disk for a driver change that never happened.
- **Write `nvidia-undo.txt` only after calling NVAPI without pre-staging**: rejected because an unwritable `%APPDATA%` folder (e.g., Controlled Folder Access or unset config env vars) is discovered only after the GPU driver has already been mutated, leaving the player with no undo snapshot.
- **Auto-delete or overwrite corrupt `nvidia-undo.txt` files**: rejected because silently discarding an unparseable snapshot can destroy user data; strict parsing instead fails closed and surfaces the corrupt file path until the user inspects or removes it.

## Consequences

- `nvidia-undo.txt` retains the `HEX_ID=default|<u32>` format for seamless read and cleanup compatibility with legacy `%APPDATA%\kotor-widescreen\nvidia-undo.txt` and v0.2.0 snapshots, while rejecting malformed lines, unknown or duplicate IDs, and incomplete files.
- If the rare post-driver-write atomic rename (on Apply) or file deletion (on Restore) fails after NVAPI has already verified the change, the operation returns `Ok` with a non-fatal warning—keeping the staged `.tmp` file intact and reporting its path on Apply rename failure so prior settings are never lost.
- Future maintainers must preserve staged `.tmp`-before-write ordering, explicit Auto restores, and fail-closed corrupt-snapshot handling rather than simplifying to write-before, write-after, or **NVIDIA Driver Profile** deletion.
