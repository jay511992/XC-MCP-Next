//! Audited boundary for the measured IDE `funSet` ABI and Windows UI handles.
//!
//! Host pointers never escape this crate as callable Rust values. Every raw
//! dereference and host call is isolated in `abi`; callers receive safe errors.

#![deny(unsafe_op_in_unsafe_fn)]

use std::ptr::NonNull;
use std::sync::Arc;
use xcmcp_core::{Cancellation, ErrorKind, ToolContext, ToolError};

pub const EVENT_CREATE_VIEW: i32 = 11;
pub const PANE_FILEVIEW: i32 = 1001;
pub const PANE_OUTPUT_DEBUG: i32 = 1012;
pub const PANE_OUTPUT_DEBUG_EDIT: i32 = 1101;
pub const PANE_ID_MIN: i32 = 1000;
pub const PANE_ID_MAX: i32 = 1101;
pub const SET_BIND_EVENT: i32 = 1;
pub const SET_DEBUG_ADDSTRING: i32 = 2;
pub const SET_GET_HELE: i32 = 6;
pub const SET_GET_PROJECT: i32 = 8;

/// Measured x64 host payload: two 32-bit fields followed by 31 pointer slots.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Data {
    pub r#type: i32,
    pub id: i32,
    pub v: [*mut core::ffi::c_void; 31],
}

impl Data {
    pub const fn zeroed(r#type: i32, id: i32) -> Self {
        Self {
            r#type,
            id,
            v: [core::ptr::null_mut(); 31],
        }
    }

    pub fn get(&self, index: usize) -> Option<*mut core::ffi::c_void> {
        self.v.get(index).copied()
    }

    pub fn put(&mut self, index: usize, value: *mut core::ffi::c_void) -> bool {
        if let Some(slot) = self.v.get_mut(index) {
            *slot = value;
            true
        } else {
            false
        }
    }
}

/// The host invokes the function with a pointer to a writable `Data` payload.
pub type FunSet = unsafe extern "system" fn(*mut Data) -> i32;

#[derive(Clone, Copy)]
pub struct HostElement(*mut core::ffi::c_void);

impl HostElement {
    /// Reports whether the host returned a null XCGUI element handle.
    pub fn is_null(self) -> bool {
        self.0.is_null()
    }
}

#[derive(Clone, Copy)]
pub struct MainWindow(*mut core::ffi::c_void);

impl MainWindow {
    /// Reports whether the ownership-checked HWND is null.
    pub fn is_null(self) -> bool {
        self.0.is_null()
    }
}

pub struct HostHandles {
    fun_set: FunSet,
    main_frame: *mut core::ffi::c_void,
    version: i32,
    call_lock: std::sync::Mutex<()>,
    active: std::sync::atomic::AtomicBool,
}

// The IDE function and XCGUI handle are process-global host capabilities.
// Safe methods serialize access and never transfer them between processes.
unsafe impl Send for HostHandles {}
unsafe impl Sync for HostHandles {}

impl HostHandles {
    /// # Safety
    /// `fun_set` and `main_frame` must be the live values supplied by the IDE;
    /// they remain valid only until plugin shutdown begins.
    pub unsafe fn from_init(
        fun_set: *mut core::ffi::c_void,
        main_frame: *mut core::ffi::c_void,
        version: i32,
    ) -> Result<Self, ToolError> {
        if fun_set.is_null() || main_frame.is_null() {
            return Err(host_unavailable("IDE supplied a null host handle"));
        }
        // SAFETY: The ABI contract identifies this opaque argument as the IDE's
        // function pointer; callers may only provide the raw init argument.
        let fun_set = unsafe { core::mem::transmute::<*mut core::ffi::c_void, FunSet>(fun_set) };
        Ok(Self {
            fun_set,
            main_frame,
            version,
            call_lock: std::sync::Mutex::new(()),
            active: std::sync::atomic::AtomicBool::new(true),
        })
    }

    pub fn version(&self) -> i32 {
        self.version
    }

    fn call_pane(&self, pane_id: i32) -> Result<*mut core::ffi::c_void, ToolError> {
        if !(PANE_ID_MIN..=PANE_ID_MAX).contains(&pane_id) {
            return Err(ToolError::new(
                ErrorKind::InvalidInput,
                "pane id is outside the measured range",
                xcmcp_core::RetrySafety::NotRetryable,
            ));
        }
        let _guard = self
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !self.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        let mut data = Data::zeroed(SET_GET_HELE, pane_id);
        // SAFETY: type 6/getHELE is measured, and the stack payload has the
        // measured repr(C) layout. The host writes only the opaque output slot.
        unsafe { (self.fun_set)(&mut data) };
        Ok(data.v[0])
    }

