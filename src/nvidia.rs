//! Machine-wide `swkotor.exe` **NVIDIA Driver Profile** and **Driver Undo Snapshot**
//! lifecycle via NVAPI DRS (`nvapi64.dll` / `nvapi.dll`).

use crate::atomic_fs::StagedFile;
use crate::prefs::{DriverUndoPaths, UserPrefs};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const THREADED_OPTIMIZATION: u32 = 0x20C1_221E;
const PRESENT_METHOD: u32 = 0x20D6_90F8;

struct ManagedSetting {
    id: u32,
    hex_id: &'static str,
    label: &'static str,
    safe_value: u32,
    default_auto: u32,
}

const MANAGED_SETTINGS: [ManagedSetting; 2] = [
    ManagedSetting {
        id: THREADED_OPTIMIZATION,
        hex_id: "0x20C1221E",
        label: "Threaded optimization",
        safe_value: 2,
        default_auto: 0,
    },
    ManagedSetting {
        id: PRESENT_METHOD,
        hex_id: "0x20D690F8",
        label: "Vulkan/OpenGL present method",
        safe_value: 0,
        default_auto: 2,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SavedValue {
    Default,
    Explicit(u32),
}

enum SnapshotState {
    Absent,
    Valid {
        path: PathBuf,
        entries: BTreeMap<u32, SavedValue>,
    },
    Corrupt {
        path: PathBuf,
        reason: String,
    },
}

/// Raw per-application settings read from the `swkotor.exe` **NVIDIA Driver Profile** via NVAPI DRS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawProfile {
    pub has_profile: bool,
    pub settings: BTreeMap<u32, u32>,
}

impl RawProfile {
    /// Returns the raw NVAPI integer value for `setting_id`, if present on an existing profile.
    pub fn setting(&self, setting_id: u32) -> Option<u32> {
        self.has_profile
            .then(|| self.settings.get(&setting_id).copied())
            .flatten()
    }
}

/// Minimal boundary over NVAPI DRS for inspecting and updating the `swkotor.exe`
/// **NVIDIA Driver Profile**.
pub trait DrsBackend {
    /// Reads the current `swkotor.exe` **NVIDIA Driver Profile** state.
    fn read_profile(&self) -> Result<RawProfile, String>;

    /// Writes `(setting_id, value)` pairs into the `swkotor.exe` **NVIDIA Driver Profile**
    /// (creating the profile if absent), saves the session, and returns the post-save
    /// [`RawProfile`] read back within the same NVAPI session.
    fn write_settings(&self, values: &[(u32, u32)]) -> Result<RawProfile, String>;
}

impl<B: DrsBackend + ?Sized> DrsBackend for &B {
    fn read_profile(&self) -> Result<RawProfile, String> {
        (**self).read_profile()
    }

    fn write_settings(&self, values: &[(u32, u32)]) -> Result<RawProfile, String> {
        (**self).write_settings(values)
    }
}

/// Production [`DrsBackend`] adapter backed by `nvapi64.dll` / `nvapi.dll` on Windows and a
/// deterministic platform error elsewhere.
#[derive(Clone, Copy, Debug, Default)]
pub struct NvapiAdapter;

impl DrsBackend for NvapiAdapter {
    fn read_profile(&self) -> Result<RawProfile, String> {
        imp::read_profile()
    }

    fn write_settings(&self, values: &[(u32, u32)]) -> Result<RawProfile, String> {
        imp::write_settings(values)
    }
}

/// Status of a single managed OpenGL setting in the `swkotor.exe` **NVIDIA Driver Profile**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingStatus {
    pub label: &'static str,
    pub hex_id: &'static str,
    pub value_description: String,
    pub is_safe: bool,
}

/// On-disk state of the **Driver Undo Snapshot** (`nvidia-undo.txt`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoState {
    /// No **Driver Undo Snapshot** file exists on disk (primary or legacy).
    None,
    /// A valid **Driver Undo Snapshot** exists on disk (primary or legacy).
    Available,
    /// An existing **Driver Undo Snapshot** file failed strict parsing or could not be read.
    Corrupt { path: PathBuf, reason: String },
}

/// Structured status of the machine-wide `swkotor.exe` **NVIDIA Driver Profile** and its
/// **Driver Undo Snapshot**.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NvidiaStatus {
    pub has_profile: bool,
    pub settings: Vec<SettingStatus>,
    pub undo: UndoState,
}

impl NvidiaStatus {
    /// Returns `true` when every managed setting is currently set to its old-game-safe value.
    pub fn is_safe(&self) -> bool {
        !self.settings.is_empty() && self.settings.iter().all(|s| s.is_safe)
    }
}

/// Structured outcome returned by [`NvidiaProfile::apply_safe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOutcome {
    /// `true` when safe settings were written to NVAPI; `false` when already safe.
    pub changed: bool,
    /// Non-fatal warning when finalizing the staged **Driver Undo Snapshot** failed after
    /// verified driver persistence.
    pub undo_warning: Option<String>,
}

/// Structured outcome returned by [`NvidiaProfile::restore`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Non-fatal warning when removing **Driver Undo Snapshot** file(s) failed after
    /// verified driver restore.
    pub undo_warning: Option<String>,
}

/// Deep module owning the machine-wide `swkotor.exe` **NVIDIA Driver Profile** and
/// **Driver Undo Snapshot** lifecycle over a [`DrsBackend`] seam.
#[derive(Clone, Debug)]
pub struct NvidiaProfile<B = NvapiAdapter> {
    backend: B,
    undo_paths: Option<DriverUndoPaths>,
}

impl<B: DrsBackend> NvidiaProfile<B> {
    /// Constructs an [`NvidiaProfile`] over `backend` using the primary and optional legacy
    /// **Driver Undo Snapshot** paths exposed by [`UserPrefs::driver_undo_paths`].
    pub fn with_prefs(backend: B, prefs: &UserPrefs) -> Self {
        Self { backend, undo_paths: prefs.driver_undo_paths() }
    }

    /// Creates an [`NvidiaProfile`] over an explicit [`DrsBackend`] and optional primary
    /// **Driver Undo Snapshot** path (pass `None` to simulate missing config directories).
    #[cfg(test)]
    pub(crate) fn new(backend: B, primary_undo: Option<PathBuf>) -> Self {
        let undo_paths = primary_undo.map(|primary| DriverUndoPaths { primary, legacy: None });
        Self { backend, undo_paths }
    }

    /// Attaches a legacy **Driver Undo Snapshot** path consulted only when primary is absent
    /// and cleaned up alongside primary after a verified restore. No-op when no primary undo path
    /// is configured.
    #[cfg(test)]
    pub(crate) fn with_legacy_undo(mut self, legacy_undo: impl Into<PathBuf>) -> Self {
        if let Some(paths) = &mut self.undo_paths {
            paths.legacy = Some(legacy_undo.into());
        }
        self
    }

    /// Queries the current **NVIDIA Driver Profile** settings and **Driver Undo Snapshot** state.
    pub fn status(&self) -> Result<NvidiaStatus, String> {
        let raw = self.backend.read_profile()?;
        let settings = MANAGED_SETTINGS
            .iter()
            .map(|spec| {
                let value = raw.setting(spec.id);
                SettingStatus {
                    label: spec.label,
                    hex_id: spec.hex_id,
                    value_description: describe(spec.id, value),
                    is_safe: value == Some(spec.safe_value),
                }
            })
            .collect();
        let undo = match self.inspect_undo() {
            SnapshotState::Absent => UndoState::None,
            SnapshotState::Valid { .. } => UndoState::Available,
            SnapshotState::Corrupt { path, reason } => UndoState::Corrupt { path, reason },
        };
        Ok(NvidiaStatus { has_profile: raw.has_profile, settings, undo })
    }

    /// Applies old-game-safe OpenGL settings to the `swkotor.exe` **NVIDIA Driver Profile**
    /// with crash-safe staged **Driver Undo Snapshot** persistence (ADR-0004).
    pub fn apply_safe(&self) -> Result<ApplyOutcome, String> {
        let before = self.backend.read_profile()?;
        if is_raw_profile_safe(&before) {
            return Ok(ApplyOutcome { changed: false, undo_warning: None });
        }

        let staged: Option<(StagedFile, &Path)> = match self.inspect_undo() {
            SnapshotState::Valid { .. } => None,
            SnapshotState::Absent => {
                let Some(DriverUndoPaths { primary, .. }) = self.undo_paths.as_ref() else {
                    return Err(
                        "No per-user settings folder available to save a Driver Undo Snapshot before changing NVIDIA settings.".into(),
                    );
                };
                let snapshot_text = format_undo_snapshot(&before);
                let staged = stage_undo_snapshot(primary, snapshot_text.as_bytes())?;
                Some((staged, primary.as_path()))
            }
            SnapshotState::Corrupt { path, reason } => {
                return Err(format!(
                    "Driver Undo Snapshot at {} is corrupt ({reason}). Inspect or remove it before applying NVIDIA settings.",
                    path.display()
                ));
            }
        };

        let safe_pairs = MANAGED_SETTINGS.map(|spec| (spec.id, spec.safe_value));
        let readback = self.backend.write_settings(&safe_pairs)?;
        verify_readback(&safe_pairs, &readback)?;

        let undo_warning = match staged {
            Some((staged, primary)) => match staged.commit() {
                Ok(()) => None,
                Err(err) => {
                    let (tmp, e) = err.retain_temp();
                    Some(format!(
                        "Couldn't finalize Driver Undo Snapshot at {} ({e}); your pre-change snapshot is preserved at {}.",
                        primary.display(),
                        tmp.display()
                    ))
                }
            },
            None => None,
        };

        Ok(ApplyOutcome { changed: true, undo_warning })
    }

