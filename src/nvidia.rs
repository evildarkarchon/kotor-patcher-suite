//! NVIDIA driver settings for `swkotor.exe` via NVAPI DRS (`nvapi64.dll` / `nvapi.dll`).

pub const THREADED_OPTIMIZATION: u32 = 0x20C1_221E;
pub const PRESENT_METHOD: u32 = 0x20D6_90F8;
pub const SAFE_VALUES: [(u32, u32); 2] = [(THREADED_OPTIMIZATION, 2), (PRESENT_METHOD, 0)];
pub const DEFAULT_VALUES: [(u32, u32); 2] = [(THREADED_OPTIMIZATION, 0), (PRESENT_METHOD, 2)];

#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub has_profile: bool,
    pub threaded: Option<u32>,
    pub present: Option<u32>,
}

impl Status {
    pub fn is_safe(&self) -> bool {
        self.threaded == Some(2) && self.present == Some(0)
    }
}

pub fn describe(id: u32, value: Option<u32>) -> String {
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

pub fn read_status() -> Result<Status, String> {
    imp::read_status()
}

pub fn make_safe() -> Result<String, String> {
    let before = imp::read_status()?;
    let undo = format!(
        "{:08x}={}\n{:08x}={}\n",
        THREADED_OPTIMIZATION,
        before.threaded.map_or("default".to_string(), |v| v.to_string()),
        PRESENT_METHOD,
        before.present.map_or("default".to_string(), |v| v.to_string())
    );
    if !crate::prefs::has_nvidia_undo() {
        crate::prefs::save_nvidia_undo(&undo)?;
    }
    imp::write_values(&SAFE_VALUES)?;
    Ok("NVIDIA profile updated: Threaded optimization = Off, OpenGL present = Prefer native for swkotor.exe.".into())
}

pub fn put_back() -> Result<String, String> {
    let text = crate::prefs::load_nvidia_undo().ok_or("No saved previous NVIDIA settings to restore.")?;
    let mut values = Vec::new();
    for line in text.lines() {
        let Some((id, v)) = line.split_once('=') else { continue };
        let id = u32::from_str_radix(id.trim(), 16).map_err(|_| "Saved NVIDIA undo data is invalid.")?;
        let value = match v.trim() {
            "default" => DEFAULT_VALUES.iter().find(|(d, _)| *d == id).map(|(_, v)| *v).unwrap_or(0),
            n => n.parse().map_err(|_| "Saved NVIDIA undo data is invalid.")?,
        };
        values.push((id, value));
    }
    imp::write_values(&values)?;
    crate::prefs::clear_nvidia_undo();
    Ok("Restored previous NVIDIA driver settings for swkotor.exe.".into())
}

#[cfg(windows)]
mod imp {
    use super::Status;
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

    pub fn read_status() -> Result<Status, String> {
        let s = Session::open()?;
        match s.find_profile()? {
            None => Ok(Status { has_profile: false, threaded: None, present: None }),
            Some(p) => Ok(Status {
                has_profile: true,
                threaded: s.get(p, super::THREADED_OPTIMIZATION)?,
                present: s.get(p, super::PRESENT_METHOD)?,
            }),
        }
    }

    pub fn write_values(values: &[(u32, u32)]) -> Result<(), String> {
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
        for (id, value) in values {
            let now = s.get(profile, *id)?;
            if now != Some(*value) {
                return Err(format!(
                    "Driver saved setting {id:08X} as {} instead of {}.",
                    now.map_or("unset".into(), |v| v.to_string()),
                    value
                ));
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Status;
    pub fn read_status() -> Result<Status, String> {
        Err("NVIDIA driver settings are only available on Windows.".into())
    }
    pub fn write_values(_: &[(u32, u32)]) -> Result<(), String> {
        Err("NVIDIA driver settings are only available on Windows.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_values() {
        assert!(describe(THREADED_OPTIMIZATION, Some(2)).contains("Off"));
        assert!(describe(PRESENT_METHOD, None).contains("default"));
        assert!(Status { has_profile: true, threaded: Some(2), present: Some(0) }.is_safe());
    }
}
