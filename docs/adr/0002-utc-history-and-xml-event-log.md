# Record Patch History in UTC and query Event Log crashes as XML

**Patch History** entries are written in canonical UTC (`YYYY-MM-DDTHH:MM:SSZ`), and **Crash Report** queries invoke `wevtutil qe Application` with `/f:xml` filtered to `Provider[@Name='Application Error'] and (EventID=1000)` instead of `/f:text`. On Windows, `wevtutil /f:text` prints **local wall-clock time with a misleading `Z` suffix** and localizes field labels on non-English systems, while the previous unfiltered `EventID=1000` query let non-crash events crowd out the 50-event window; `/f:xml` emits true UTC in `<TimeCreated SystemTime="...Z"/>` with locale-independent `<EventData>` (supporting both Windows 11 named and Windows 10 positional `<Data>` elements).

## Considered Options

- **Keep `wevtutil /f:text` and switch only `history.txt` to UTC**: rejected because `wevtutil /f:text` actually emits local time despite its trailing `Z`, which would introduce a real timezone offset bug on Windows.
- **Keep local wall-clock time in both `history.txt` and `wevtutil /f:text`**: rejected because `/f:text` breaks on non-English Windows locales, omits `Provider[@Name='Application Error']`, and local timestamps are ambiguous across DST transitions and timezone changes.

## Consequences

- Existing untagged legacy `history.txt` timestamps (`YYYY-MM-DD HH:MM:SS`) are interpreted as local time and converted to UTC via `HostEnv` on Windows (and UTC on non-Windows), and legacy `kotor-widescreen/history.txt` is merged chronologically with `kotor-patcher-suite/history.txt` when correlating crashes.
- **Crash Report** timestamps are stored and correlated in UTC, then formatted into local time via `HostEnv` for UI display so they match Windows Event Viewer side-by-side.
- Future maintainers must not simplify crash queries back to `wevtutil /f:text` assuming its trailing `Z` means UTC.