    /// Restores prior settings from the **Driver Undo Snapshot** by writing explicit Auto
    /// values (`0` / `2`) for `"default"` entries and exact saved numeric values, verifying
    /// readback while leaving the `swkotor.exe` profile intact (ADR-0004).
    pub fn restore(&self) -> Result<RestoreOutcome, String> {
        let (source_path, entries) = match self.inspect_undo() {
            SnapshotState::Valid { path, entries } => (path, entries),
            SnapshotState::Absent => {
                return Err("No saved previous NVIDIA settings to restore.".into());
            }
            SnapshotState::Corrupt { path, reason } => {
                return Err(format!(
                    "Driver Undo Snapshot at {} is corrupt ({reason}). Leaving it untouched; inspect or remove it before retrying.",
                    path.display()
                ));
            }
        };

        let values = MANAGED_SETTINGS.map(|spec| {
            let val = match entries[&spec.id] {
                SavedValue::Default => spec.default_auto,
                SavedValue::Explicit(n) => n,
            };
            (spec.id, val)
        });

        let readback = self.backend.write_settings(&values)?;
        verify_readback(&values, &readback)?;

        let mut delete_errors = Vec::new();
        let mut preserved_corrupt = Vec::new();
        for path in self.distinct_undo_paths() {
            if path != source_path.as_path() {
                match inspect_snapshot_file(path) {
                    SnapshotState::Absent => continue,
                    SnapshotState::Valid { .. } => {}
                    SnapshotState::Corrupt { path: corrupt_path, reason } => {
                        preserved_corrupt.push(format!("{} ({reason})", corrupt_path.display()));
                        continue;
                    }
                }
            }
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
                Err(e) => delete_errors.push(format!("{}: {e}", path.display())),
            }
        }
        let mut warning_parts = Vec::new();
        if !delete_errors.is_empty() {
            warning_parts.push(format!(
                "couldn't remove Driver Undo Snapshot file(s): {}",
                delete_errors.join("; ")
            ));
        }
        if !preserved_corrupt.is_empty() {
            warning_parts.push(format!(
                "left corrupt Driver Undo Snapshot file(s) untouched for manual inspection: {}",
                preserved_corrupt.join("; ")
            ));
        }
        let undo_warning = (!warning_parts.is_empty()).then(|| {
            format!("Restored NVIDIA settings, but {}.", warning_parts.join("; "))
        });

        Ok(RestoreOutcome { undo_warning })
    }

    fn distinct_undo_paths(&self) -> Vec<&Path> {
        let Some(undo) = &self.undo_paths else {
            return Vec::new();
        };
        let mut paths = vec![undo.primary.as_path()];
        if let Some(legacy) = undo.legacy.as_deref()
            && legacy != undo.primary.as_path()
        {
            paths.push(legacy);
        }
        paths
    }

    fn inspect_undo(&self) -> SnapshotState {
        for path in self.distinct_undo_paths() {
            match inspect_snapshot_file(path) {
                SnapshotState::Absent => continue,
                found => return found,
            }
        }
        SnapshotState::Absent
    }
}

fn inspect_snapshot_file(path: &Path) -> SnapshotState {
    match fs::symlink_metadata(path) {
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return SnapshotState::Absent;
        }
        Err(e) => {
            return SnapshotState::Corrupt {
                path: path.to_path_buf(),
                reason: format!("couldn't inspect file: {e}"),
            };
        }
        Ok(meta) if meta.is_dir() => {
            return SnapshotState::Corrupt {
                path: path.to_path_buf(),
                reason: "expected a file, found a directory".into(),
            };
        }
        Ok(_) => {}
    }
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            return SnapshotState::Corrupt {
                path: path.to_path_buf(),
                reason: format!("couldn't read file: {e}"),
            };
        }
    };
    match parse_undo_snapshot(&text) {
        Ok(entries) => SnapshotState::Valid { path: path.to_path_buf(), entries },
        Err(reason) => SnapshotState::Corrupt { path: path.to_path_buf(), reason },
    }
}

fn parse_undo_snapshot(text: &str) -> Result<BTreeMap<u32, SavedValue>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut entries: BTreeMap<u32, SavedValue> = BTreeMap::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((raw_id, raw_val)) = line.split_once('=') else {
            return Err(format!("line {line_no}: expected 'HEX_ID=value'"));
        };
        let id_str = raw_id.trim();
        if id_str.is_empty() || !id_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("line {line_no}: invalid hex setting ID '{id_str}'"));
        }
        let id = u32::from_str_radix(id_str, 16)
            .map_err(|_| format!("line {line_no}: invalid hex setting ID '{id_str}'"))?;
        if !MANAGED_SETTINGS.iter().any(|spec| spec.id == id) {
            return Err(format!("line {line_no}: unknown setting ID 0x{id:08X}"));
        }
        let val_str = raw_val.trim();
        let val = if val_str == "default" {
            SavedValue::Default
        } else if !val_str.is_empty() && val_str.bytes().all(|b| b.is_ascii_digit()) {
            let parsed = val_str
                .parse::<u32>()
                .map_err(|_| format!("line {line_no}: setting value out of range '{val_str}'"))?;
            SavedValue::Explicit(parsed)
        } else {
            return Err(format!("line {line_no}: invalid value '{val_str}'"));
        };
        if entries.insert(id, val).is_some() {
            return Err(format!("line {line_no}: duplicate setting ID 0x{id:08X}"));
        }
    }

    if entries.is_empty() {
        return Err("snapshot file is empty".into());
    }
    let missing: Vec<&str> = MANAGED_SETTINGS
        .iter()
        .filter(|spec| !entries.contains_key(&spec.id))
        .map(|spec| spec.label)
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing managed setting(s): {}", missing.join(", ")));
    }
    Ok(entries)
}

fn is_raw_profile_safe(raw: &RawProfile) -> bool {
    MANAGED_SETTINGS
        .iter()
        .all(|spec| raw.setting(spec.id) == Some(spec.safe_value))
}

fn verify_readback(expected: &[(u32, u32)], readback: &RawProfile) -> Result<(), String> {
    if !readback.has_profile {
        return Err("NVIDIA driver did not report an active swkotor.exe profile after saving.".into());
    }
    for &(id, want) in expected {
        let got = readback.setting(id);
        if got != Some(want) {
            return Err(format!(
                "Driver saved setting 0x{id:08X} as {} instead of {want}.",
                got.map_or_else(|| "unset".to_string(), |v| v.to_string()),
            ));
        }
    }
    Ok(())
}

fn format_undo_snapshot(raw: &RawProfile) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for spec in MANAGED_SETTINGS {
        match raw.setting(spec.id) {
            Some(v) => {
                let _ = writeln!(&mut out, "{:08x}={v}", spec.id);
            }
            None => {
                let _ = writeln!(&mut out, "{:08x}=default", spec.id);
            }
        }
    }
    out
}

fn stage_undo_snapshot(primary: &Path, bytes: &[u8]) -> Result<StagedFile, String> {
    let non_empty_parent = primary.parent().filter(|p| !p.as_os_str().is_empty());
    // Gate create_dir_all so invalid filename-less paths never create directories before StagedFile::stage rejects them.
    if primary.file_name().is_some()
        && let Some(dir) = non_empty_parent
    {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Couldn't create settings folder {}: {e}", dir.display()))?;
    }
    let parent = non_empty_parent.unwrap_or_else(|| Path::new("."));
    StagedFile::stage(primary, bytes)
        .map_err(|e| format!("Couldn't stage Driver Undo Snapshot in {}: {e}", parent.display()))
}

fn describe(id: u32, value: Option<u32>) -> String {
    match (id, value) {
        (_, None) => "Not set (driver default: auto)".into(),
        (THREADED_OPTIMIZATION, Some(0)) => "Auto".into(),
        (THREADED_OPTIMIZATION, Some(1)) => "On".into(),
        (THREADED_OPTIMIZATION, Some(2)) => "Off (safe)".into(),
        (PRESENT_METHOD, Some(0)) => "Prefer native (safe)".into(),
        (PRESENT_METHOD, Some(1)) => "Prefer layered on DXGI".into(),
        (PRESENT_METHOD, Some(2)) => "Auto".into(),
        (_, Some(v)) => format!("Value {v}"),
    }
}

#[cfg(windows)]
mod imp {
    use super::RawProfile;
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    type Handle = *mut c_void;
    type QueryInterface = unsafe extern "C" fn(u32) -> *mut c_void;
    type FnVoid = unsafe extern "C" fn() -> i32;
    type FnCreateSession = unsafe extern "C" fn(*mut Handle) -> i32;
    type FnSession = unsafe extern "C" fn(Handle) -> i32;
    type FnFindApp = unsafe extern "C" fn(Handle, *const u16, *mut Handle, *mut App) -> i32;
    type FnCreateProfile = unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> i32;
    type FnCreateApp = unsafe extern "C" fn(Handle, Handle, *mut App) -> i32;
    type FnGetSetting = unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> i32;
    type FnSetSetting = unsafe extern "C" fn(Handle, Handle, *mut Setting) -> i32;

