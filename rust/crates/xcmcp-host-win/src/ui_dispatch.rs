//! Synchronous, bounded marshalling to the IDE's existing UI message loop.
//!
//! The window is created on the initialization/UI thread only after checking
//! the IDE HWND's owner. A queued callback borrows its caller's stack, so its
//! pointer is erased only while the caller remains blocked: queued cancellation
//! removes it before return, and a callback that has started must finish before
//! dispatch returns. The callback type is `Send`, which makes the temporary
//! cross-thread access sound.
//!
//! Shutdown is deliberately owner-thread-only. `DestroyWindow` synchronously
//! invokes the window procedure on that same thread, so a successful shutdown
//! returns only after the dispatcher WndProc and its `DefWindowProcW` call have
//! unwound. An off-thread shutdown is rejected before it changes dispatcher
//! state; callers must arrange shutdown on the owner thread and keep the DLL
//! loaded until that call returns successfully.

use crate::{host_unavailable, HostHandles, UiDispatcher};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use xcmcp_core::{Cancellation, ErrorKind, RetrySafety, ToolContext, ToolError};

const MAX_PENDING: usize = 32;

type SendOperation = dyn FnMut() -> Result<(), ToolError> + Send + 'static;

/// Installs the host-win dispatcher from the thread that received the IDE's
/// plugin initialization callback.
pub struct UiThreadDispatcher;

impl UiThreadDispatcher {
    /// Creates a message-only window on the initialization thread and returns
    /// the dispatcher to install in `HostContextHandle` plus its lifecycle
    /// handle. The caller must explicitly shut down the lifecycle handle before
    /// unloading the plugin.
    pub fn install(
        host: &HostHandles,
    ) -> Result<(Arc<dyn UiDispatcher>, UiDispatcherShutdown), ToolError> {
        #[cfg(windows)]
        {
            let current_thread = current_thread_id();
            if current_thread != host.init_thread_id {
                return Err(host_unavailable(
                    "UI dispatcher must be installed on the plugin initialization thread",
                ));
            }
            let main_hwnd = host.main_window()?;
            install_on_hwnd(main_hwnd, host.init_thread_id)
        }
        #[cfg(not(windows))]
        {
            let _ = host;
            Err(host_unavailable(
                "Windows IDE UI dispatcher is unavailable on this platform",
            ))
        }
    }

    /// Installs the production dispatcher against a harness-owned HWND.
    ///
    /// This entrypoint exists only in the isolated loaded-DLL test build; the
    /// ordinary plugin still obtains its HWND from the measured XCGUI adapter.
    #[cfg(xcmcp_loader_harness)]
    pub fn install_for_loader_harness(
        main_hwnd: *mut std::ffi::c_void,
    ) -> Result<(Arc<dyn UiDispatcher>, UiDispatcherShutdown), ToolError> {
        install_on_hwnd(main_hwnd, current_thread_id())
    }
}

/// Explicit lifecycle owner for the UI dispatcher. Shut it down on the owning
/// UI thread before invalidating host handles or unloading the plugin DLL.
#[derive(Clone)]
pub struct UiDispatcherShutdown {
    inner: Arc<DispatcherInner>,
}

impl UiDispatcherShutdown {
    /// Rejects new work and cancels queued callers on the owner thread. Call
    /// this before stopping services that might still submit UI work; call
    /// `destroy` only after those services and callbacks have quiesced.
    pub fn quiesce(&self) -> Result<(), ToolError> {
        #[cfg(windows)]
        {
            quiesce_inner(&self.inner)
        }
        #[cfg(not(windows))]
        {
            Err(host_unavailable(
                "Windows IDE UI dispatcher is unavailable on this platform",
            ))
        }
    }

    /// Destroys the message-only window synchronously on its owner thread,
    /// after `quiesce` has succeeded and all active callbacks have unwound.
    /// It rejects off-thread callers without changing state. Keep the DLL
    /// loaded until this returns `Ok(())`.
    pub fn destroy(&self) -> Result<(), ToolError> {
        #[cfg(windows)]
        {
            destroy_inner(&self.inner)
        }
        #[cfg(not(windows))]
        {
            Err(host_unavailable(
                "Windows IDE UI dispatcher is unavailable on this platform",
            ))
        }
    }

    /// Quiesces and synchronously destroys the dispatcher. Runtime owners with
    /// dependent services should use the two phases separately.
    pub fn shutdown(&self) -> Result<(), ToolError> {
        self.quiesce()?;
        self.destroy()
    }

    /// Reports whether the loader harness's owned dispatcher window is still
    /// present. This is absent from production artifacts.
    #[cfg(all(xcmcp_loader_harness, windows))]
    pub fn is_window_alive_for_loader_harness(&self) -> bool {
        win32::is_window_alive(&self.inner)
    }
}

struct DispatcherInner {
    window: std::sync::atomic::AtomicPtr<std::ffi::c_void>,
    ui_thread_id: u32,
    state: Mutex<DispatcherState>,
    #[cfg(windows)]
    class_registered: std::sync::atomic::AtomicBool,
    #[cfg(windows)]
    user_data_owned: std::sync::atomic::AtomicBool,
}

struct DispatcherState {
    shutting_down: bool,
    next_id: usize,
    pending: HashMap<usize, Arc<DispatchRequest>>,
    running: usize,
}

struct DispatchRequest {
    state: Mutex<RequestState>,
    changed: Condvar,
}

enum RequestState {
    Queued(PendingOperation),
    Running,
    Complete(Result<(), ToolError>),
    Cancelled(ToolError),
}

struct PendingOperation {
    operation: NonNull<SendOperation>,
    cancellation: NonNull<Cancellation>,
    deadline: Option<std::time::Instant>,
}

// The queued pointers are only dereferenced while the caller is blocked. The
// callback is read only after the request is removed from the queue and marked
// Running under the same mutex used by cancellation. The cancellation token is
// read before that transition to prevent already-cancelled/expired work from
// starting. `SendOperation` proves the callback may be accessed on the UI
// thread; both raw lifetimes are manually extended only across this wait.
unsafe impl Send for RequestState {}

