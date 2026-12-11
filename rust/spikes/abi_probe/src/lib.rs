//! Signature/layout probe, not a plugin implementation: initialization rejects loading.
use std::ffi::c_void;
use std::mem::{align_of, offset_of, size_of};

#[cfg(not(all(target_os = "windows", target_env = "msvc", target_arch = "x86_64")))]
compile_error!("The current IDE ABI probe requires x86_64-pc-windows-msvc");

#[repr(C)]
pub struct Data {
    pub type_: i32,
    pub id: i32,
    pub v: [*mut c_void; 31],
}

pub type FunSet = unsafe extern "C" fn(*mut Data) -> i32;

const _: () = {
    assert!(size_of::<Data>() == 256);
    assert!(align_of::<Data>() == 8);
    assert!(offset_of!(Data, type_) == 0);
    assert!(offset_of!(Data, id) == 4);
    assert!(offset_of!(Data, v) == 8);
    assert!(size_of::<FunSet>() == 8);
    assert!(size_of::<*mut c_void>() == 8);
};

#[unsafe(no_mangle)]
pub extern "C" fn OnInitPlug(_: *mut c_void, _: *mut c_void, _: i32, _: i32) -> i32 {
    0 // BOOL FALSE: this probe must never impersonate a working plugin.
}

#[unsafe(no_mangle)]
pub extern "C" fn OnPlugInit(_: *mut c_void, _: *mut c_void, _: i32, _: i32) -> i32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn OnExitPlug() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn OnPlugExit() -> i32 {
    1
}

/// # Safety
/// `data` is a writable C Data and `callback` obeys the FunSet contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn abi_probe_roundtrip(callback: FunSet, data: *mut Data) -> i32 {
    let data = unsafe { &mut *data };
    if data.type_ != 6 || data.id != 1101 || data.v[0] as usize != 0x1234 {
        return -1;
    }
    data.id = 1001;
    unsafe { callback(data) }
}

#[cfg(feature = "xcgui-link")]
unsafe extern "system" {
    fn XWnd_GetHWND(window: *mut c_void) -> *mut c_void;
}

// Retain a real import, without calling a GUI API on an invented handle.
#[cfg(feature = "xcgui-link")]
#[unsafe(no_mangle)]
pub extern "C" fn abi_probe_xcgui_address() -> *const c_void {
    XWnd_GetHWND as *const c_void
}