    fn main_window(&self) -> Result<*mut core::ffi::c_void, ToolError> {
        let _guard = self
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !self.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        #[cfg(windows)]
        {
            abi::main_window(self.main_frame)
        }
        #[cfg(not(windows))]
        {
            let _ = self.main_frame;
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }

    pub fn invalidate(&self) {
        if let Ok(_guard) = self.call_lock.lock() {
            self.active
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Safe surface for transport and tool crates. UI work is explicitly marshalled
/// through `dispatch_ui`; implementations must not run it on the caller thread
/// unless that thread is the IDE UI thread.
pub trait HostContext: Send + Sync {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;
    fn pane_handle(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError>;
    fn log(&self, message: &str) -> Result<(), ToolError>;
    fn main_window(&self, context: &ToolContext<'_>) -> Result<MainWindow, ToolError>;
}

/// A context without the IDE UI dispatcher cannot safely perform UI work.
/// Composition must supply the actual IDE dispatcher before UI tools are enabled.
pub struct HostContextHandle {
    handles: HostHandles,
    dispatcher: Option<Arc<dyn UiDispatcher>>,
}

pub trait UiDispatcher: Send + Sync {
    /// Queue work onto the IDE UI thread; if invoked from that thread, run it
    /// inline. Never block the UI thread on a queued operation that needs it.
    /// Stop queued work on cancellation and return host-unavailable on unload.
    fn dispatch(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        cancellation: &Cancellation,
    ) -> Result<(), ToolError>;
}

impl HostContextHandle {
    pub fn new(handles: HostHandles, dispatcher: Option<Arc<dyn UiDispatcher>>) -> Self {
        Self {
            handles,
            dispatcher,
        }
    }

    pub fn invalidate(&self) {
        self.handles.invalidate();
    }
}

impl HostContext for HostContextHandle {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        dispatcher.dispatch(operation, context.cancellation)?;
        context.check()
    }
    fn pane_handle(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError> {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        let mut result = None;
        let mut operation = || {
            result = NonNull::new(self.handles.call_pane(pane_id)?)
                .map(|pointer| HostElement(pointer.as_ptr()));
            Ok(())
        };
        dispatcher.dispatch(&mut operation, context.cancellation)?;
        context.check()?;
        Ok(result)
    }
    fn log(&self, message: &str) -> Result<(), ToolError> {
        #[cfg(windows)]
        {
            let dispatcher = self
                .dispatcher
                .as_ref()
                .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
            let cancellation = Cancellation::default();
            let mut operation = || abi::log(&self.handles, message);
            dispatcher.dispatch(&mut operation, &cancellation)
        }
        #[cfg(not(windows))]
        {
            let _ = message;
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }
    fn main_window(&self, context: &ToolContext<'_>) -> Result<MainWindow, ToolError> {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        let mut result = None;
        let mut operation = || {
            result = Some(MainWindow(self.handles.main_window()?));
            Ok(())
        };
        dispatcher.dispatch(&mut operation, context.cancellation)?;
        context.check()?;
        result.ok_or_else(|| host_unavailable("IDE UI dispatcher completed without a result"))
    }
}

fn host_unavailable(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        xcmcp_core::RetrySafety::SafeToRetry,
    )
}

/// All Windows FFI, raw handle conversion and pointer interpretation lives here.
#[cfg(windows)]
mod abi {
    use super::*;
    use std::ffi::c_void;

    #[link(name = "XCGUI")]
    unsafe extern "system" {
        fn XWnd_GetHWND(window: *mut c_void) -> *mut c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindow(hwnd: *mut c_void) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    pub(super) fn main_window(main_frame: *mut c_void) -> Result<*mut c_void, ToolError> {
        // SAFETY: The frame is the live XCGUI handle captured at initialization.
        let hwnd = unsafe { XWnd_GetHWND(main_frame) };
        let mut pid = 0;
        // SAFETY: Win32 functions validate the HWND and write one u32 PID.
        let valid = !hwnd.is_null()
            && unsafe { IsWindow(hwnd) } != 0
            && unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } != 0
            && pid == unsafe { GetCurrentProcessId() };
        if valid {
            Ok(hwnd)
        } else {
            Err(host_unavailable(
                "IDE main window is invalid or belongs to another process",
            ))
        }
    }

    pub(super) fn log(handles: &HostHandles, message: &str) -> Result<(), ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        let wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let mut data = Data::zeroed(2, 0);
        data.v[0] = wide.as_ptr() as *mut c_void;
        // SAFETY: The UTF-16 buffer and Data live for the synchronous call; type
        // 2 is the measured debug_addString ABI branch.
        unsafe { (handles.fun_set)(&mut data) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn measured_x64_data_layout() {
        if size_of::<usize>() == 8 {
            let data = Data::zeroed(0, 0);
            let base = &data as *const Data as usize;
            assert_eq!(core::ptr::addr_of!(data.r#type) as usize - base, 0);
            assert_eq!(core::ptr::addr_of!(data.id) as usize - base, 4);
            assert_eq!(core::ptr::addr_of!(data.v) as usize - base, 8);
            assert_eq!(align_of::<Data>(), 8);
            assert_eq!(size_of::<Data>(), 256);
        }
    }

    #[test]
    fn slots_are_bounds_checked_and_initialized_null() {
        let mut data = Data::zeroed(6, PANE_OUTPUT_DEBUG_EDIT);
        assert!(data.v.iter().all(|value| value.is_null()));
        assert!(data.put(30, 1usize as *mut _));
        assert_eq!(data.get(30), Some(1usize as *mut _));
        assert!(!data.put(31, core::ptr::null_mut()));
        assert_eq!(data.get(31), None);
    }
}