impl DispatcherInner {
    fn new(ui_thread_id: u32) -> Self {
        Self {
            window: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            ui_thread_id,
            state: Mutex::new(DispatcherState {
                shutting_down: false,
                next_id: 0,
                pending: HashMap::new(),
                running: 0,
            }),
            #[cfg(windows)]
            class_registered: std::sync::atomic::AtomicBool::new(false),
            #[cfg(windows)]
            user_data_owned: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn run_inline(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| host_unavailable("IDE UI dispatcher state is unavailable"))?;
            if state.shutting_down {
                return Err(host_unavailable("IDE UI dispatcher is shutting down"));
            }
            state.running += 1;
        }

        let result = invoke_operation(operation);
        self.finish_running();
        context.check().and(result)
    }

    fn finish_running(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.running = state.running.saturating_sub(1);
        }
    }

    fn allocate_id(state: &mut DispatcherState) -> usize {
        loop {
            state.next_id = state.next_id.wrapping_add(1);
            if state.next_id != 0 && !state.pending.contains_key(&state.next_id) {
                return state.next_id;
            }
        }
    }

    fn cancel_queued(&self, id: usize, request: &Arc<DispatchRequest>, error: ToolError) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let Some(queued) = state.pending.get(&id) else {
            return false;
        };
        if !Arc::ptr_eq(queued, request) {
            return false;
        }
        let Ok(mut request_state) = request.state.lock() else {
            return false;
        };
        if !matches!(*request_state, RequestState::Queued(_)) {
            return false;
        }
        state.pending.remove(&id);
        *request_state = RequestState::Cancelled(error);
        request.changed.notify_all();
        true
    }

    #[cfg(windows)]
    fn begin_request(&self, id: usize) -> Option<(Arc<DispatchRequest>, NonNull<SendOperation>)> {
        let mut state = self.state.lock().ok()?;
        if state.shutting_down {
            return None;
        }
        let request = state.pending.remove(&id)?;
        let mut request_state = request.state.lock().ok()?;
        let RequestState::Queued(pending) = &*request_state else {
            return None;
        };
        // SAFETY: The dispatching caller remains blocked while its request is
        // queued; cancellation cannot remove the request while this lock is
        // held. The token is an immutable reference valid for the same call.
        if let Some(error) =
            unsafe { queued_context_error_for(pending.cancellation.as_ref(), pending.deadline) }
        {
            *request_state = RequestState::Cancelled(error);
            request.changed.notify_all();
            return None;
        }
        let operation = pending.operation;
        *request_state = RequestState::Running;
        state.running += 1;
        drop(request_state);
        Some((request, operation))
    }

    #[cfg(windows)]
    fn finish_request(&self, request: &DispatchRequest, result: Result<(), ToolError>) {
        let Ok(_state) = self.state.lock() else {
            return;
        };
        let Ok(mut request_state) = request.state.lock() else {
            return;
        };
        *request_state = RequestState::Complete(result);
        request.changed.notify_all();
    }

    #[cfg(windows)]
    fn dispatch_queued(
        &self,
        operation: &mut (dyn FnMut() -> Result<(), ToolError> + Send),
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;

        // SAFETY: The caller blocks below until this request is either removed
        // while still queued or marked complete after its callback returns.
        // The `Send` bound allows access on the UI thread. Cancellation and
        // shutdown share `DispatcherState`'s lock with dequeue, so neither can
        // return while the pointer may still be dereferenced.
        let borrowed: *mut (dyn FnMut() -> Result<(), ToolError> + Send + '_) = operation;
        let operation: *mut SendOperation = unsafe { std::mem::transmute(borrowed) };
        // SAFETY: A valid mutable reference was just converted to a non-null
        // pointer; the request owns no independent lifetime beyond this call.
        let operation = unsafe { NonNull::new_unchecked(operation) };
        let pending = PendingOperation {
            operation,
            cancellation: NonNull::from(context.cancellation),
            deadline: context.deadline,
        };
        let request = Arc::new(DispatchRequest {
            state: Mutex::new(RequestState::Queued(pending)),
            changed: Condvar::new(),
        });
        let (id, posted) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| host_unavailable("IDE UI dispatcher state is unavailable"))?;
            if state.shutting_down {
                return Err(host_unavailable("IDE UI dispatcher is shutting down"));
            }
            if state.pending.len() >= MAX_PENDING {
                return Err(host_unavailable("IDE UI dispatcher queue is full"));
            }
            let id = Self::allocate_id(&mut state);
            state.pending.insert(id, Arc::clone(&request));
            let window = self.window.load(std::sync::atomic::Ordering::Acquire);
            // SAFETY: The state lock prevents shutdown from closing or
            // destroying the owned window before this queued message is posted.
            let posted = !window.is_null()
                && unsafe { win32::PostMessageW(window, WM_UI_DISPATCH, id, 0) } != 0;
            if !posted {
                state.pending.remove(&id);
                if let Ok(mut request_state) = request.state.lock() {
                    *request_state = RequestState::Cancelled(host_unavailable(
                        "IDE UI dispatcher could not post the request",
                    ));
                    request.changed.notify_all();
                }
            }
            (id, posted)
        };
        if !posted {
            return Err(host_unavailable(
                "IDE UI dispatcher could not post the request",
            ));
        }

        loop {
            if let Some(error) = queued_context_error(context) {
                if self.cancel_queued(id, &request, error.clone()) {
                    return Err(error);
                }
            }

            let mut state = request
                .state
                .lock()
                .map_err(|_| host_unavailable("IDE UI request state is unavailable"))?;
            match &*state {
                RequestState::Complete(result) => {
                    let result = result.clone();
                    drop(state);
                    return context.check().and(result);
                }
                RequestState::Cancelled(error) => return Err(error.clone()),
                RequestState::Queued(_) | RequestState::Running => {
                    let wait = wait_duration(context);
                    let waited = request.changed.wait_timeout(state, wait);
                    match waited {
                        Ok((next, _)) => state = next,
                        Err(_) => {
                            return Err(host_unavailable("IDE UI request state is unavailable"))
                        }
                    }
                    drop(state);
                }
            }
        }
    }
}