    const ID_INITIALIZE: u32 = 0x0150_E828;
    const ID_CREATE_SESSION: u32 = 0x0694_D52E;
    const ID_DESTROY_SESSION: u32 = 0xDAD9_CFF8;
    const ID_LOAD_SETTINGS: u32 = 0x375D_BD6B;
    const ID_SAVE_SETTINGS: u32 = 0xFCBC_7E14;
    const ID_FIND_APPLICATION_BY_NAME: u32 = 0xEEE5_66B2;
    const ID_CREATE_PROFILE: u32 = 0xCC17_6068;
    const ID_CREATE_APPLICATION: u32 = 0x4347_A9DE;
    const ID_GET_SETTING: u32 = 0x73BF_8338;
    const ID_SET_SETTING: u32 = 0x577D_D202;

    const STRING_LEN: usize = 2048;

    #[repr(C)]
    struct App {
        version: u32,
        is_predefined: u32,
        app_name: [u16; STRING_LEN],
        user_friendly_name: [u16; STRING_LEN],
        launcher: [u16; STRING_LEN],
    }

    #[repr(C)]
    struct Profile {
        version: u32,
        profile_name: [u16; STRING_LEN],
        gpu_support: u32,
        is_predefined: u32,
        num_of_apps: u32,
        num_of_settings: u32,
    }

    #[repr(C)]
    struct Setting {
        version: u32,
        setting_name: [u16; STRING_LEN],
        setting_id: u32,
        setting_type: u32,
        setting_location: u32,
        is_current_predefined: u32,
        is_predefined_valid: u32,
        predefined: [u8; 4100],
        current: [u8; 4100],
    }

    const fn version_of<T>(v: u32) -> u32 {
        std::mem::size_of::<T>() as u32 | (v << 16)
    }

    const _: () = assert!(std::mem::size_of::<App>() == 12296);
    const _: () = assert!(std::mem::size_of::<Profile>() == 4116);
    const _: () = assert!(std::mem::size_of::<Setting>() == 12320);

    fn boxed_zeroed<T>() -> Box<T> {
        unsafe { Box::<T>::new_zeroed().assume_init() }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_wide(dst: &mut [u16; STRING_LEN], s: &str) {
        for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(STRING_LEN - 1)) {
            *d = c;
        }
    }

    struct Session {
        query: QueryInterface,
        handle: Handle,
    }

    impl Session {
        fn open() -> Result<Self, String> {
            let names = if cfg!(target_pointer_width = "64") { "nvapi64.dll" } else { "nvapi.dll" };
            let lib_name = wide(names);
            let query: QueryInterface = unsafe {
                let lib = LoadLibraryW(lib_name.as_ptr());
                if lib.is_null() {
                    return Err("No NVIDIA driver API detected on this PC (nvapi not installed).".into());
                }
                let p = GetProcAddress(lib, c"nvapi_QueryInterface".as_ptr().cast());
                let Some(p) = p else { return Err("NVIDIA driver API missing entry point.".into()) };
                std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterface>(p)
            };
            let mut s = Self { query, handle: std::ptr::null_mut() };
            let init: FnVoid = s.func(ID_INITIALIZE)?;
            check(unsafe { init() }, "initialize NVIDIA driver API")?;
            let create: FnCreateSession = s.func(ID_CREATE_SESSION)?;
            check(unsafe { create(&mut s.handle) }, "open driver settings session")?;
            let load: FnSession = s.func(ID_LOAD_SETTINGS)?;
            check(unsafe { load(s.handle) }, "load driver settings")?;
            Ok(s)
        }

        fn func<F: Copy>(&self, id: u32) -> Result<F, String> {
            let p = unsafe { (self.query)(id) };
            if p.is_null() {
                return Err(format!("NVIDIA driver does not expose function {id:08X}."));
            }
            assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) })
        }

        fn find_profile(&self) -> Result<Option<Handle>, String> {
            let find: FnFindApp = self.func(ID_FIND_APPLICATION_BY_NAME)?;
            let mut app = boxed_zeroed::<App>();
            app.version = version_of::<App>(1);
            let name = wide("swkotor.exe");
            let mut profile: Handle = std::ptr::null_mut();
            let r = unsafe { find(self.handle, name.as_ptr(), &mut profile, &mut *app) };
            Ok((r == 0 && !profile.is_null()).then_some(profile))
        }

        fn get(&self, profile: Handle, id: u32) -> Result<Option<u32>, String> {
            let get: FnGetSetting = self.func(ID_GET_SETTING)?;
            let mut s = boxed_zeroed::<Setting>();
            s.version = version_of::<Setting>(1);
            let r = unsafe { get(self.handle, profile, id, &mut *s) };
            Ok((r == 0).then(|| u32::from_le_bytes([s.current[0], s.current[1], s.current[2], s.current[3]])))
        }

        fn read_managed(&self, profile: Handle) -> Result<RawProfile, String> {
            let mut settings = BTreeMap::new();
            for spec in super::MANAGED_SETTINGS {
                if let Some(val) = self.get(profile, spec.id)? {
                    settings.insert(spec.id, val);
                }
            }
            Ok(RawProfile { has_profile: true, settings })
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            if self.handle.is_null() {
                return;
            }
            if let Ok(destroy) = self.func::<FnSession>(ID_DESTROY_SESSION) {
                unsafe { destroy(self.handle) };
            }
        }
    }

    fn check(status: i32, what: &str) -> Result<(), String> {
        if status == 0 { Ok(()) } else { Err(format!("Couldn't {what} (NVAPI status {status}).")) }
    }

    pub fn read_profile() -> Result<RawProfile, String> {
        let s = Session::open()?;
        match s.find_profile()? {
            None => Ok(RawProfile::default()),
            Some(p) => s.read_managed(p),
        }
    }

    pub fn write_settings(values: &[(u32, u32)]) -> Result<RawProfile, String> {
        let s = Session::open()?;
        let profile = match s.find_profile()? {
            Some(p) => p,
            None => {
                let create_profile: FnCreateProfile = s.func(ID_CREATE_PROFILE)?;
                let create_app: FnCreateApp = s.func(ID_CREATE_APPLICATION)?;
                let mut prof = boxed_zeroed::<Profile>();
                prof.version = version_of::<Profile>(1);
                copy_wide(&mut prof.profile_name, "KotOR Patcher Suite - swkotor.exe");
                let mut handle: Handle = std::ptr::null_mut();
                check(unsafe { create_profile(s.handle, &mut *prof, &mut handle) }, "create driver profile")?;
                let mut app = boxed_zeroed::<App>();
                app.version = version_of::<App>(1);
                copy_wide(&mut app.app_name, "swkotor.exe");
                check(unsafe { create_app(s.handle, handle, &mut *app) }, "bind swkotor.exe to profile")?;
                handle
            }
        };
        let set: FnSetSetting = s.func(ID_SET_SETTING)?;
        for (id, value) in values {
            let mut st = boxed_zeroed::<Setting>();
            st.version = version_of::<Setting>(1);
            st.setting_id = *id;
            st.setting_type = 0;
            st.current[..4].copy_from_slice(&value.to_le_bytes());
            check(unsafe { set(s.handle, profile, &mut *st) }, "set driver value")?;
        }
        let save: FnSession = s.func(ID_SAVE_SETTINGS)?;
        check(unsafe { save(s.handle) }, "save driver settings")?;
        s.read_managed(profile)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::RawProfile;
    pub fn read_profile() -> Result<RawProfile, String> {
        Err("NVIDIA driver settings are only available on Windows.".into())
    }
    pub fn write_settings(_: &[(u32, u32)]) -> Result<RawProfile, String> {
        Err("NVIDIA driver settings are only available on Windows.".into())
    }
}

#[cfg(test)]
type WriteHook = Box<dyn FnMut(&[(u32, u32)])>;

#[cfg(test)]
struct MockDrsState {
    profile: RawProfile,
    read_error: Option<String>,
    write_error: Option<String>,
    readback_override: Option<RawProfile>,
    write_calls: Vec<Vec<(u32, u32)>>,
    on_write: Option<WriteHook>,
}

/// In-memory [`DrsBackend`] test double for deterministic **NVIDIA Driver Profile** tests.
///
/// Cloning shares the underlying state so callers can retain a handle to inspect writes or
/// current profile state after passing a clone into [`NvidiaProfile::with_prefs`] or
/// [`NvidiaProfile::new`].
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct MockDrsAdapter {
    state: std::rc::Rc<std::cell::RefCell<MockDrsState>>,
}

#[cfg(test)]
impl MockDrsAdapter {
    pub(crate) fn without_profile() -> Self {
        Self::from_raw(RawProfile::default())
    }

    pub(crate) fn with_profile(entries: &[(u32, u32)]) -> Self {
        let mut settings = BTreeMap::new();
        for &(id, val) in entries {
            settings.insert(id, val);
        }
        Self::from_raw(RawProfile { has_profile: true, settings })
    }

