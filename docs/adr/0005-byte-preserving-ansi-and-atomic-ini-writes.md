# Edit `swkotor.ini` as raw ANSI-safe byte lines with fail-closed pre-flight and atomic writes

`GameIni` reads and edits `swkotor.ini` at the raw byte-line level rather than as a UTF-8 `String`, preserving untouched Windows-1252 lines byte-identically while stripping any leading UTF-8 BOM (`0xEF 0xBB 0xBF`) on both read and write, preserving CRLF vs. LF endings on existing files, and defaulting newly created (`NotFound`) files to CRLF. Inspection distinguishes `ErrorKind::NotFound` (treated as stock defaults) from real I/O errors (surfaced non-fatally so `swkotor.exe` and **Override HUD** inspection keep working while Diagnostics and CLI warn explicitly), whereas mutations plan in memory during `GameInstall::apply`'s zero-write pre-flight phase, fail closed on any non-`NotFound` read error, skip disk writes and **Stock Backup** creation on byte-identical no-ops, and persist both `swkotor.ini.suite-backup` and `swkotor.ini` via `.tmp` + `sync_all` + `rename`.

## Considered Options

- **Keep `fs::read_to_string(ini).unwrap_or_default()` and `fs::write` (previous behavior)**: rejected because any non-UTF-8 byte or transient read/lock error silently treats `swkotor.ini` as empty and overwrites unrelated player sections (`[Sound Options]`, `[Keymapping]`, `[Gameplay Options]`), while non-atomic writes risk truncating the file on crash.
- **Read and edit `swkotor.ini` as strict UTF-8 and fail closed on invalid UTF-8**: rejected because KotOR is a 2003 Windows-1252/ANSI game whose real player `swkotor.ini` files can contain non-UTF-8 bytes in localized paths, device names, or comments; since every section, key, and value this suite edits is 7-bit ASCII, raw byte-line editing preserves those untouched lines without locking players out.
- **Preserve a leading UTF-8 BOM when rewriting `swkotor.ini`**: rejected because KotOR's Win32 ANSI INI parser (`GetPrivateProfileStringA`) treats `\xEF\xBB\xBF[Section]` as a mismatched section header and silently ignores the first section.
- **Write `swkotor.ini` during commit without pre-flight planning**: rejected because a read failure on `swkotor.ini` would abort after `swkotor.exe` and `Override/` had already been modified.

## Consequences

- Every `swkotor.ini` section name, key name, default keymapping scancode, and **Stock Backup** filename stays private inside `src/ini.rs`; `DiagnosticsSnapshot::capture` consumes an in-memory `IniSnapshot` rather than reading `swkotor.ini` from disk.
- Untouched lines containing non-UTF-8 bytes survive edits byte-identically, a leading UTF-8 BOM is removed on the first write (after backing up the original bytes once), and byte-identical edits perform zero disk writes and create no unnecessary **Stock Backup**.
- Future maintainers must preserve raw `&[u8]` line editing, BOM stripping on write, fail-closed `plan()` pre-flight, no-op skipping, and atomic backup-before-replace ordering rather than simplifying back to `fs::read_to_string` or `fs::write`.
