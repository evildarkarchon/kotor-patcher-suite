# Use a structured, hash-verified `Override/` marker with crash-safe write ordering

`OverrideStore` retains the legacy `Override/kotor-widescreen-files.txt` filename, upgrades its contents to a structured `key=value` format (`version=1`) recording each generated file's SHA-256 hash, and parses legacy prose markers from standalone `kotor-widescreen` and v0.2.0 read-only for seamless upgrades. To prevent partial writes or hard crashes from leaving unmarked `.gui` files that permanently lock out future runs as a foreign mod, every file write uses atomic `.tmp` + `sync_all` + `rename` replacement: fresh installs write the ownership marker *before* placing `.gui` files (rolling back on in-process error), while updates over an existing suite **Override HUD** write a transitional marker accepting both prior and target hashes before swapping `.gui` files and then finalize to the clean marker.

## Considered Options

- **Keep the legacy prose format for bidirectional compatibility with standalone `kotor-widescreen`**: rejected because prose-only markers rely on fragile whitespace token scraping for resolution, cannot carry per-file content hashes to detect post-install third-party mod overwrites, and downgrade to standalone `kotor-widescreen` is unnecessary once upgraded to the suite.
- **Store filenames in a structured marker without SHA-256 hashes**: rejected because if a player installs our **Override HUD** and later drops a third-party HUD mod over `Override/mipc28x6.gui` without removing `kotor-widescreen-files.txt`, subsequent applies or **Full Undo** would silently clobber or delete the player's mod.
- **Write `.gui` files first and update `kotor-widescreen-files.txt` last on all installs**: rejected because a failure or crash between writing `mipc28x6.gui` and writing the marker strands an unmarked `.gui` file on fresh installs (foreign-mod lockout) and leaves a hash mismatch against the old marker during resolution updates.

## Consequences

- Older standalone `kotor-widescreen` binaries cannot parse markers written by this suite, while this suite cleanly upgrades and undoes markers left by standalone `kotor-widescreen` and v0.2.0 (treating hashless legacy entries as suite-owned).
- Any `.gui` file listed in a v1 marker whose on-disk SHA-256 no longer matches is classified as a foreign mod conflict: custom-resolution applies refuse in pre-flight before modifying `swkotor.exe` or `swkotor.ini`, and **Full Undo** / **Built-in HUD** cleanup deletes only verified suite files plus the marker while preserving the foreign file.
- Future maintainers must preserve the marker-first fresh-install order and two-phase transitional marker on hash-verified updates rather than simplifying writes back to `.gui`-then-marker.