    pub(crate) fn from_raw(profile: RawProfile) -> Self {
        Self {
            state: std::rc::Rc::new(std::cell::RefCell::new(MockDrsState {
                profile,
                read_error: None,
                write_error: None,
                readback_override: None,
                write_calls: Vec::new(),
                on_write: None,
            })),
        }
    }

    pub(crate) fn with_read_error(self, err: impl Into<String>) -> Self {
        self.state.borrow_mut().read_error = Some(err.into());
        self
    }

    pub(crate) fn with_write_error(self, err: impl Into<String>) -> Self {
        self.state.borrow_mut().write_error = Some(err.into());
        self
    }

    pub(crate) fn with_readback(self, readback: RawProfile) -> Self {
        self.state.borrow_mut().readback_override = Some(readback);
        self
    }

    pub(crate) fn with_on_write(self, hook: impl FnMut(&[(u32, u32)]) + 'static) -> Self {
        self.state.borrow_mut().on_write = Some(Box::new(hook));
        self
    }

    pub(crate) fn write_calls(&self) -> Vec<Vec<(u32, u32)>> {
        self.state.borrow().write_calls.clone()
    }

    pub(crate) fn current_profile(&self) -> RawProfile {
        self.state.borrow().profile.clone()
    }
}

#[cfg(test)]
impl DrsBackend for MockDrsAdapter {
    fn read_profile(&self) -> Result<RawProfile, String> {
        let st = self.state.borrow();
        if let Some(err) = &st.read_error {
            return Err(err.clone());
        }
        Ok(st.profile.clone())
    }