impl UiDispatcher for DispatcherInner {
    fn dispatch(
        &self,
        operation: &mut (dyn FnMut() -> Result<(), ToolError> + Send),
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        if current_thread_id() == self.ui_thread_id {
            self.run_inline(operation, context)
        } else {
            #[cfg(windows)]
            {
                self.dispatch_queued(operation, context)
            }
            #[cfg(not(windows))]
            {
                let _ = operation;
                Err(host_unavailable(
                    "Windows IDE UI dispatcher is unavailable on this platform",
                ))
            }
        }
    }

    fn dispatch_local(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        if current_thread_id() != self.ui_thread_id {
            return Err(host_unavailable(
                "a non-Send UI operation cannot be marshalled from a worker thread",
            ));
        }
        self.run_inline(operation, context)
    }
}

fn invoke_operation(operation: &mut dyn FnMut() -> Result<(), ToolError>) -> Result<(), ToolError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)).unwrap_or_else(|_| {
        Err(ToolError::new(
            ErrorKind::OperationFailed,
            "IDE UI operation panicked",
            RetrySafety::OutcomeUnknown,
        ))
    })
}

fn queued_context_error(context: &ToolContext<'_>) -> Option<ToolError> {
    queued_context_error_for(context.cancellation, context.deadline)
}

fn queued_context_error_for(
    cancellation: &Cancellation,
    deadline: Option<std::time::Instant>,
) -> Option<ToolError> {
    if cancellation.is_cancelled() {
        Some(ToolError::new(
            ErrorKind::Cancelled,
            "operation cancelled before IDE UI work began",
            RetrySafety::SafeToRetry,
        ))
    } else if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
        Some(ToolError::new(
            ErrorKind::TimedOut,
            "deadline expired before IDE UI work began",
            RetrySafety::SafeToRetry,
        ))
    } else {
        None
    }
}

fn wait_duration(context: &ToolContext<'_>) -> std::time::Duration {
    const POLL: std::time::Duration = std::time::Duration::from_millis(10);
    context
        .deadline
        .map(|deadline| {
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(POLL)
        })
        .filter(|duration| !duration.is_zero())
        .unwrap_or(POLL)
}

fn install_on_hwnd(
    main_hwnd: *mut std::ffi::c_void,
    ui_thread_id: u32,
) -> Result<(Arc<dyn UiDispatcher>, UiDispatcherShutdown), ToolError> {
    #[cfg(windows)]
    {
        if current_thread_id() != ui_thread_id {
            return Err(host_unavailable(
                "UI dispatcher must be installed from the IDE window's owner thread",
            ));
        }
        let inner = Arc::new(DispatcherInner::new(ui_thread_id));
        let window = win32::create_message_window(&inner, main_hwnd)?;
        inner
            .window
            .store(window, std::sync::atomic::Ordering::Release);
        let dispatcher: Arc<dyn UiDispatcher> = inner.clone();
        let shutdown = UiDispatcherShutdown { inner };
        Ok((dispatcher, shutdown))
    }
    #[cfg(not(windows))]
    {
        let _ = (main_hwnd, ui_thread_id);
        Err(host_unavailable(
            "Windows IDE UI dispatcher is unavailable on this platform",
        ))
    }
}

