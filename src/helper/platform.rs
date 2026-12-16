#![allow(dead_code)]

use std::env;

pub fn is_windows() -> bool
{
    env::consts::OS == "windows"
}

pub fn is_linux() -> bool
{
    env::consts::OS == "linux"
}

// a windows build running under Wine / Proton (Linux, Steam Deck): its ntdll has wine_get_version
#[cfg(windows)]
pub fn is_wine() -> bool
{
    unsafe extern "system"
    {
        fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
        fn GetProcAddress(module: *mut std::ffi::c_void, name: *const u8) -> *mut std::ffi::c_void;
    }
    let ntdll: Vec<u16> = "ntdll.dll".encode_utf16().chain([0]).collect();
    let module = unsafe { GetModuleHandleW(ntdll.as_ptr()) };
    !module.is_null() && !unsafe { GetProcAddress(module, c"wine_get_version".as_ptr().cast()) }.is_null()
}

#[cfg(not(windows))]
pub fn is_wine() -> bool
{
    false
}

pub fn is_mac() -> bool
{
    env::consts::OS == "macos"
}

pub fn is_ios() -> bool
{
    env::consts::OS == "ios"
}
pub fn is_android() -> bool
{
    env::consts::OS == "android"
}

pub fn is_web() -> bool
{
    cfg!(target_arch = "wasm32")
}