    fn write_settings(&self, values: &[(u32, u32)]) -> Result<RawProfile, String> {
        let mut st = self.state.borrow_mut();
        st.write_calls.push(values.to_vec());
        if let Some(hook) = st.on_write.as_mut() {
            hook(values);
        }
        if let Some(err) = &st.write_error {
            return Err(err.clone());
        }
        st.profile.has_profile = true;
        for &(id, val) in values {
            st.profile.settings.insert(id, val);
        }
        if let Some(readback) = st.readback_override.take() {
            return Ok(readback);
        }
        Ok(st.profile.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kotor-nvidia-{label}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn list_tmp_files(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".tmp")))
            .collect()
    }

    #[test]
    fn status_reports_setting_metadata_safety_and_primary_over_legacy_undo_precedence() {
        let dir = temp_dir("status-meta");
        let primary = dir.join("primary").join("nvidia-undo.txt");
        let legacy = dir.join("legacy").join("nvidia-undo.txt");

        // 1. No profile, no snapshot
        let absent = NvidiaProfile::new(MockDrsAdapter::without_profile(), Some(primary.clone()))
            .with_legacy_undo(&legacy);
        let st = absent.status().unwrap();
        assert!(!st.has_profile);
        assert!(!st.is_safe());
        assert_eq!(st.undo, UndoState::None);
        assert_eq!(
            st.settings,
            vec![
                SettingStatus {
                    label: "Threaded optimization",
                    hex_id: "0x20C1221E",
                    value_description: "Not set (driver default: auto)".into(),
                    is_safe: false,
                },
                SettingStatus {
                    label: "Vulkan/OpenGL present method",
                    hex_id: "0x20D690F8",
                    value_description: "Not set (driver default: auto)".into(),
                    is_safe: false,
                },
            ]
        );

        // 2. Existing unsafe profile with custom + unknown values
        let unsafe_prof = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 1), (0x20D6_90F8, 1)]),
            Some(primary.clone()),
        );
        let st = unsafe_prof.status().unwrap();
        assert!(st.has_profile);
        assert!(!st.is_safe());
        assert_eq!(st.settings[0].value_description, "On");
        assert!(!st.settings[0].is_safe);
        assert_eq!(st.settings[1].value_description, "Prefer layered on DXGI");
        assert!(!st.settings[1].is_safe);

        let unknown_val_prof = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 99)]),
            Some(primary.clone()),
        );
        let st = unknown_val_prof.status().unwrap();
        assert!(!st.is_safe());
        assert!(st.settings[0].is_safe);
        assert_eq!(st.settings[1].value_description, "Value 99");
        assert!(!st.settings[1].is_safe);

        // 3. Existing safe profile
        let safe_prof = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary.clone()),
        );
        let st = safe_prof.status().unwrap();
        assert!(st.has_profile);
        assert!(st.is_safe());
        assert_eq!(st.settings[0].value_description, "Off (safe)");
        assert!(st.settings[0].is_safe);
        assert_eq!(st.settings[1].value_description, "Prefer native (safe)");
        assert!(st.settings[1].is_safe);

        // 4. Absent primary + valid legacy -> UndoState::Available
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, "20c1221e=default\n20d690f8=1\n").unwrap();
        assert_eq!(absent.status().unwrap().undo, UndoState::Available);

        // 5. Corrupt primary + valid legacy -> primary takes precedence, surfacing Corrupt without deleting
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::write(&primary, "not-a-valid-snapshot\n").unwrap();
        match absent.status().unwrap().undo {
            UndoState::Corrupt { path, reason } => {
                assert_eq!(path, primary);
                assert!(!reason.is_empty());
            }
            other => panic!("expected Corrupt primary, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(&primary).unwrap(), "not-a-valid-snapshot\n");

        // 6. Valid primary -> Available
        fs::write(&primary, "20c1221e=0\n20d690f8=2\n").unwrap();
        assert_eq!(absent.status().unwrap().undo, UndoState::Available);

        // 7. Absent primary + corrupt legacy -> Corrupt pointing at legacy
        fs::remove_file(&primary).unwrap();
        fs::write(&legacy, "").unwrap();
        match absent.status().unwrap().undo {
            UndoState::Corrupt { path, .. } => assert_eq!(path, legacy),
            other => panic!("expected Corrupt legacy, got {other:?}"),
        }
        assert!(legacy.exists(), "corrupt legacy snapshot must not be deleted");

        // 8. Backend read error propagates cleanly
        let err_prof = NvidiaProfile::new(
            MockDrsAdapter::without_profile().with_read_error("nvapi missing"),
            None,
        );
        assert_eq!(err_prof.status().unwrap_err(), "nvapi missing");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_safe_short_circuits_as_noop_when_already_safe() {
        let dir = temp_dir("apply-noop");
        let primary_dir = dir.join("never-created");
        let primary = primary_dir.join("nvidia-undo.txt");

        let profile = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary.clone()),
        );
        let out = profile.apply_safe().unwrap();
        assert_eq!(out, ApplyOutcome { changed: false, undo_warning: None });
        assert!(profile.backend.write_calls().is_empty());
        assert!(!primary_dir.exists(), "no-op apply must not create settings directory");
        assert!(!primary.exists(), "no-op apply must not create undo snapshot");

        // Also short-circuits even when undo_paths is None
        let no_dir_profile = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            None,
        );
        assert_eq!(
            no_dir_profile.apply_safe().unwrap(),
            ApplyOutcome { changed: false, undo_warning: None }
        );
        assert!(no_dir_profile.backend.write_calls().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_safe_stages_tmp_before_nvapi_then_promotes_atomically_with_zero_leftovers() {
        use std::rc::Rc;

        // Case A: no prior profile -> records "default" entries, stages .tmp before NVAPI write
        let dir = temp_dir("apply-fresh-default");
        let primary_dir = dir.join("suite-config");
        let primary = primary_dir.join("nvidia-undo.txt");

        struct WriteObservation {
            primary_existed: bool,
            tmp_contents: Vec<String>,
        }

        let observed_during_write: Rc<RefCell<Option<WriteObservation>>> =
            Rc::new(RefCell::new(None));
        let obs_clone = Rc::clone(&observed_during_write);
        let primary_dir_clone = primary_dir.clone();
        let primary_clone = primary.clone();

        let backend = MockDrsAdapter::without_profile().with_on_write(move |_| {
            let primary_existed = primary_clone.exists();
            let tmp_contents: Vec<String> = list_tmp_files(&primary_dir_clone)
                .into_iter()
                .map(|p| fs::read_to_string(p).unwrap())
                .collect();
            *obs_clone.borrow_mut() = Some(WriteObservation { primary_existed, tmp_contents });
        });

        let profile = NvidiaProfile::new(backend, Some(primary.clone()));
        let out = profile.apply_safe().unwrap();
        assert_eq!(out, ApplyOutcome { changed: true, undo_warning: None });
        assert_eq!(
            profile.backend.write_calls(),
            vec![vec![(0x20C1_221E, 2), (0x20D6_90F8, 0)]]
        );

        let WriteObservation { primary_existed, tmp_contents } =
            observed_during_write.borrow_mut().take().unwrap();
        assert!(!primary_existed, "nvidia-undo.txt must not exist before NVAPI write succeeds");
        assert_eq!(
            tmp_contents,
            vec!["20c1221e=default\n20d690f8=default\n".to_string()],
            "sibling .tmp must be staged with pre-change snapshot before calling NVAPI"
        );

        assert_eq!(
            fs::read_to_string(&primary).unwrap(),
            "20c1221e=default\n20d690f8=default\n"
        );
        assert!(
            list_tmp_files(&primary_dir).is_empty(),
            "zero leftover .tmp files should remain after atomic promotion"
        );

        let after = profile.status().unwrap();
        assert!(after.has_profile);
        assert!(after.is_safe());
        assert_eq!(after.undo, UndoState::Available);

        // Case B: existing custom numeric settings -> records exact numeric pre-change values
        let custom_dir = temp_dir("apply-fresh-numeric");
        let custom_primary = custom_dir.join("nvidia-undo.txt");
        let custom_profile = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 1), (0x20D6_90F8, 1)]),
            Some(custom_primary.clone()),
        );
        assert_eq!(
            custom_profile.apply_safe().unwrap(),
            ApplyOutcome { changed: true, undo_warning: None }
        );
        assert_eq!(
            fs::read_to_string(&custom_primary).unwrap(),
            "20c1221e=1\n20d690f8=1\n"
        );
        assert!(list_tmp_files(&custom_dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&custom_dir);
    }

    #[test]
    fn apply_safe_preserves_existing_valid_primary_and_legacy_snapshots() {
        use std::rc::Rc;

        // Case A: valid primary snapshot already exists -> preserved untouched with zero .tmp files
        let dir = temp_dir("apply-preserve");
        let primary_dir = dir.join("primary");
        let primary = primary_dir.join("nvidia-undo.txt");
        fs::create_dir_all(&primary_dir).unwrap();
        let original_primary = "20c1221e=default\n20d690f8=default\n";
        fs::write(&primary, original_primary).unwrap();

        let saw_tmps = Rc::new(RefCell::new(false));
        let saw_tmps_clone = Rc::clone(&saw_tmps);
        let primary_dir_clone = primary_dir.clone();
        let backend = MockDrsAdapter::with_profile(&[(0x20C1_221E, 1), (0x20D6_90F8, 1)])
            .with_on_write(move |_| {
                if !list_tmp_files(&primary_dir_clone).is_empty() {
                    *saw_tmps_clone.borrow_mut() = true;
                }
            });
        let prof_a = NvidiaProfile::new(backend, Some(primary.clone()));
        assert_eq!(
            prof_a.apply_safe().unwrap(),
            ApplyOutcome { changed: true, undo_warning: None }
        );
        assert!(!*saw_tmps.borrow(), "must not stage .tmp when valid primary snapshot already exists");
        assert_eq!(fs::read_to_string(&primary).unwrap(), original_primary);
        assert!(list_tmp_files(&primary_dir).is_empty());

        // Case B: primary absent, valid legacy snapshot exists -> legacy preserved, primary not created
        let unused_primary_dir = dir.join("unused-primary");
        let unused_primary = unused_primary_dir.join("nvidia-undo.txt");
        let legacy_dir = dir.join("legacy");
        let legacy = legacy_dir.join("nvidia-undo.txt");
        fs::create_dir_all(&legacy_dir).unwrap();
        let original_legacy = "20c1221e=1\n20d690f8=default\n";
        fs::write(&legacy, original_legacy).unwrap();

        let prof_b = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 0), (0x20D6_90F8, 2)]),
            Some(unused_primary.clone()),
        )
        .with_legacy_undo(&legacy);
        assert_eq!(
            prof_b.apply_safe().unwrap(),
            ApplyOutcome { changed: true, undo_warning: None }
        );
        assert_eq!(fs::read_to_string(&legacy).unwrap(), original_legacy);
        assert!(!unused_primary_dir.exists(), "must not create primary dir when preserving legacy snapshot");
        assert!(list_tmp_files(&legacy_dir).is_empty());
        assert_eq!(prof_b.status().unwrap().undo, UndoState::Available);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_safe_fails_closed_in_preflight_on_corrupt_missing_or_unwritable_undo_path() {
        let dir = temp_dir("apply-preflight-fail");

        // Case A: corrupt primary + valid legacy -> refuses before NVAPI, names primary, leaves untouched
        let primary = dir.join("primary").join("nvidia-undo.txt");
        let legacy = dir.join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&primary, "corrupt-data\n").unwrap();
        fs::write(&legacy, "20c1221e=default\n20d690f8=default\n").unwrap();

        let prof_corrupt_primary = NvidiaProfile::new(
            MockDrsAdapter::without_profile(),
            Some(primary.clone()),
        )
        .with_legacy_undo(&legacy);
        let err = prof_corrupt_primary.apply_safe().unwrap_err();
        assert!(
            err.contains(&primary.to_string_lossy().to_string()),
            "error should name corrupt primary path: {err}"
        );
        assert!(prof_corrupt_primary.backend.write_calls().is_empty());
        assert_eq!(fs::read_to_string(&primary).unwrap(), "corrupt-data\n");

        // Case B: absent primary + corrupt legacy -> refuses before NVAPI, names legacy, leaves untouched
        fs::remove_file(&primary).unwrap();
        fs::write(&legacy, "20c1221e=1\n").unwrap(); // incomplete
        let prof_corrupt_legacy = NvidiaProfile::new(
            MockDrsAdapter::without_profile(),
            Some(primary.clone()),
        )
        .with_legacy_undo(&legacy);
        let err = prof_corrupt_legacy.apply_safe().unwrap_err();
        assert!(
            err.contains(&legacy.to_string_lossy().to_string()),
            "error should name corrupt legacy path: {err}"
        );
        assert!(prof_corrupt_legacy.backend.write_calls().is_empty());
        assert_eq!(fs::read_to_string(&legacy).unwrap(), "20c1221e=1\n");

        // Case C: missing primary config dir (None) with no snapshot -> fails closed before NVAPI
        let prof_no_dir = NvidiaProfile::new(MockDrsAdapter::without_profile(), None);
        assert!(prof_no_dir.apply_safe().is_err());
        assert!(prof_no_dir.backend.write_calls().is_empty());

        // Case D: unwritable parent path (regular file blocking directory creation) -> fails closed before NVAPI
        let blocking_file = dir.join("not-a-directory");
        fs::write(&blocking_file, "blocker").unwrap();
        let blocked_primary = blocking_file.join("nvidia-undo.txt");
        let prof_blocked = NvidiaProfile::new(
            MockDrsAdapter::without_profile(),
            Some(blocked_primary),
        );
        assert!(prof_blocked.apply_safe().is_err());
        assert!(prof_blocked.backend.write_calls().is_empty());
        assert_eq!(fs::read_to_string(&blocking_file).unwrap(), "blocker");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_safe_cleans_up_staged_tmp_on_driver_error_and_readback_mismatch() {
        use std::rc::Rc;

        // Case A: NVAPI write_settings returns error -> .tmp removed, nvidia-undo.txt never created
        let dir_err = temp_dir("apply-driver-err");
        let primary_err = dir_err.join("nvidia-undo.txt");
        let saw_staged = Rc::new(RefCell::new(false));
        let saw_staged_clone = Rc::clone(&saw_staged);
        let dir_err_clone = dir_err.clone();
        let backend_err = MockDrsAdapter::without_profile()
            .with_on_write(move |_| {
                *saw_staged_clone.borrow_mut() = !list_tmp_files(&dir_err_clone).is_empty();
            })
            .with_write_error("NVAPI save failed");
        let prof_err = NvidiaProfile::new(backend_err, Some(primary_err.clone()));
        assert_eq!(prof_err.apply_safe().unwrap_err(), "NVAPI save failed");
        assert!(*saw_staged.borrow(), "expected .tmp to be staged before write_settings failed");
        assert!(!primary_err.exists(), "nvidia-undo.txt must never be created on driver error");
        assert!(list_tmp_files(&dir_err).is_empty(), "staged .tmp must be cleaned up on driver error");

        // Case B: post-save readback reports wrong value -> Err, .tmp removed, no nvidia-undo.txt
        let dir_mismatch = temp_dir("apply-readback-mismatch");
        let primary_mismatch = dir_mismatch.join("nvidia-undo.txt");
        let mut wrong_settings = BTreeMap::new();
        wrong_settings.insert(0x20C1_221E, 1); // expected 2
        wrong_settings.insert(0x20D6_90F8, 0);
        let backend_mismatch = MockDrsAdapter::without_profile().with_readback(RawProfile {
            has_profile: true,
            settings: wrong_settings,
        });
        let prof_mismatch = NvidiaProfile::new(backend_mismatch, Some(primary_mismatch.clone()));
        let err = prof_mismatch.apply_safe().unwrap_err();
        assert!(err.contains("20C1221E"), "mismatch error should identify setting: {err}");
        assert!(!primary_mismatch.exists());
        assert!(list_tmp_files(&dir_mismatch).is_empty());

        // Case C: post-save readback reports missing profile -> Err, .tmp removed, no nvidia-undo.txt
        let dir_missing = temp_dir("apply-readback-no-profile");
        let primary_missing = dir_missing.join("nvidia-undo.txt");
        let backend_missing = MockDrsAdapter::without_profile().with_readback(RawProfile::default());
        let prof_missing = NvidiaProfile::new(backend_missing, Some(primary_missing.clone()));
        assert!(prof_missing.apply_safe().is_err());
        assert!(!primary_missing.exists());
        assert!(list_tmp_files(&dir_missing).is_empty());

        let _ = fs::remove_dir_all(&dir_err);
        let _ = fs::remove_dir_all(&dir_mismatch);
        let _ = fs::remove_dir_all(&dir_missing);
    }

    #[test]
    fn apply_safe_returns_ok_with_undo_warning_and_preserves_tmp_when_post_write_rename_fails() {
        let dir = temp_dir("apply-rename-warn");
        let primary = dir.join("nvidia-undo.txt");
        let primary_for_hook = primary.clone();

        // Simulate rename failure after verified NVAPI write by placing a directory at `primary`.
        let backend = MockDrsAdapter::with_profile(&[(0x20C1_221E, 1)]).with_on_write(move |_| {
            fs::create_dir(&primary_for_hook).unwrap();
        });
        let profile = NvidiaProfile::new(backend, Some(primary.clone()));

        let out = profile.apply_safe().unwrap();
        assert!(out.changed);
        let warn = out
            .undo_warning
            .expect("expected non-fatal undo_warning when post-write rename fails");
        let tmps = list_tmp_files(&dir);
        assert_eq!(tmps.len(), 1, "staged .tmp must be preserved when rename fails: {tmps:?}");
        assert!(
            warn.contains(&tmps[0].to_string_lossy().to_string()),
            "undo_warning must name preserved .tmp path ({}): {warn}",
            tmps[0].display()
        );
        assert_eq!(
            fs::read_to_string(&tmps[0]).unwrap(),
            "20c1221e=1\n20d690f8=default\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_writes_explicit_auto_and_custom_numeric_values_preserving_profile() {
        let dir = temp_dir("restore-auto-numeric");

        // Case A: fresh apply from no profile -> restore translates "default" to explicit Auto (0 / 2)
        let primary_a = dir.join("a").join("nvidia-undo.txt");
        let prof_a = NvidiaProfile::new(MockDrsAdapter::without_profile(), Some(primary_a.clone()));
        prof_a.apply_safe().unwrap();
        let out = prof_a.restore().unwrap();
        assert_eq!(out, RestoreOutcome { undo_warning: None });
        assert_eq!(
            prof_a.backend.write_calls(),
            vec![
                vec![(0x20C1_221E, 2), (0x20D6_90F8, 0)],
                vec![(0x20C1_221E, 0), (0x20D6_90F8, 2)],
            ]
        );
        assert!(!primary_a.exists(), "primary snapshot should be removed after verified restore");
        let st_a = prof_a.status().unwrap();
        assert!(st_a.has_profile, "swkotor.exe profile must remain intact after restore");
        assert!(!st_a.is_safe());
        assert_eq!(st_a.settings[0].value_description, "Auto");
        assert_eq!(st_a.settings[1].value_description, "Auto");
        assert_eq!(st_a.undo, UndoState::None);

        // Case B: custom numeric + "default", blank lines, CRLF, BOM, uppercase hex, reversed order,
        // and unrelated user setting on profile stays intact.
        let primary_b = dir.join("b").join("nvidia-undo.txt");
        fs::create_dir_all(primary_b.parent().unwrap()).unwrap();
        fs::write(
            &primary_b,
            "\u{feff}\r\n  20D690F8 = default \r\n\t \r\n20c1221e=1\r\n",
        )
        .unwrap();
        let prof_b = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[
                (0x20C1_221E, 2),
                (0x20D6_90F8, 0),
                (0xDEAD_BEEF, 7),
            ]),
            Some(primary_b.clone()),
        );
        assert_eq!(prof_b.restore().unwrap(), RestoreOutcome { undo_warning: None });
        assert_eq!(
            prof_b.backend.write_calls(),
            vec![vec![(0x20C1_221E, 1), (0x20D6_90F8, 2)]]
        );
        assert!(!primary_b.exists());
        let st_b = prof_b.status().unwrap();
        assert!(st_b.has_profile);
        assert_eq!(st_b.settings[0].value_description, "On");
        assert_eq!(st_b.settings[1].value_description, "Auto");
        assert_eq!(st_b.undo, UndoState::None);
        assert_eq!(
            prof_b.backend.current_profile().setting(0xDEAD_BEEF),
            Some(7),
            "unrelated profile settings must remain intact"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_supports_legacy_fallback_and_cleans_up_both_primary_and_legacy() {
        let dir = temp_dir("restore-legacy-cleanup");

        // Case A: primary absent, legacy present -> restores from legacy and removes legacy
        let primary_a = dir.join("case-a").join("primary").join("nvidia-undo.txt");
        let legacy_a = dir.join("case-a").join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(legacy_a.parent().unwrap()).unwrap();
        fs::write(&legacy_a, "20c1221e=1\n20d690f8=1\n").unwrap();

        let prof_a = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary_a.clone()),
        )
        .with_legacy_undo(&legacy_a);
        assert_eq!(prof_a.restore().unwrap(), RestoreOutcome { undo_warning: None });
        assert_eq!(
            prof_a.backend.write_calls(),
            vec![vec![(0x20C1_221E, 1), (0x20D6_90F8, 1)]]
        );
        assert!(!legacy_a.exists());
        assert_eq!(prof_a.status().unwrap().undo, UndoState::None);

        // Case B: both primary and legacy present (distinct) -> restores primary and removes BOTH
        let primary_b = dir.join("case-b").join("primary").join("nvidia-undo.txt");
        let legacy_b = dir.join("case-b").join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(primary_b.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy_b.parent().unwrap()).unwrap();
        fs::write(&primary_b, "20c1221e=1\n20d690f8=default\n").unwrap();
        fs::write(&legacy_b, "20c1221e=default\n20d690f8=1\n").unwrap();

        let prof_b = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary_b.clone()),
        )
        .with_legacy_undo(&legacy_b);
        assert_eq!(prof_b.restore().unwrap(), RestoreOutcome { undo_warning: None });
        assert_eq!(
            prof_b.backend.write_calls(),
            vec![vec![(0x20C1_221E, 1), (0x20D6_90F8, 2)]]
        );
        assert!(!primary_b.exists(), "primary snapshot must be removed");
        assert!(!legacy_b.exists(), "legacy snapshot must also be removed on verified restore");
        assert_eq!(prof_b.status().unwrap().undo, UndoState::None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_fails_closed_when_snapshot_absent_or_corrupt_without_deleting_files() {
        let dir = temp_dir("restore-absent-corrupt");
        let primary = dir.join("nvidia-undo.txt");

        // Absent snapshot (configured path and None path)
        let absent_prof = NvidiaProfile::new(MockDrsAdapter::without_profile(), Some(primary.clone()));
        assert!(absent_prof.restore().is_err());
        assert!(absent_prof.backend.write_calls().is_empty());

        let none_prof = NvidiaProfile::new(MockDrsAdapter::without_profile(), None);
        assert!(none_prof.restore().is_err());
        assert!(none_prof.backend.write_calls().is_empty());

        // Strict parser rejection cases — corrupt file must NEVER be deleted or overwritten
        let bad_cases: &[(&str, &str)] = &[
            ("empty", ""),
            ("whitespace-only", "   \n\t\r\n  "),
            ("missing-equals", "20c1221e default\n20d690f8=default\n"),
            ("comment-without-equals", "# comment\n20c1221e=1\n20d690f8=0\n"),
            ("invalid-hex-id", "nothex=1\n20d690f8=0\n"),
            ("plus-prefixed-hex-id", "+20c1221e=1\n20d690f8=0\n"),
            ("0x-prefixed-hex-id", "0x20c1221e=1\n20d690f8=0\n"),
            ("unknown-setting-id", "20c1221e=1\n20d690f8=0\ndeadbeef=1\n"),
            ("duplicate-setting-id", "20c1221e=1\n20c1221e=2\n20d690f8=0\n"),
            ("non-numeric-value", "20c1221e=off\n20d690f8=0\n"),
            ("negative-value", "20c1221e=-1\n20d690f8=0\n"),
            ("plus-prefixed-value", "20c1221e=+1\n20d690f8=0\n"),
            ("empty-value", "20c1221e=\n20d690f8=0\n"),
            ("overflow-u32-value", "20c1221e=99999999999999\n20d690f8=0\n"),
            ("partial-missing-present", "20c1221e=1\n"),
            ("partial-missing-threaded", "20d690f8=0\n"),
        ];

        for &(label, content) in bad_cases {
            fs::write(&primary, content).unwrap();
            let prof = NvidiaProfile::new(
                MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
                Some(primary.clone()),
            );
            match prof.status().unwrap().undo {
                UndoState::Corrupt { path, reason } => {
                    assert_eq!(path, primary, "case {label}: wrong corrupt path");
                    assert!(!reason.is_empty(), "case {label}: empty reason");
                }
                other => panic!("case {label}: expected UndoState::Corrupt, got {other:?}"),
            }
            let err = prof.restore().unwrap_err();
            assert!(
                err.contains(&primary.to_string_lossy().to_string()),
                "case {label}: restore error should name corrupt path: {err}"
            );
            assert!(prof.backend.write_calls().is_empty(), "case {label}: must not touch NVAPI");
            assert_eq!(
                fs::read_to_string(&primary).unwrap(),
                content,
                "case {label}: corrupt file must never be deleted or modified"
            );
        }

        // Invalid UTF-8 bytes
        let raw_bad_utf8 = [0xFFu8, 0xFE, 0x00];
        fs::write(&primary, raw_bad_utf8).unwrap();
        let utf8_prof = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary.clone()),
        );
        assert!(matches!(utf8_prof.status().unwrap().undo, UndoState::Corrupt { .. }));
        assert!(utf8_prof.restore().is_err());
        assert!(utf8_prof.backend.write_calls().is_empty());
        assert_eq!(fs::read(&primary).unwrap(), raw_bad_utf8);

        // Directory masquerading as snapshot file
        fs::remove_file(&primary).unwrap();
        fs::create_dir(&primary).unwrap();
        let dir_prof = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary.clone()),
        );
        assert!(matches!(dir_prof.status().unwrap().undo, UndoState::Corrupt { .. }));
        assert!(dir_prof.restore().is_err());
        assert!(dir_prof.backend.write_calls().is_empty());
        assert!(primary.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_preserves_snapshot_on_driver_error_and_readback_mismatch() {
        let dir = temp_dir("restore-driver-fail");
        let primary = dir.join("primary").join("nvidia-undo.txt");
        let legacy = dir.join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let snap = "20c1221e=default\n20d690f8=default\n";
        fs::write(&primary, snap).unwrap();
        fs::write(&legacy, snap).unwrap();

        // Case A: driver write_settings error -> snapshots untouched
        let prof_err = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)])
                .with_write_error("NVAPI write denied"),
            Some(primary.clone()),
        )
        .with_legacy_undo(&legacy);
        assert_eq!(prof_err.restore().unwrap_err(), "NVAPI write denied");
        assert_eq!(fs::read_to_string(&primary).unwrap(), snap);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), snap);

        // Case B: post-save readback mismatch -> snapshots untouched
        let mut wrong = BTreeMap::new();
        wrong.insert(0x20C1_221E, 0);
        wrong.insert(0x20D6_90F8, 0); // expected Auto = 2
        let prof_mismatch = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)])
                .with_readback(RawProfile { has_profile: true, settings: wrong }),
            Some(primary.clone()),
        )
        .with_legacy_undo(&legacy);
        let err = prof_mismatch.restore().unwrap_err();
        assert!(err.contains("20D690F8"), "expected mismatched setting ID in error: {err}");
        assert_eq!(fs::read_to_string(&primary).unwrap(), snap);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), snap);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_returns_ok_with_undo_warning_when_post_restore_delete_fails() {
        let dir = temp_dir("restore-delete-warn");
        let primary = dir.join("primary").join("nvidia-undo.txt");
        let legacy = dir.join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(primary.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&primary, "20c1221e=1\n20d690f8=default\n").unwrap();
        fs::write(&legacy, "20c1221e=default\n20d690f8=default\n").unwrap();

        // Replace `primary` with a directory during NVAPI write so `remove_file(&primary)` fails
        // deterministically on all platforms while `legacy` remains removable.
        let primary_for_hook = primary.clone();
        let backend = MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)])
            .with_on_write(move |_| {
                fs::remove_file(&primary_for_hook).unwrap();
                fs::create_dir(&primary_for_hook).unwrap();
            });
        let prof = NvidiaProfile::new(backend, Some(primary.clone())).with_legacy_undo(&legacy);

        let out = prof.restore().unwrap();
        let warn = out
            .undo_warning
            .expect("expected non-fatal undo_warning when post-restore deletion fails");
        assert!(
            warn.contains(&primary.to_string_lossy().to_string()),
            "undo_warning should name the undeleted path ({}): {warn}",
            primary.display()
        );
        assert!(!legacy.exists(), "legacy snapshot should still be cleaned up even if primary delete fails");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_preserves_corrupt_or_unreadable_legacy_snapshot_during_dual_cleanup() {
        let dir = temp_dir("restore-corrupt-legacy");

        // Case A: valid primary + malformed legacy -> restores primary, deletes primary,
        // preserves corrupt legacy intact, and reports a non-fatal undo_warning naming legacy.
        let primary_a = dir.join("case-a").join("primary").join("nvidia-undo.txt");
        let legacy_a = dir.join("case-a").join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(primary_a.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy_a.parent().unwrap()).unwrap();
        fs::write(&primary_a, "20c1221e=1\n20d690f8=default\n").unwrap();
        let corrupt_content = "corrupt-legacy-entry\n";
        fs::write(&legacy_a, corrupt_content).unwrap();

        let prof_a = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary_a.clone()),
        )
        .with_legacy_undo(&legacy_a);
        let out_a = prof_a.restore().unwrap();
        assert_eq!(
            prof_a.backend.write_calls(),
            vec![vec![(0x20C1_221E, 1), (0x20D6_90F8, 2)]]
        );
        assert!(!primary_a.exists(), "valid primary snapshot must be removed after restore");
        assert_eq!(
            fs::read_to_string(&legacy_a).unwrap(),
            corrupt_content,
            "corrupt legacy snapshot must be preserved intact during dual cleanup"
        );
        let warn_a = out_a
            .undo_warning
            .expect("expected non-fatal undo_warning when corrupt legacy snapshot is preserved");
        assert!(
            warn_a.contains(&legacy_a.to_string_lossy().to_string()),
            "undo_warning should name the preserved legacy path ({}): {warn_a}",
            legacy_a.display()
        );
        match prof_a.status().unwrap().undo {
            UndoState::Corrupt { path, .. } => assert_eq!(path, legacy_a),
            other => panic!("expected Corrupt legacy after primary cleanup, got {other:?}"),
        }

        // Case B: valid primary + unreadable (invalid UTF-8) legacy -> same preservation & warning.
        let primary_b = dir.join("case-b").join("primary").join("nvidia-undo.txt");
        let legacy_b = dir.join("case-b").join("legacy").join("nvidia-undo.txt");
        fs::create_dir_all(primary_b.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy_b.parent().unwrap()).unwrap();
        fs::write(&primary_b, "20c1221e=default\n20d690f8=1\n").unwrap();
        let unreadable_bytes = [0xFFu8, 0xFE, 0x00];
        fs::write(&legacy_b, unreadable_bytes).unwrap();

        let prof_b = NvidiaProfile::new(
            MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]),
            Some(primary_b.clone()),
        )
        .with_legacy_undo(&legacy_b);
        let out_b = prof_b.restore().unwrap();
        assert_eq!(
            prof_b.backend.write_calls(),
            vec![vec![(0x20C1_221E, 0), (0x20D6_90F8, 1)]]
        );
        assert!(!primary_b.exists(), "valid primary snapshot must be removed after restore");
        assert_eq!(
            fs::read(&legacy_b).unwrap(),
            unreadable_bytes,
            "unreadable legacy snapshot must be preserved intact during dual cleanup"
        );
        let warn_b = out_b
            .undo_warning
            .expect("expected non-fatal undo_warning when unreadable legacy snapshot is preserved");
        assert!(
            warn_b.contains(&legacy_b.to_string_lossy().to_string()),
            "undo_warning should name the preserved legacy path ({}): {warn_b}",
            legacy_b.display()
        );
        match prof_b.status().unwrap().undo {
            UndoState::Corrupt { path, .. } => assert_eq!(path, legacy_b),
            other => panic!("expected Corrupt legacy after primary cleanup, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_prefs_wires_in_dir_legacy_ephemeral_and_unavailable_driver_undo_paths() {
        const CHILD_MODE: &str = "KOTOR_NVIDIA_WITH_PREFS_MODE";
        const CHILD_LEGACY_DIR: &str = "KOTOR_NVIDIA_WITH_PREFS_LEGACY_DIR";

        fn assert_no_undo_paths_fails_closed(prefs: &UserPrefs) {
            assert!(prefs.driver_undo_paths().is_none());

            let unsafe_adapter = MockDrsAdapter::without_profile();
            let prof = NvidiaProfile::with_prefs(unsafe_adapter.clone(), prefs);
            let st = prof.status().unwrap();
            assert!(!st.has_profile);
            assert!(!st.is_safe());
            assert_eq!(st.undo, UndoState::None);

            let err = prof.apply_safe().unwrap_err();
            assert!(err.contains("Driver Undo Snapshot"), "unexpected error: {err}");
            assert!(unsafe_adapter.write_calls().is_empty());

            assert!(prof.restore().is_err());
            assert!(unsafe_adapter.write_calls().is_empty());

            // Already-safe profile still short-circuits cleanly with zero writes.
            let safe_adapter =
                MockDrsAdapter::with_profile(&[(0x20C1_221E, 2), (0x20D6_90F8, 0)]);
            let safe_prof = NvidiaProfile::with_prefs(safe_adapter.clone(), prefs);
            assert_eq!(
                safe_prof.apply_safe().unwrap(),
                ApplyOutcome { changed: false, undo_warning: None }
            );
            assert!(safe_adapter.write_calls().is_empty());
        }

        if let Ok(mode) = std::env::var(CHILD_MODE) {
            let prefs = match mode.as_str() {
                "unavailable" => UserPrefs::default_user(),
                "ephemeral" => {
                    let legacy_dir = PathBuf::from(std::env::var_os(CHILD_LEGACY_DIR).unwrap());
                    UserPrefs::ephemeral().with_legacy_dir(&legacy_dir)
                }
                other => panic!("unexpected child test mode: {other}"),
            };
            assert_no_undo_paths_fails_closed(&prefs);
            return;
        }

        let dir = temp_dir("with-prefs");

        // 1. UserPrefs::in_dir wires primary nvidia-undo.txt through apply_safe and restore.
        let primary_dir = dir.join("primary-only");
        let primary_undo = primary_dir.join("nvidia-undo.txt");
        let adapter_in_dir = MockDrsAdapter::without_profile();
        let prof_in_dir = NvidiaProfile::with_prefs(adapter_in_dir.clone(), &UserPrefs::in_dir(&primary_dir));
        assert_eq!(prof_in_dir.status().unwrap().undo, UndoState::None);
        assert_eq!(
            prof_in_dir.apply_safe().unwrap(),
            ApplyOutcome { changed: true, undo_warning: None }
        );
        assert_eq!(
            fs::read_to_string(&primary_undo).unwrap(),
            "20c1221e=default\n20d690f8=default\n"
        );
        assert!(list_tmp_files(&primary_dir).is_empty());
        assert_eq!(prof_in_dir.status().unwrap().undo, UndoState::Available);
        assert_eq!(prof_in_dir.restore().unwrap(), RestoreOutcome { undo_warning: None });
        assert!(!primary_undo.exists());
        assert_eq!(prof_in_dir.status().unwrap().undo, UndoState::None);
        assert_eq!(
            adapter_in_dir.write_calls(),
            vec![
                vec![(0x20C1_221E, 2), (0x20D6_90F8, 0)],
                vec![(0x20C1_221E, 0), (0x20D6_90F8, 2)],
            ]
        );

        // 2. UserPrefs::in_dir(...).with_legacy_dir(...) preserves legacy fallback and dual cleanup.
        let dual_primary_dir = dir.join("dual-primary");
        let dual_legacy_dir = dir.join("dual-legacy");
        let dual_primary_undo = dual_primary_dir.join("nvidia-undo.txt");
        let dual_legacy_undo = dual_legacy_dir.join("nvidia-undo.txt");
        fs::create_dir_all(&dual_legacy_dir).unwrap();
        let legacy_snap = "20c1221e=1\n20d690f8=default\n";
        fs::write(&dual_legacy_undo, legacy_snap).unwrap();

        let dual_prefs = UserPrefs::in_dir(&dual_primary_dir).with_legacy_dir(&dual_legacy_dir);
        let adapter_legacy = MockDrsAdapter::with_profile(&[(0x20C1_221E, 0), (0x20D6_90F8, 2)]);
        let prof_legacy = NvidiaProfile::with_prefs(adapter_legacy.clone(), &dual_prefs);
        assert_eq!(prof_legacy.status().unwrap().undo, UndoState::Available);
        assert_eq!(
            prof_legacy.apply_safe().unwrap(),
            ApplyOutcome { changed: true, undo_warning: None }
        );
        assert!(!dual_primary_undo.exists(), "preserving valid legacy snapshot must not create primary");
        assert_eq!(fs::read_to_string(&dual_legacy_undo).unwrap(), legacy_snap);

        // When both primary and legacy exist, restore uses primary and removes both.
        fs::create_dir_all(&dual_primary_dir).unwrap();
        fs::write(&dual_primary_undo, "20c1221e=default\n20d690f8=1\n").unwrap();
        assert_eq!(prof_legacy.restore().unwrap(), RestoreOutcome { undo_warning: None });
        assert_eq!(
            adapter_legacy.write_calls().last().unwrap(),
            &vec![(0x20C1_221E, 0), (0x20D6_90F8, 1)]
        );
        assert!(!dual_primary_undo.exists());
        assert!(!dual_legacy_undo.exists());
        assert_eq!(prof_legacy.status().unwrap().undo, UndoState::None);

        // 3. UserPrefs::ephemeral() ignores APPDATA and legacy snapshots, fails closed, and writes nothing.
        let appdata = dir.join("appdata");
        let appdata_primary = appdata.join("kotor-patcher-suite");
        let appdata_legacy = appdata.join("kotor-widescreen");
        let workdir = dir.join("cwd");
        fs::create_dir_all(&appdata_primary).unwrap();
        fs::create_dir_all(&appdata_legacy).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let host_snap = "20c1221e=1\n20d690f8=1\n";
        let host_corrupt = "corrupt-legacy\n";
        fs::write(appdata_primary.join("nvidia-undo.txt"), host_snap).unwrap();
        fs::write(appdata_legacy.join("nvidia-undo.txt"), host_corrupt).unwrap();

        let exe = std::env::current_exe().unwrap();
        let test_name =
            "nvidia::tests::with_prefs_wires_in_dir_legacy_ephemeral_and_unavailable_driver_undo_paths";

        let eph_out = std::process::Command::new(&exe)
            .args(["--exact", test_name])
            .env(CHILD_MODE, "ephemeral")
            .env(CHILD_LEGACY_DIR, &appdata_legacy)
            .env("APPDATA", &appdata)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            eph_out.status.success(),
            "ephemeral with_prefs child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&eph_out.stdout),
            String::from_utf8_lossy(&eph_out.stderr),
        );
        assert_eq!(fs::read_to_string(appdata_primary.join("nvidia-undo.txt")).unwrap(), host_snap);
        assert_eq!(fs::read_to_string(appdata_legacy.join("nvidia-undo.txt")).unwrap(), host_corrupt);
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0);

        // 4. Unavailable UserPrefs (all platform config env vars unset) reports UndoState::None
        // and fails closed with zero NVAPI writes.
        let unavail_out = std::process::Command::new(&exe)
            .args(["--exact", test_name])
            .env(CHILD_MODE, "unavailable")
            .env_remove("APPDATA")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("HOME")
            .current_dir(&workdir)
            .output()
            .unwrap();
        assert!(
            unavail_out.status.success(),
            "unavailable with_prefs child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&unavail_out.stdout),
            String::from_utf8_lossy(&unavail_out.stderr),
        );
        assert_eq!(fs::read_dir(&workdir).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn blanket_ref_impl_forwards_read_and_write_for_concrete_and_dyn_backends() {
        let dir = temp_dir("drs-ref-blanket");
        let prefs = UserPrefs::in_dir(&dir);
        let adapter = MockDrsAdapter::without_profile();

        // Concrete &MockDrsAdapter forwards read_profile and write_settings
        let prof_ref = NvidiaProfile::with_prefs(&adapter, &prefs);
        assert!(!prof_ref.status().unwrap().has_profile);
        assert_eq!(
            prof_ref.apply_safe().unwrap(),
            ApplyOutcome { changed: true, undo_warning: None }
        );
        assert!(prof_ref.status().unwrap().is_safe());

        // Unsized &dyn DrsBackend exercises the ?Sized bound on the blanket impl
        let dyn_backend: &dyn DrsBackend = &adapter;
        let prof_dyn = NvidiaProfile::with_prefs(dyn_backend, &prefs);
        assert_eq!(prof_dyn.restore().unwrap(), RestoreOutcome { undo_warning: None });
        assert_eq!(prof_dyn.status().unwrap().undo, UndoState::None);
        assert_eq!(adapter.write_calls().len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_safe_rejects_filenameless_undo_path_and_supports_bare_relative_filename() {
        const CHILD_ENV: &str = "KOTOR_NVIDIA_BARE_AND_EMPTY_UNDO_CHILD";

        if std::env::var_os(CHILD_ENV).is_some() {
            // 1. Filename-less primary undo path ("") must fail closed before calling NVAPI or
            //    creating any sibling .tmp file in the working directory.
            let empty_adapter = MockDrsAdapter::without_profile();
            let empty_prof = NvidiaProfile::new(empty_adapter.clone(), Some(PathBuf::from("")));
            assert!(
                empty_prof.apply_safe().is_err(),
                "filename-less primary undo path must fail closed in pre-flight"
            );
            assert!(
                empty_adapter.write_calls().is_empty(),
                "filename-less primary undo path must not mutate NVAPI"
            );
            assert_eq!(
                fs::read_dir(".").unwrap().count(),
                0,
                "filename-less primary undo path must not leave any files in CWD"
            );

            // 2. Bare relative primary undo filename ("nvidia-undo.txt") stages, commits, and
            //    restores cleanly in the current directory with zero .tmp leftovers.
            let bare_adapter = MockDrsAdapter::without_profile();
            let bare_prof =
                NvidiaProfile::new(bare_adapter.clone(), Some(PathBuf::from("nvidia-undo.txt")));
            assert_eq!(
                bare_prof.apply_safe().unwrap(),
                ApplyOutcome { changed: true, undo_warning: None }
            );
            assert_eq!(
                fs::read_to_string("nvidia-undo.txt").unwrap(),
                "20c1221e=default\n20d690f8=default\n"
            );
            assert!(list_tmp_files(Path::new(".")).is_empty());

            assert_eq!(bare_prof.restore().unwrap(), RestoreOutcome { undo_warning: None });
            assert_eq!(fs::read_dir(".").unwrap().count(), 0);
            return;
        }

        let dir = temp_dir("bare-and-empty-undo");
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "nvidia::tests::apply_safe_rejects_filenameless_undo_path_and_supports_bare_relative_filename",
            ])
            .env(CHILD_ENV, "1")
            .current_dir(&dir)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert!(
            output.status.success(),
            "isolated bare/empty undo child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
