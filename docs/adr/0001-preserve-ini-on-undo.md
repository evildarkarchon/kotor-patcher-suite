# Preserve `swkotor.ini` during Full Undo and patch restores

`ini` creates `swkotor.ini.suite-backup` before modifying `swkotor.ini`, but **Full Undo** and partial patch restores intentionally leave `swkotor.ini` untouched. KotOR writes ongoing player changes (audio levels, keybindings, gameplay toggles) into `swkotor.ini` during play, so overwriting it automatically on Undo would wipe hours of unrelated user settings; instead, `GameInstall::inspect` surfaces the backup path so restoring `swkotor.ini.suite-backup` remains an explicit user choice.

## Considered Options

- **Restore `swkotor.ini.suite-backup` automatically on Full Undo**: rejected because it silently destroys non-graphics player settings edited after patching.
- **Reset only `[Graphics Options]` keys on restore**: rejected because reverting display keys unexpectedly while toggling or testing patches surprises users who want to keep their chosen resolution or windowed settings.

## Consequences

- `swkotor.ini.suite-backup` stays on disk as a preserved safety net and is reported in installation status rather than overwritten or auto-restored.
- Future architecture reviews should treat the absence of automatic INI restoration during Undo as deliberate, not a missing cleanup step.