#[cfg(windows)]
fn ensure_owner_thread(inner: &DispatcherInner) -> Result<(), ToolError> {
    if current_thread_id() != inner.ui_thread_id {
        return Err(host_unavailable(
            "IDE UI dispatcher shutdown must run on its owning UI thread",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn quiesce_inner(inner: &Arc<DispatcherInner>) -> Result<(), ToolError> {
    ensure_owner_thread(inner)?;
    {
        let mut state = inner
            .state
            .lock()
            .map_err(|_| host_unavailable("IDE UI dispatcher state is unavailable"))?;
        state.shutting_down = true;
        for (_, request) in state.pending.drain() {
            if let Ok(mut request_state) = request.state.lock() {
                *request_state =
                    RequestState::Cancelled(host_unavailable("IDE UI dispatcher is shutting down"));
                request.changed.notify_all();
            }
        }
        if state.running != 0 {
            return Err(host_unavailable(
                "UI dispatcher shutdown must finish after the active callback unwinds",
            ));
        }
    }

    Ok(())
}

#[cfg(windows)]
fn destroy_inner(inner: &Arc<DispatcherInner>) -> Result<(), ToolError> {
    ensure_owner_thread(inner)?;
    {
        let state = inner
            .state
            .lock()
            .map_err(|_| host_unavailable("IDE UI dispatcher state is unavailable"))?;
        if !state.shutting_down {
            return Err(host_unavailable(
                "IDE UI dispatcher must be quiesced before its window is destroyed",
            ));
        }
        if state.running != 0 {
            return Err(host_unavailable(
                "IDE UI dispatcher window cannot be destroyed while a callback is active",
            ));
        }
    }

    let window = inner.window.load(std::sync::atomic::Ordering::Acquire);
    if window.is_null() {
        return Ok(());
    }
    // SAFETY: The caller is the owning UI thread. `DestroyWindow` synchronously
    // dispatches WM_NCDESTROY here and does not return until this window's
    // WndProc has returned, including its final DefWindowProcW call.
    if unsafe { win32::DestroyWindow(window) } == 0 {
        return Err(host_unavailable(
            "IDE UI dispatcher window could not be destroyed",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn current_thread_id() -> u32 {
    // SAFETY: This Win32 query has no pointer arguments or side effects.
    unsafe { win32::GetCurrentThreadId() }
}

#[cfg(not(windows))]
pub(crate) fn current_thread_id() -> u32 {
    0
}

#[cfg(all(test, windows))]
pub(crate) fn install_for_test(
    main_hwnd: *mut std::ffi::c_void,
) -> Result<(Arc<dyn UiDispatcher>, UiDispatcherShutdown), ToolError> {
    install_on_hwnd(main_hwnd, current_thread_id())
}

#[cfg(windows)]
const WM_UI_DISPATCH: u32 = 0x8000 + 0x4D45;

#[cfg(windows)]
mod win32 {
    use super::*;
    use core::ffi::c_void;
    use std::sync::OnceLock;

    const HWND_MESSAGE: *mut c_void = -3isize as *mut c_void;
    const GWLP_USERDATA: i32 = -21;
    const WM_NCCREATE: u32 = 0x0081;
    const WM_NCDESTROY: u32 = 0x0082;
    const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
    const CLASS_NAME: &[u16] = &[
        88, 67, 77, 67, 80, 45, 72, 111, 115, 116, 87, 105, 110, 46, 85, 105, 68, 105, 115, 112,
        97, 116, 99, 104, 101, 114, 0,
    ];

    type WindowProc = unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize;

    #[cfg(test)]
    std::thread_local! {
        static WINDOW_PROC_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[cfg(test)]
    struct WindowProcDepthGuard;

    #[cfg(test)]
    impl WindowProcDepthGuard {
        fn enter() -> Self {
            WINDOW_PROC_DEPTH.with(|depth| depth.set(depth.get() + 1));
            Self
        }
    }

    #[cfg(test)]
    impl Drop for WindowProcDepthGuard {
        fn drop(&mut self) {
            WINDOW_PROC_DEPTH.with(|depth| depth.set(depth.get() - 1));
        }
    }

    #[cfg(test)]
    pub(super) fn window_proc_depth() -> usize {
        WINDOW_PROC_DEPTH.with(std::cell::Cell::get)
    }

    #[cfg(xcmcp_loader_harness)]
    pub(super) fn is_window_alive(inner: &DispatcherInner) -> bool {
        let window = inner.window.load(std::sync::atomic::Ordering::Acquire);
        !window.is_null() && unsafe { IsWindow(window) } != 0
    }

    #[repr(C)]
    struct WindowClassW {
        style: u32,
        window_proc: Option<WindowProc>,
        class_extra: i32,
        window_extra: i32,
        instance: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu_name: *const u16,
        class_name: *const u16,
    }

    #[repr(C)]
    struct CreateStructW {
        create_params: *mut c_void,
        instance: *mut c_void,
        menu: *mut c_void,
        parent: *mut c_void,
        height: i32,
        width: i32,
        y: i32,
        x: i32,
        style: i32,
        name: *const u16,
        class: *const u16,
        extended_style: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(window: *mut c_void) -> i32;
        fn GetWindowThreadProcessId(window: *mut c_void, process_id: *mut u32) -> u32;
        fn RegisterClassW(window_class: *const WindowClassW) -> u16;
        fn UnregisterClassW(class_name: *const u16, instance: *mut c_void) -> i32;
        fn CreateWindowExW(
            extended_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            parameter: *mut c_void,
        ) -> *mut c_void;
        pub(super) fn DestroyWindow(window: *mut c_void) -> i32;
        fn DefWindowProcW(window: *mut c_void, message: u32, wparam: usize, lparam: isize)
            -> isize;
        fn SetWindowLongPtrW(window: *mut c_void, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(window: *mut c_void, index: i32) -> isize;
        pub(super) fn PostMessageW(
            window: *mut c_void,
            message: u32,
            wparam: usize,
            lparam: isize,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub(super) fn GetCurrentThreadId() -> u32;
        fn GetCurrentProcessId() -> u32;
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    static CLASS_USERS: OnceLock<Mutex<usize>> = OnceLock::new();

    fn class_users() -> &'static Mutex<usize> {
        CLASS_USERS.get_or_init(|| Mutex::new(0))
    }

    fn module_instance() -> Result<*mut c_void, ToolError> {
        // SAFETY: A null module name asks Windows for the current executable
        // module, which is used consistently for class registration/unregister.
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        if instance.is_null() {
            Err(host_unavailable("Windows module instance is unavailable"))
        } else {
            Ok(instance)
        }
    }

    fn validate_main_window(window: *mut c_void, expected_thread: u32) -> Result<(), ToolError> {
        let mut process_id = 0;
        // SAFETY: Win32 validates the opaque HWND and writes one process ID.
        let owner = unsafe { GetWindowThreadProcessId(window, &mut process_id) };
        if window.is_null()
            || unsafe { IsWindow(window) } == 0
            || owner == 0
            || owner != expected_thread
            || owner != unsafe { GetCurrentThreadId() }
            || process_id != unsafe { GetCurrentProcessId() }
        {
            return Err(host_unavailable(
                "IDE main HWND is invalid or is not owned by the current UI thread",
            ));
        }
        Ok(())
    }

    fn register_class(instance: *mut c_void) -> Result<(), ToolError> {
        let mut users = class_users()
            .lock()
            .map_err(|_| host_unavailable("UI dispatcher window class state is unavailable"))?;
        let class = WindowClassW {
            style: 0,
            window_proc: Some(window_proc),
            class_extra: 0,
            window_extra: 0,
            instance,
            icon: std::ptr::null_mut(),
            cursor: std::ptr::null_mut(),
            background: std::ptr::null_mut(),
            menu_name: std::ptr::null(),
            class_name: CLASS_NAME.as_ptr(),
        };
        // SAFETY: The class descriptor and class name remain valid for this
        // synchronous registration call.
        let atom = unsafe { RegisterClassW(&class) };
        if atom == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return Err(host_unavailable(
                "Windows could not register the IDE UI dispatcher class",
            ));
        }
        *users += 1;
        Ok(())
    }

    fn unregister_class(instance: *mut c_void) {
        if let Ok(mut users) = class_users().lock() {
            if *users != 0 {
                *users -= 1;
                if *users == 0 {
                    // SAFETY: This crate registered the class and has destroyed
                    // its final owned window before dropping the registration.
                    unsafe { UnregisterClassW(CLASS_NAME.as_ptr(), instance) };
                }
            }
        }
    }

    pub(super) fn create_message_window(
        inner: &Arc<DispatcherInner>,
        main_window: *mut c_void,
    ) -> Result<*mut c_void, ToolError> {
        validate_main_window(main_window, inner.ui_thread_id)?;
        let instance = module_instance()?;
        register_class(instance)?;
        inner
            .class_registered
            .store(true, std::sync::atomic::Ordering::Release);

        let raw_inner = Arc::into_raw(Arc::clone(inner));
        inner
            .user_data_owned
            .store(true, std::sync::atomic::Ordering::Release);
        // SAFETY: `raw_inner` is retained as window user data until WM_NCDESTROY
        // or this function's failure cleanup; the message-only window is
        // created on the validated owner thread.
        let window = unsafe {
            CreateWindowExW(
                0,
                CLASS_NAME.as_ptr(),
                [0u16].as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                instance,
                raw_inner.cast_mut().cast(),
            )
        };
        if window.is_null() {
            if inner
                .user_data_owned
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                // SAFETY: If WM_NCDESTROY did not already consume the extra Arc,
                // this raw count is still owned by failed window creation.
                unsafe { drop(Arc::from_raw(raw_inner)) };
            }
            unregister_inner_class(inner, instance);
            return Err(host_unavailable(
                "Windows could not create the IDE UI dispatcher window",
            ));
        }
        Ok(window)
    }

    fn unregister_inner_class(inner: &DispatcherInner, instance: *mut c_void) {
        if inner
            .class_registered
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            unregister_class(instance);
        }
    }

    unsafe extern "system" fn window_proc(
        window: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        #[cfg(test)]
        let _depth = WindowProcDepthGuard::enter();

        if message == WM_NCCREATE {
            // SAFETY: Windows sends a valid CREATESTRUCTW during WM_NCCREATE;
            // `lpCreateParams` was set to an Arc-owned DispatcherInner pointer.
            let create = unsafe { &*(lparam as *const CreateStructW) };
            let raw_inner = create.create_params.cast::<DispatcherInner>();
            // SAFETY: The value came from Arc::into_raw in create_message_window.
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, raw_inner as isize) };
            return 1;
        }

        let raw = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const DispatcherInner;
        if raw.is_null() {
            // SAFETY: This is an ordinary default window-procedure delegation.
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        // SAFETY: The window owns one strong Arc until WM_NCDESTROY. Increment
        // before reconstructing a temporary Arc so callbacks can retain it
        // while shutdown and destruction synchronize through `state`.
        unsafe { Arc::increment_strong_count(raw) };
        let inner = unsafe { Arc::from_raw(raw) };

        match message {
            WM_UI_DISPATCH => {
                if let Some((request, operation)) = inner.begin_request(wparam) {
                    // SAFETY: begin_request removed this request from the
                    // cancellable queue and marked it Running. The waiting
                    // caller cannot return until finish_request signals it.
                    let result = unsafe { invoke_raw_operation(operation) };
                    inner.finish_request(&request, result);
                    inner.finish_running();
                }
                0
            }
            WM_NCDESTROY => {
                // SAFETY: This is the same HWND stored in the dispatcher's
                // user-data slot; clear it before releasing its owned Arc.
                unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
                if let Ok(_state) = inner.state.lock() {
                    inner
                        .window
                        .store(std::ptr::null_mut(), std::sync::atomic::Ordering::Release);
                }
                if inner
                    .class_registered
                    .swap(false, std::sync::atomic::Ordering::AcqRel)
                {
                    if let Ok(instance) = module_instance() {
                        unregister_class(instance);
                    }
                }
                if inner
                    .user_data_owned
                    .swap(false, std::sync::atomic::Ordering::AcqRel)
                {
                    // SAFETY: The window's strong Arc was installed at
                    // WM_NCCREATE and is consumed exactly once here.
                    unsafe { drop(Arc::from_raw(raw)) };
                }
                // SAFETY: Destruction notifications still chain to Windows.
                unsafe { DefWindowProcW(window, message, wparam, lparam) }
            }
            _ => {
                // SAFETY: Unhandled messages use standard Win32 behavior.
                unsafe { DefWindowProcW(window, message, wparam, lparam) }
            }
        }
    }

    unsafe fn invoke_raw_operation(mut operation: NonNull<SendOperation>) -> Result<(), ToolError> {
        // SAFETY: The request owns the one-shot transition to Running and the
        // caller remains blocked while this borrowed pointer is used.
        invoke_operation(unsafe { operation.as_mut() })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use core::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::OnceLock;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use xcmcp_core::Cancellation;

    const TEST_MESSAGE: u32 = 0x8000 + 0x4D47;
    const WM_QUIT: u32 = 0x0012;
    const PM_NOREMOVE: u32 = 0;
    const HWND_MESSAGE: *mut c_void = -3isize as *mut c_void;
    const STATIC_CLASS: &[u16] = &[83, 84, 65, 84, 73, 67, 0];

    #[repr(C)]
    struct TestMessage {
        window: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        point_x: i32,
        point_y: i32,
        private: u32,
    }

    type TestCommand = Box<dyn FnOnce(Arc<dyn UiDispatcher>, u32) + Send>;

    static NEXT_COMMAND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static COMMANDS: OnceLock<Mutex<HashMap<usize, TestCommand>>> = OnceLock::new();

    fn commands() -> &'static Mutex<HashMap<usize, TestCommand>> {
        COMMANDS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    #[link(name = "user32")]
    extern "system" {
        fn CreateWindowExW(
            extended_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            instance: *mut c_void,
            parameter: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
        fn PeekMessageW(
            message: *mut TestMessage,
            window: *mut c_void,
            min: u32,
            max: u32,
            remove: u32,
        ) -> i32;
        fn GetMessageW(message: *mut TestMessage, window: *mut c_void, min: u32, max: u32) -> i32;
        fn TranslateMessage(message: *const TestMessage) -> i32;
        fn DispatchMessageW(message: *const TestMessage) -> isize;
        fn PostThreadMessageW(thread_id: u32, message: u32, wparam: usize, lparam: isize) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
    }

    struct UiLoop {
        thread_id: u32,
        dispatcher: Arc<dyn UiDispatcher>,
        shutdown: UiDispatcherShutdown,
        thread: Option<JoinHandle<()>>,
    }

    impl UiLoop {
        fn new() -> Self {
            let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
            let thread = std::thread::spawn(move || {
                let mut message = zeroed_message();
                // SAFETY: Peeking creates this thread's Win32 message queue.
                unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
                // SAFETY: A null module name returns the current executable
                // module for the system STATIC test parent window.
                let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
                // SAFETY: STATIC is a built-in Unicode window class. The
                // message-only parent belongs to this thread for the full test.
                let main_window = unsafe {
                    CreateWindowExW(
                        0,
                        STATIC_CLASS.as_ptr(),
                        [0u16].as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        instance,
                        std::ptr::null_mut(),
                    )
                };
                if main_window.is_null() {
                    let _ = ready_sender.send(Err(host_unavailable(
                        "Windows test could not create the UI-thread parent window",
                    )));
                    return;
                }
                let (dispatcher, shutdown) = match install_for_test(main_window) {
                    Ok(installed) => installed,
                    Err(error) => {
                        // SAFETY: The parent HWND is owned by this test thread.
                        unsafe { DestroyWindow(main_window) };
                        let _ = ready_sender.send(Err(error));
                        return;
                    }
                };
                let thread_id = current_thread_id();
                if ready_sender
                    .send(Ok((dispatcher.clone(), shutdown.clone(), thread_id)))
                    .is_err()
                {
                    let _ = shutdown.shutdown();
                    // SAFETY: The parent HWND is owned by this test thread.
                    unsafe { DestroyWindow(main_window) };
                    return;
                }

                loop {
                    // SAFETY: This is the real UI message loop consumed by the
                    // message-only dispatcher window under test.
                    let received = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
                    if received <= 0 {
                        break;
                    }
                    if message.message == TEST_MESSAGE {
                        let command = commands()
                            .lock()
                            .ok()
                            .and_then(|mut commands| commands.remove(&message.wparam));
                        if let Some(command) = command {
                            command(dispatcher.clone(), thread_id);
                        }
                    } else {
                        // SAFETY: The MSG was just returned by GetMessageW.
                        unsafe {
                            TranslateMessage(&message);
                            DispatchMessageW(&message);
                        }
                    }
                }
                let _ = shutdown.shutdown();
                // SAFETY: The parent HWND is owned by this test thread.
                unsafe { DestroyWindow(main_window) };
            });

            let (dispatcher, shutdown, thread_id) = ready_receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("UI test thread did not initialize")
                .expect("UI test message window did not initialize");
            Self {
                thread_id,
                dispatcher,
                shutdown,
                thread: Some(thread),
            }
        }

        fn post_ui(
            &self,
            command: impl FnOnce(Arc<dyn UiDispatcher>, u32) + Send + 'static,
        ) -> (usize, Receiver<Result<(), String>>) {
            let id = NEXT_COMMAND.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            let (done_sender, done_receiver) = mpsc::channel();
            commands().lock().unwrap().insert(
                id,
                Box::new(move |dispatcher, thread_id| {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        command(dispatcher, thread_id);
                    }))
                    .map_err(|panic| {
                        panic
                            .downcast_ref::<&str>()
                            .map(|message| (*message).to_owned())
                            .or_else(|| panic.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "UI test command panicked".to_owned())
                    });
                    let _ = done_sender.send(result);
                }),
            );
            // SAFETY: The UI thread's queue was initialized before `UiLoop`
            // became available, and the command payload is a scalar key.
            let posted = unsafe { PostThreadMessageW(self.thread_id, TEST_MESSAGE, id, 0) };
            if posted == 0 {
                commands().lock().unwrap().remove(&id);
                panic!("test command could not reach UI thread");
            }
            (id, done_receiver)
        }

        fn wait_for_ui(&self, id: usize, done: Receiver<Result<(), String>>) -> Result<(), String> {
            match done.recv_timeout(Duration::from_secs(5)) {
                Ok(result) => result,
                Err(error) => {
                    commands().lock().unwrap().remove(&id);
                    Err(format!(
                        "test command did not run on the UI thread: {error}"
                    ))
                }
            }
        }

        fn on_ui(&self, command: impl FnOnce(Arc<dyn UiDispatcher>, u32) + Send + 'static) {
            let (id, done) = self.post_ui(command);
            self.wait_for_ui(id, done)
                .unwrap_or_else(|error| panic!("{error}"));
        }

        fn wait_for_queue(&self, count: usize) {
            wait_until(|| {
                self.shutdown
                    .inner
                    .state
                    .lock()
                    .is_ok_and(|state| state.pending.len() == count)
            });
        }

        fn stop(&mut self) {
            if self.thread.is_some() {
                let shutdown = self.shutdown.clone();
                self.on_ui(move |_, _| shutdown.shutdown().unwrap());
                // SAFETY: The UI thread's queue is live and WM_QUIT is handled
                // by its message loop without dispatching host callbacks.
                assert_ne!(
                    unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) },
                    0
                );
                let thread = self.thread.take().unwrap();
                thread.join().unwrap();
            }
        }
    }

    impl Drop for UiLoop {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Some(thread) = self.thread.take() {
                    // Do not panic again while unwinding a failed test. The UI
                    // loop performs owner-thread dispatcher shutdown after it
                    // receives WM_QUIT, then the join keeps its stack alive
                    // until the WndProc and callbacks have returned.
                    unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
                    let _ = thread.join();
                }
            } else {
                self.stop();
            }
        }
    }

    type Worker = (JoinHandle<()>, Receiver<Result<(), ToolError>>);

    fn worker_dispatch(
        dispatcher: Arc<dyn UiDispatcher>,
        cancellation: Arc<Cancellation>,
        deadline: Option<Instant>,
        mut operation: impl FnMut() -> Result<(), ToolError> + Send + 'static,
    ) -> Worker {
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let context = ToolContext {
                cancellation: &cancellation,
                deadline,
            };
            let result = dispatcher.dispatch(&mut operation, &context);
            let _ = sender.send(result);
        });
        (thread, receiver)
    }

    fn worker_result(worker: Worker) -> Result<(), ToolError> {
        let (thread, result) = worker;
        let outcome = result
            .recv_timeout(Duration::from_secs(5))
            .expect("UI dispatch worker did not finish");
        thread.join().unwrap();
        outcome
    }

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !predicate() {
            assert!(Instant::now() < deadline, "UI test condition timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn zeroed_message() -> TestMessage {
        // SAFETY: TestMessage is a C-layout POD structure whose fields are all
        // integer or pointer scalars; zero is the documented initial MSG state.
        unsafe { std::mem::zeroed() }
    }

    fn context(cancellation: &Cancellation) -> ToolContext<'_> {
        ToolContext {
            cancellation,
            deadline: Some(Instant::now() + Duration::from_secs(3)),
        }
    }

    #[test]
    fn dispatch_on_ui_thread_runs_inline() {
        let mut ui = UiLoop::new();
        let (sender, receiver) = mpsc::channel();
        ui.on_ui(move |dispatcher, expected_thread| {
            let cancellation = Cancellation::default();
            let context = context(&cancellation);
            let mut observed_thread = 0;
            let mut operation = || {
                observed_thread = current_thread_id();
                Ok(())
            };
            let result = dispatcher.dispatch(&mut operation, &context);
            let _ = sender.send((result, observed_thread, expected_thread));
        });
        let (result, observed_thread, expected_thread) =
            receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        result.unwrap();
        assert_eq!(observed_thread, expected_thread);
        ui.stop();
    }

    #[test]
    fn ui_test_command_panics_are_reported_without_terminating_the_loop() {
        let mut ui = UiLoop::new();
        let (id, done) = ui.post_ui(|_, _| panic!("expected UI test command panic"));
        assert_eq!(
            ui.wait_for_ui(id, done).unwrap_err(),
            "expected UI test command panic"
        );

        ui.on_ui(|_, _| {});
        ui.stop();
    }

    #[test]
    fn failed_ui_command_unwinds_the_test_owner_without_a_second_drop_panic() {
        let owner = std::thread::spawn(|| {
            let ui = UiLoop::new();
            ui.on_ui(|_, _| panic!("simulate a UI test command failure"));
        });

        assert!(owner.join().is_err());
    }

    #[test]
    fn dispatch_from_worker_runs_on_ui_thread() {
        let mut ui = UiLoop::new();
        let (sender, receiver) = mpsc::channel();
        let worker = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            Some(Instant::now() + Duration::from_secs(3)),
            move || {
                let _ = sender.send(current_thread_id());
                Ok(())
            },
        );
        worker_result(worker).unwrap();
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            ui.thread_id
        );
        ui.stop();
    }

    #[test]
    fn cancellation_removes_queued_work_before_it_runs() {
        let mut ui = UiLoop::new();
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let blocker = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                let _ = started_sender.send(());
                let _ = release_receiver.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        );
        started_receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        let cancelled = Arc::new(Cancellation::default());
        let called = Arc::new(AtomicBool::new(false));
        let called_in_operation = Arc::clone(&called);
        let queued = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::clone(&cancelled),
            None,
            move || {
                called_in_operation.store(true, Ordering::Release);
                Ok(())
            },
        );
        ui.wait_for_queue(1);
        cancelled.cancel();
        let error = worker_result(queued).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(error.retry_safety, RetrySafety::SafeToRetry);
        assert!(!called.load(Ordering::Acquire));

        release_sender.send(()).unwrap();
        worker_result(blocker).unwrap();
        ui.on_ui(|_, _| {});
        assert!(!called.load(Ordering::Acquire));
        ui.stop();
    }

    #[test]
    fn deadline_removes_queued_work_before_it_runs() {
        let mut ui = UiLoop::new();
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let blocker = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                let _ = started_sender.send(());
                let _ = release_receiver.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        );
        started_receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        let called = Arc::new(AtomicBool::new(false));
        let called_in_operation = Arc::clone(&called);
        let queued = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            Some(Instant::now() + Duration::from_millis(100)),
            move || {
                called_in_operation.store(true, Ordering::Release);
                Ok(())
            },
        );
        ui.wait_for_queue(1);
        let error = worker_result(queued).unwrap_err();
        assert_eq!(error.kind, ErrorKind::TimedOut);
        assert_eq!(error.retry_safety, RetrySafety::SafeToRetry);

        release_sender.send(()).unwrap();
        worker_result(blocker).unwrap();
        ui.on_ui(|_, _| {});
        assert!(!called.load(Ordering::Acquire));
        ui.stop();
    }

    #[test]
    fn deadline_after_start_waits_for_borrowed_work_and_is_outcome_unknown() {
        let mut ui = UiLoop::new();
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let worker = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            Some(Instant::now() + Duration::from_millis(100)),
            move || {
                let _ = started_sender.send(());
                let _ = release_receiver.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        );
        started_receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(matches!(
            worker.1.recv_timeout(Duration::from_millis(200)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        release_sender.send(()).unwrap();
        let error = worker_result(worker).unwrap_err();
        assert_eq!(error.kind, ErrorKind::TimedOut);
        assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
        ui.stop();
    }

    #[test]
    fn off_thread_shutdown_is_rejected_before_teardown() {
        let mut ui = UiLoop::new();
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let running = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                let _ = started_sender.send(());
                let _ = release_receiver.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        );
        started_receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        let called = Arc::new(AtomicBool::new(false));
        let called_in_operation = Arc::clone(&called);
        let queued = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                called_in_operation.store(true, Ordering::Release);
                Ok(())
            },
        );
        ui.wait_for_queue(1);

        let shutdown = ui.shutdown.clone();
        let error = std::thread::spawn(move || shutdown.shutdown())
            .join()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert_eq!(
            error.message,
            "IDE UI dispatcher shutdown must run on its owning UI thread"
        );
        let state = ui.shutdown.inner.state.lock().unwrap();
        assert!(!state.shutting_down);
        assert_eq!(state.pending.len(), 1);
        assert!(!ui
            .shutdown
            .inner
            .window
            .load(std::sync::atomic::Ordering::Acquire)
            .is_null());
        drop(state);

        release_sender.send(()).unwrap();
        worker_result(running).unwrap();
        worker_result(queued).unwrap();
        assert!(called.load(Ordering::Acquire));

        let shutdown = ui.shutdown.clone();
        ui.on_ui(move |_, _| {
            assert_eq!(win32::window_proc_depth(), 0);
            shutdown.shutdown().unwrap();
            assert_eq!(win32::window_proc_depth(), 0);
        });
        assert!(ui
            .shutdown
            .inner
            .window
            .load(std::sync::atomic::Ordering::Acquire)
            .is_null());
        ui.stop();
    }

    #[test]
    fn owner_shutdown_cancels_queued_work_and_returns_after_wndproc_unwinds() {
        let mut ui = UiLoop::new();
        let called = Arc::new(AtomicBool::new(false));
        let called_in_operation = Arc::clone(&called);
        let (entered_sender, entered_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let shutdown = ui.shutdown.clone();
        let (id, done) = ui.post_ui(move |_, _| {
            entered_sender.send(()).unwrap();
            release_receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("test did not release the UI thread");
            assert_eq!(win32::window_proc_depth(), 0);
            shutdown.shutdown().unwrap();
            assert_eq!(win32::window_proc_depth(), 0);
            assert!(shutdown
                .inner
                .window
                .load(std::sync::atomic::Ordering::Acquire)
                .is_null());
        });
        entered_receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("UI thread did not reach the shutdown barrier");

        let queued = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                called_in_operation.store(true, Ordering::Release);
                Ok(())
            },
        );
        ui.wait_for_queue(1);
        release_sender.send(()).unwrap();
        ui.wait_for_ui(id, done).unwrap();

        let error = worker_result(queued).unwrap_err();
        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert!(!called.load(Ordering::Acquire));
        ui.stop();
    }

    #[test]
    fn reentrant_owner_shutdown_must_be_retried_after_callback_and_wndproc_unwind() {
        let mut ui = UiLoop::new();
        let (result_sender, result_receiver) = mpsc::channel();
        let shutdown = ui.shutdown.clone();
        let worker = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                let depth_in_callback = win32::window_proc_depth();
                let error = shutdown.shutdown().unwrap_err();
                let window_still_exists = !shutdown
                    .inner
                    .window
                    .load(std::sync::atomic::Ordering::Acquire)
                    .is_null();
                let _ = result_sender.send((depth_in_callback, error, window_still_exists));
                Ok(())
            },
        );

        worker_result(worker).unwrap();
        let (depth_in_callback, error, window_still_exists) = result_receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(depth_in_callback, 1);
        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert!(error.message.contains("active callback unwinds"));
        assert!(window_still_exists);

        let shutdown = ui.shutdown.clone();
        ui.on_ui(move |_, _| {
            assert_eq!(win32::window_proc_depth(), 0);
            shutdown.shutdown().unwrap();
            assert_eq!(win32::window_proc_depth(), 0);
            assert!(shutdown
                .inner
                .window
                .load(std::sync::atomic::Ordering::Acquire)
                .is_null());
        });
        ui.stop();
    }

    #[test]
    fn pending_capacity_is_thirty_two() {
        let mut ui = UiLoop::new();
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let blocker = worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                let _ = started_sender.send(());
                let _ = release_receiver.recv_timeout(Duration::from_secs(5));
                Ok(())
            },
        );
        started_receiver
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        let queued: Vec<_> = (0..MAX_PENDING)
            .map(|_| {
                worker_dispatch(
                    Arc::clone(&ui.dispatcher),
                    Arc::new(Cancellation::default()),
                    None,
                    || Ok(()),
                )
            })
            .collect();
        ui.wait_for_queue(MAX_PENDING);
        let excess = worker_result(worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            || Ok(()),
        ))
        .unwrap_err();
        assert_eq!(excess.kind, ErrorKind::HostUnavailable);
        assert!(excess.message.contains("queue is full"));

        release_sender.send(()).unwrap();
        worker_result(blocker).unwrap();
        for worker in queued {
            worker_result(worker).unwrap();
        }
        ui.stop();
    }

    #[test]
    fn no_callback_runs_after_shutdown() {
        let mut ui = UiLoop::new();
        let shutdown = ui.shutdown.clone();
        ui.on_ui(move |_, _| shutdown.shutdown().unwrap());
        let called = Arc::new(AtomicBool::new(false));
        let called_in_operation = Arc::clone(&called);
        let error = worker_result(worker_dispatch(
            Arc::clone(&ui.dispatcher),
            Arc::new(Cancellation::default()),
            None,
            move || {
                called_in_operation.store(true, Ordering::Release);
                Ok(())
            },
        ))
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert!(!called.load(Ordering::Acquire));
        ui.stop();
    }
}
