//! Metadata-only MCP output with an explicitly owned UI notification window.
//!
//! The host create-view callback defers docking until after layout restore. No callback is
//! registered on the host's XCGUI window. Retirement checks the measured host
//! event list before synchronously destroying our own notification window.

use crate::{host_unavailable, HostHandles};
use std::collections::VecDeque;
use std::sync::Mutex;
use xcmcp_core::ToolError;

const MAX_QUEUED_LINES: usize = 4096;
const MAX_UI_BATCH: usize = 128;
const MAX_EDITOR_ROWS: i32 = 2000;
// The pane is attached once after layout restore, never once per saved ID.
const PANE_ID: i32 = 1876612;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LogPaneStats {
    pub pane: bool,
    pub visible: bool,
    pub rows: i32,
    pub pending: usize,
    pub exchanges: u64,
    pub lines: u64,
    pub dropped: u64,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<String>,
    stats: LogPaneStats,
    closing: bool,
    posted: bool,
    pending_frame: Option<usize>,
    select_pending: bool,
}

impl Queue {
    fn push(&mut self, text: String) {
        if self.closing {
            return;
        }
        if self.pending.len() == MAX_QUEUED_LINES {
            self.pending.pop_front();
            self.stats.dropped = self.stats.dropped.saturating_add(1);
        }
        self.pending.push_back(text);
    }

    fn take_batch(&mut self) -> Vec<String> {
        let count = self.pending.len().min(MAX_UI_BATCH);
        self.pending.drain(..count).collect()
    }

    fn snapshot(&self) -> LogPaneStats {
        LogPaneStats {
            pending: self.pending.len(),
            ..self.stats
        }
    }
}

/// Explicit lifecycle owner of the native MCP pane notification window.
///
/// Retain the owner returned by `prepare` before calling `install`, including
/// when installation fails. Call `shutdown` on the initialization thread
/// before unloading the DLL.
/// A failed shutdown leaves ownership intact and requires module residency.
pub struct McpLogPane {
    #[cfg(windows)]
    inner: std::sync::Arc<native::Inner>,
}

impl McpLogPane {
    /// Validate the host and resolve APIs without creating Windows resources
    /// or registering a callback. Store this owner in the plugin's lifecycle
    /// guard before calling `install`.
    pub fn prepare(host: &HostHandles) -> Result<Self, ToolError> {
        #[cfg(windows)]
        {
            native::prepare(host).map(|inner| Self { inner })
        }
        #[cfg(not(windows))]
        {
            let _ = host;
            Err(host_unavailable("The MCP output pane requires Windows"))
        }
    }

    /// Create the notification window and register event 11 during init,
    /// before the host creates panes. On error, this owner still owns any
    /// partial class/window/callback state: call `shutdown` before dropping it.
    pub fn install(&self, host: &HostHandles) -> Result<(), ToolError> {
        #[cfg(windows)]
        {
            native::install(&self.inner, host)
        }
        #[cfg(not(windows))]
        {
            let _ = host;
            Err(host_unavailable("The MCP output pane requires Windows"))
        }
    }

    /// Append the two already-redacted summary lines for one response handed
    /// to the HTTP writer. Never pass headers, arguments or response bodies.
    pub fn record_exchange(&self, request: &str, response: &str) {
        #[cfg(windows)]
        {
            let mut queue = lock(&self.inner.queue);
            if queue.closing {
                return;
            }
            queue.push(one_line(request, 1024));
            queue.push(one_line(response, 512));
            queue.stats.exchanges = queue.stats.exchanges.saturating_add(1);
            self.inner.schedule(&mut queue);
        }
        #[cfg(not(windows))]
        let _ = (request, response);
    }

    pub fn notice(&self, message: &str) {
        #[cfg(windows)]
        {
            let mut queue = lock(&self.inner.queue);
            // Select on the startup notice only. Exchanges must not steal the tab.
            queue.select_pending = true;
            queue.push(format!("[server] {}", one_line(message, 320)));
            self.inner.schedule(&mut queue);
        }
        #[cfg(not(windows))]
        let _ = message;
    }

    pub fn stats(&self) -> LogPaneStats {
        #[cfg(windows)]
        {
            lock(&self.inner.queue).snapshot()
        }
        #[cfg(not(windows))]
        LogPaneStats::default()
    }

    pub fn shutdown(&self) -> Result<(), ToolError> {
        #[cfg(windows)]
        {
            native::shutdown(&self.inner)
        }
        #[cfg(not(windows))]
        Err(host_unavailable("The MCP output pane requires Windows"))
    }
}

fn one_line(input: &str, limit: usize) -> String {
    let mut output = String::new();
    for ch in input.chars() {
        let ch = match ch {
            '\r' | '\n' | '\t' => ' ',
            ch if ch.is_control() => continue,
            ch => ch,
        };
        if output.len() + ch.len_utf8() > limit {
            output.push_str("...");
            break;
        }
        output.push(ch);
    }
    output
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::{boundary, Data, EVENT_CREATE_VIEW, SET_BIND_EVENT};
    use std::ffi::c_void;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock, Weak};

    const WM_FLUSH: u32 = 0x8000 + 0x4d43;
    const WM_NCCREATE: u32 = 0x0081;
    const WM_NCDESTROY: u32 = 0x0082;
    const GWLP_USERDATA: i32 = -21;
    const CLASS_NAME: &str = "XCMCP.Rust.LogPane";
    static ACTIVE: OnceLock<Mutex<Weak<Inner>>> = OnceLock::new();

    fn active() -> &'static Mutex<Weak<Inner>> {
        ACTIVE.get_or_init(|| Mutex::new(Weak::new()))
    }

    #[derive(Clone, Copy)]
    struct View {
        frame: usize,
        pane: usize,
        edit: usize,
    }

    trait PaneApi: Send + Sync {
        fn create(&self, main: usize) -> Result<View, ToolError>;
        fn valid(&self, view: View) -> bool;
        fn select(&self, view: View);
        fn append(&self, view: View, text: &str);
        fn trim(&self, view: View) -> (i32, bool);
    }

    pub(super) struct Inner {
        pub(super) queue: Mutex<Queue>,
        owner: u32,
        window: AtomicUsize,
        module: usize,
        class_registered: AtomicBool,
        window_owns_arc: AtomicBool,
        binding_attempted: AtomicBool,
        callbacks: AtomicUsize,
        #[cfg(feature = "ide-acceptance")]
        dialogs: OnceLock<crate::dialog_fixture::Fixture>,
        view: Mutex<Option<View>>,
        api: Box<dyn PaneApi>,
        callback_retired: Box<dyn Fn() -> Result<bool, ToolError> + Send + Sync>,
    }

    impl Inner {
        pub(super) fn schedule(&self, queue: &mut Queue) {
            if queue.closing
                || queue.posted
                || (queue.pending_frame.is_none()
                    && (!queue.stats.pane || queue.pending.is_empty()))
            {
                return;
            }
            let window = self.window.load(Ordering::Acquire);
            if window == 0 {
                return;
            }
            // SAFETY: The owned HWND is destroyed only after queue.closing is
            // set under this same queue lock. No pointer is posted with it.
            if unsafe { PostMessageW(window as _, WM_FLUSH, 0, 0) } == 0 {
                queue.stats.dropped = queue.stats.dropped.saturating_add(1);
            } else {
                queue.posted = true;
            }
        }

        fn flush(&self) {
            if current_thread() != self.owner {
                return;
            }
            let mut queue = lock(&self.queue);
            queue.posted = false;
            if queue.closing {
                return;
            }
            let Ok(mut view) = self.view.try_lock() else {
                // The outer UI operation schedules remaining lines when it
                // returns. Reposting here could spin a nested message pump.
                return;
            };
            let frame = queue.pending_frame.take();
            drop(queue);
            if let Some(frame) = frame {
                match self.api.create(frame) {
                    Ok(created) => *view = Some(created),
                    Err(error) => {
                        let _ = crate::append_plugin_log_line(&error.message);
                        return;
                    }
                }
            }
            let Some(current) = view.as_ref() else {
                return;
            };
            if !self.api.valid(*current) {
                *view = None;
                let mut queue = lock(&self.queue);
                queue.stats.pane = false;
                queue.stats.visible = false;
                queue.stats.rows = 0;
                return;
            }
            let mut queue = lock(&self.queue);
            queue.stats.pane = true;
            let lines = queue.take_batch();
            let select = std::mem::take(&mut queue.select_pending);
            drop(queue);
            if select {
                self.api.select(*current);
                #[cfg(feature = "ide-acceptance")]
                if self.dialogs.get().is_some() {
                    let hwnd = self.window.load(Ordering::Acquire);
                    crate::trace_lifecycle(&format!("dialog.control.{hwnd}"));
                }
            }
            for line in &lines {
                self.api.append(*current, line);
            }
            let (rows, visible) = self.api.trim(*current);
            drop(view);
            let mut queue = lock(&self.queue);
            // XEdit_AddTextUser returns void. Like the C++ pane, count the
            // synchronous UI append calls that returned, not a fabricated BOOL.
            queue.stats.lines = queue.stats.lines.saturating_add(lines.len() as u64);
            queue.stats.rows = rows;
            queue.stats.visible = visible;
            self.schedule(&mut queue);
        }

        fn request_view(&self, main: usize) -> Result<(), ToolError> {
            if current_thread() != self.owner || main == 0 {
                return Err(host_unavailable(
                    "MCP pane creation requires the active UI thread",
                ));
            }
            let view = self
                .view
                .try_lock()
                .map_err(|_| host_unavailable("MCP pane UI operation is already running"))?;
            let mut queue = lock(&self.queue);
            if queue.closing || view.is_some() {
                return Ok(());
            }
            queue.pending_frame.get_or_insert(main);
            self.schedule(&mut queue);
            Ok(())
        }
    }

    struct CallbackGuard<'a>(&'a AtomicUsize);

    impl<'a> CallbackGuard<'a> {
        fn enter(count: &'a AtomicUsize) -> Self {
            count.fetch_add(1, Ordering::AcqRel);
            Self(count)
        }
    }

    impl Drop for CallbackGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }

    unsafe extern "system" fn on_host_event(event: *mut Data) -> i32 {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(feature = "ide-acceptance")]
            crate::trace_lifecycle("event.enter");
            let Some(inner) = lock(active()).upgrade() else {
                return;
            };
            let _callback = CallbackGuard::enter(&inner.callbacks);
            // Other event payloads can be smaller than Data. Read only the
            // event type before accessing the measured event-11 slots.
            if event.is_null()
                || unsafe { std::ptr::addr_of!((*event).r#type).read_unaligned() }
                    != EVENT_CREATE_VIEW
            {
                return;
            }
            #[cfg(feature = "ide-acceptance")]
            crate::trace_lifecycle("event.11");
            let main = unsafe { std::ptr::addr_of!((*event).v[0]).read_unaligned() };
            // Event 11 reads a null-terminated pane array from v[1]. Returning a
            // pane here attaches it to *every* matching slot in legacy layouts.
            // Return an empty list and dock once on the next UI message instead.
            unsafe {
                std::ptr::addr_of_mut!((*event).v[1]).write_unaligned(std::ptr::null_mut());
            }
            let _ = inner.request_view(main as usize);
        }));
        #[cfg(feature = "ide-acceptance")]
        let _ = catch_unwind(|| crate::trace_lifecycle("event.leave"));
        0
    }

    fn check_host_thread(host: &HostHandles) -> Result<usize, ToolError> {
        let main = host.main_window()?;
        // SAFETY: main_window has validated this same-process HWND. This
        // owner needs the window's UI thread, not merely the init caller.
        if unsafe { GetWindowThreadProcessId(main, std::ptr::null_mut()) } != current_thread() {
            return Err(host_unavailable(
                "MCP pane installation requires the IDE UI thread",
            ));
        }
        Ok(main as usize)
    }

    pub(super) fn prepare(host: &HostHandles) -> Result<Arc<Inner>, ToolError> {
        check_host_thread(host)?;
        let image = checked_host_image()?;
        if callback_list_contains(image, on_host_event as *const () as usize)? {
            return Err(host_unavailable(
                "The MCP create-view callback is already registered",
            ));
        }
        prepare_owner(
            Box::new(XcguiApi::load()?),
            Box::new(move || {
                callback_list_contains(image, on_host_event as *const () as usize)
                    .map(|present| !present)
            }),
        )
    }

    pub(super) fn install(inner: &Arc<Inner>, host: &HostHandles) -> Result<(), ToolError> {
        let _main = check_host_thread(host)?;
        #[cfg(feature = "ide-acceptance")]
        if let Some(dialogs) = crate::dialog_fixture::Fixture::load(_main)? {
            let _ = inner.dialogs.set(dialogs);
        }
        if current_thread() != inner.owner || lock(&inner.queue).closing {
            return Err(host_unavailable(
                "MCP pane installation requires its active owner",
            ));
        }
        let _host_call = host
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !host.active.load(Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        if inner.binding_attempted.load(Ordering::Acquire) {
            return Err(host_unavailable(
                "MCP pane registration was already attempted; shut down this owner first",
            ));
        }
        if !(inner.callback_retired)()? {
            return Err(host_unavailable(
                "The MCP create-view callback is already registered",
            ));
        }
        let mut current = lock(active());
        if current.upgrade().is_some() {
            return Err(host_unavailable("The MCP output pane is already installed"));
        }
        create_window(inner, -3isize as *mut c_void)?;
        *current = Arc::downgrade(inner);
        drop(current);
        bind_callback(inner, |event| {
            // SAFETY: The caller holds the checked host's call lock. This is
            // the measured synchronous init-time registration, with no reliable
            // return value. The lifecycle owner already retains partial state.
            unsafe { boundary::invoke(host.fun_set, event) };
        })
    }

    fn bind_callback(inner: &Inner, bind: impl FnOnce(&mut Data)) -> Result<(), ToolError> {
        let mut event = Data::zeroed(SET_BIND_EVENT, 0);
        event.v[0] = on_host_event as *const () as *mut c_void;
        inner.binding_attempted.store(true, Ordering::Release);
        bind(&mut event);
        if (inner.callback_retired)()? {
            return Err(host_unavailable(
                "IDE did not register the MCP create-view callback",
            ));
        }
        Ok(())
    }

    fn prepare_owner(
        api: Box<dyn PaneApi>,
        retired: Box<dyn Fn() -> Result<bool, ToolError> + Send + Sync>,
    ) -> Result<Arc<Inner>, ToolError> {
        let mut module = std::ptr::null_mut();
        // SAFETY: Resolve our own code address without taking a loader ref.
        if unsafe { GetModuleHandleExW(6, window_proc as *const () as _, &mut module) } == 0 {
            return Err(host_unavailable("MCP pane module is unavailable"));
        }
        Ok(Arc::new(Inner {
            queue: Mutex::new(Queue::default()),
            owner: current_thread(),
            window: AtomicUsize::new(0),
            module: module as usize,
            class_registered: AtomicBool::new(false),
            window_owns_arc: AtomicBool::new(false),
            binding_attempted: AtomicBool::new(false),
            callbacks: AtomicUsize::new(0),
            #[cfg(feature = "ide-acceptance")]
            dialogs: OnceLock::new(),
            view: Mutex::new(None),
            api,
            callback_retired: retired,
        }))
    }

    fn create_window(inner: &Arc<Inner>, parent: *mut c_void) -> Result<(), ToolError> {
        let module = inner.module as *mut c_void;
        let name = wide(CLASS_NAME);
        let class = WindowClass {
            style: 0,
            proc: Some(window_proc),
            class_extra: 0,
            window_extra: 0,
            module,
            icon: std::ptr::null_mut(),
            cursor: std::ptr::null_mut(),
            background: std::ptr::null_mut(),
            menu: std::ptr::null(),
            name: name.as_ptr(),
        };
        if !inner.class_registered.load(Ordering::Acquire) {
            // SAFETY: Class strings and procedure are valid for registration.
            if unsafe { RegisterClassW(&class) } == 0 {
                return Err(host_unavailable(
                    "MCP pane notification class could not be registered",
                ));
            }
            inner.class_registered.store(true, Ordering::Release);
        }
        if inner.window.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        let raw = Arc::into_raw(Arc::clone(inner));
        inner.window_owns_arc.store(true, Ordering::Release);
        // SAFETY: Windows retains this Arc through GWLP_USERDATA until
        // WM_NCDESTROY. A message-only window does not change desktop focus.
        let window = unsafe {
            CreateWindowExW(
                0,
                name.as_ptr(),
                [0u16].as_ptr(),
                0,
                0,
                0,
                0,
                0,
                parent,
                std::ptr::null_mut(),
                module,
                raw.cast_mut().cast(),
            )
        };
        if window.is_null() {
            if inner.window_owns_arc.swap(false, Ordering::AcqRel) {
                unsafe { drop(Arc::from_raw(raw)) };
            }
            // Keep the registered class in the already-published lifecycle
            // owner. Its shutdown can report/retry a failed UnregisterClassW.
            return Err(host_unavailable(
                "MCP pane notification window could not be created",
            ));
        }
        inner.window.store(window as usize, Ordering::Release);
        Ok(())
    }

    pub(super) fn shutdown(inner: &Arc<Inner>) -> Result<(), ToolError> {
        if current_thread() != inner.owner {
            return Err(host_unavailable(
                "MCP pane shutdown requires its owner thread",
            ));
        }
        if !inner.class_registered.load(Ordering::Acquire)
            && inner.window.load(Ordering::Acquire) == 0
            && !inner.binding_attempted.load(Ordering::Acquire)
        {
            let mut queue = lock(&inner.queue);
            queue.closing = true;
            queue.pending.clear();
            queue.pending_frame = None;
            return Ok(());
        }
        if inner.callbacks.load(Ordering::Acquire) != 0 {
            return Err(host_unavailable("MCP pane callback has not unwound"));
        }
        if inner.binding_attempted.load(Ordering::Acquire) && !(inner.callback_retired)()? {
            return Err(host_unavailable(
                "IDE has not retired the MCP create-view callback",
            ));
        }
        {
            let mut queue = lock(&inner.queue);
            queue.closing = true;
            queue.pending.clear();
            queue.posted = false;
            queue.pending_frame = None;
            queue.stats.pane = false;
            queue.stats.visible = false;
            queue.stats.rows = 0;
        }
        let window = inner.window.load(Ordering::Acquire);
        if window != 0 {
            // SAFETY: Owner-thread DestroyWindow returns after our WndProc and
            // its DefWindowProcW have fully unwound.
            if unsafe { DestroyWindow(window as _) } == 0 {
                return Err(host_unavailable(
                    "MCP pane notification window could not be destroyed",
                ));
            }
        }
        if inner.class_registered.load(Ordering::Acquire) {
            if unsafe { UnregisterClassW(wide(CLASS_NAME).as_ptr(), inner.module as _) } == 0 {
                return Err(host_unavailable(
                    "MCP pane notification class could not be retired",
                ));
            }
            inner.class_registered.store(false, Ordering::Release);
        }
        *lock(&inner.view) = None;
        let mut current = lock(active());
        if current
            .upgrade()
            .is_some_and(|active| Arc::ptr_eq(&active, inner))
        {
            *current = Weak::new();
        }
        Ok(())
    }

    unsafe extern "system" fn window_proc(
        window: *mut c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if message == WM_NCCREATE {
            // SAFETY: CREATESTRUCTW starts with lpCreateParams.
            let raw = unsafe { (lparam as *const *const Inner).read() };
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, raw as isize) };
            return 1;
        }
        let raw = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const Inner;
        if raw.is_null() {
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        // SAFETY: The HWND owns a strong Arc until WM_NCDESTROY.
        unsafe { Arc::increment_strong_count(raw) };
        let inner = unsafe { Arc::from_raw(raw) };
        let _callback = CallbackGuard::enter(&inner.callbacks);
        if message == WM_FLUSH {
            let _ = catch_unwind(AssertUnwindSafe(|| inner.flush()));
            return 0;
        }
        #[cfg(feature = "ide-acceptance")]
        if let Some(dialogs) = inner.dialogs.get() {
            if catch_unwind(AssertUnwindSafe(|| {
                dialogs.dispatch(window, message, wparam, lparam)
            }))
            .unwrap_or(false)
            {
                return 0;
            }
        }
        if message == WM_NCDESTROY {
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
            inner.window.store(0, Ordering::Release);
            if inner.window_owns_arc.swap(false, Ordering::AcqRel) {
                unsafe { drop(Arc::from_raw(raw)) };
            }
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    fn read_memory(address: usize, length: usize) -> Result<Vec<u8>, ToolError> {
        let mut bytes = vec![0; length];
        let mut read = 0;
        // SAFETY: ReadProcessMemory checks host-owned addresses and copies into
        // our bounded allocation without borrowing raw host memory.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                address as _,
                bytes.as_mut_ptr().cast(),
                length,
                &mut read,
            )
        };
        if ok == 0 || read != length {
            return Err(host_unavailable(
                "MCP callback retirement metadata is unreadable",
            ));
        }
        Ok(bytes)
    }

    fn checked_host_image() -> Result<usize, ToolError> {
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let dos = read_memory(base, 64)?;
        if &dos[..2] != b"MZ" {
            return Err(host_unavailable("MCP pane host image is not a PE image"));
        }
        let offset = u32::from_le_bytes(dos[60..64].try_into().expect("four bytes")) as usize;
        if offset > 1024 * 1024 {
            return Err(host_unavailable(
                "MCP pane host image has an invalid PE header",
            ));
        }
        let header = read_memory(base + offset, 84)?;
        if &header[..4] != b"PE\0\0"
            || u16::from_le_bytes(header[4..6].try_into().expect("two bytes")) != 0x8664
            || u16::from_le_bytes(header[24..26].try_into().expect("two bytes")) != 0x20b
            || u32::from_le_bytes(header[8..12].try_into().expect("four bytes")) != 0x69db26dc
            || u32::from_le_bytes(header[80..84].try_into().expect("four bytes")) != 0x597000
        {
            return Err(host_unavailable(
                "MCP pane callback retirement is not measured for this IDE image",
            ));
        }
        Ok(base)
    }

    fn callback_list_contains(image: usize, callback: usize) -> Result<bool, ToolError> {
        let fields = read_memory(image + 0x4b9288, 24)?;
        let pointer = |offset| {
            usize::from_le_bytes(fields[offset..offset + 8].try_into().expect("x64 pointer"))
        };
        let (begin, end, capacity) = (pointer(0), pointer(8), pointer(16));
        if begin > end || end > capacity || (end - begin) % 8 != 0 || end - begin > 4096 * 8 {
            return Err(host_unavailable(
                "IDE callback list is outside its measured bounds",
            ));
        }
        if begin == end {
            return Ok(false);
        }
        let entries = read_memory(begin, end - begin)?;
        Ok(entries
            .chunks_exact(8)
            .any(|entry| usize::from_le_bytes(entry.try_into().expect("x64 pointer")) == callback))
    }

    fn current_thread() -> u32 {
        unsafe { GetCurrentThreadId() }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    struct XcguiApi {
        pane_create: unsafe extern "system" fn(*const u16, i32, i32, usize) -> usize,
        edit_create: unsafe extern "system" fn(i32, i32, i32, i32, usize) -> usize,
        multiline: unsafe extern "system" fn(usize, i32),
        read_only: unsafe extern "system" fn(usize, i32),
        auto_wrap: unsafe extern "system" fn(usize, i32),
        width: unsafe extern "system" fn(usize, i32, i32),
        height: unsafe extern "system" fn(usize, i32, i32),
        set_view: unsafe extern "system" fn(usize, usize),
        set_id: unsafe extern "system" fn(usize, i32),
        get_id: unsafe extern "system" fn(usize) -> i32,
        is_element: unsafe extern "system" fn(usize) -> i32,
        is_window: unsafe extern "system" fn(usize) -> i32,
        destroy: unsafe extern "system" fn(usize),
        by_id: unsafe extern "system" fn(usize, i32) -> usize,
        kind: unsafe extern "system" fn(usize) -> i32,
        merge: unsafe extern "system" fn(usize, usize, usize) -> i32,
        add: unsafe extern "system" fn(usize, usize, usize, i32) -> i32,
        select: unsafe extern "system" fn(usize) -> i32,
        #[cfg(feature = "ide-acceptance")]
        tab: unsafe extern "system" fn(usize) -> usize,
        #[cfg(feature = "ide-acceptance")]
        active: unsafe extern "system" fn(usize) -> i32,
        adjust: unsafe extern "system" fn(usize),
        #[cfg(feature = "ide-acceptance")]
        rect: unsafe extern "system" fn(usize, *mut [i32; 4]),
        show: unsafe extern "system" fn(usize, i32),
        visible: unsafe extern "system" fn(usize) -> i32,
        append: unsafe extern "system" fn(usize, *const u16),
        rows: unsafe extern "system" fn(usize) -> i32,
        delete_row: unsafe extern "system" fn(usize, i32) -> i32,
        move_end: unsafe extern "system" fn(usize),
    }

    impl XcguiApi {
        fn load() -> Result<Self, ToolError> {
            let module = unsafe { GetModuleHandleW(wide("XCGUI.dll").as_ptr()) };
            if module.is_null() {
                return Err(host_unavailable("XCGUI.dll is not loaded"));
            }
            macro_rules! export {
                ($name:literal, $signature:ty) => {{
                    let pointer =
                        unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr().cast()) };
                    if pointer.is_null() {
                        return Err(host_unavailable(concat!("MCP pane requires ", $name)));
                    }
                    // SAFETY: Field signatures match src/xcgui_min.h and the
                    // installed public module_xcgui.h declarations.
                    unsafe { std::mem::transmute::<*mut c_void, $signature>(pointer) }
                }};
            }
            Ok(Self {
                pane_create: export!(
                    "XPane_Create",
                    unsafe extern "system" fn(*const u16, i32, i32, usize) -> usize
                ),
                edit_create: export!(
                    "XEdit_Create",
                    unsafe extern "system" fn(i32, i32, i32, i32, usize) -> usize
                ),
                multiline: export!(
                    "XEdit_EnableMultiLine",
                    unsafe extern "system" fn(usize, i32)
                ),
                read_only: export!(
                    "XEdit_EnableReadOnly",
                    unsafe extern "system" fn(usize, i32)
                ),
                auto_wrap: export!(
                    "XEdit_EnableAutoWrap",
                    unsafe extern "system" fn(usize, i32)
                ),
                width: export!(
                    "XWidget_LayoutItem_SetWidth",
                    unsafe extern "system" fn(usize, i32, i32)
                ),
                height: export!(
                    "XWidget_LayoutItem_SetHeight",
                    unsafe extern "system" fn(usize, i32, i32)
                ),
                set_view: export!("XPane_SetView", unsafe extern "system" fn(usize, usize)),
                set_id: export!("XWidget_SetID", unsafe extern "system" fn(usize, i32)),
                get_id: export!("XWidget_GetID", unsafe extern "system" fn(usize) -> i32),
                is_element: export!("XC_IsHELE", unsafe extern "system" fn(usize) -> i32),
                is_window: export!("XC_IsHWINDOW", unsafe extern "system" fn(usize) -> i32),
                destroy: export!("XEle_Destroy", unsafe extern "system" fn(usize)),
                by_id: export!(
                    "XC_GetObjectByID",
                    unsafe extern "system" fn(usize, i32) -> usize
                ),
                kind: export!("XC_GetObjectType", unsafe extern "system" fn(usize) -> i32),
                merge: export!(
                    "XFrameWnd_MergePane",
                    unsafe extern "system" fn(usize, usize, usize) -> i32
                ),
                add: export!(
                    "XFrameWnd_AddPane",
                    unsafe extern "system" fn(usize, usize, usize, i32) -> i32
                ),
                select: export!("XPane_SetSelect", unsafe extern "system" fn(usize) -> i32),
                #[cfg(feature = "ide-acceptance")]
                tab: export!("XPane_GetTabBar", unsafe extern "system" fn(usize) -> usize),
                #[cfg(feature = "ide-acceptance")]
                active: export!(
                    "XPane_IsGroupActivate",
                    unsafe extern "system" fn(usize) -> i32
                ),
                adjust: export!("XWnd_AdjustLayout", unsafe extern "system" fn(usize)),
                #[cfg(feature = "ide-acceptance")]
                rect: export!(
                    "XEle_GetWndClientRect",
                    unsafe extern "system" fn(usize, *mut [i32; 4])
                ),
                show: export!("XPane_ShowPane", unsafe extern "system" fn(usize, i32)),
                visible: export!("XPane_IsShowPane", unsafe extern "system" fn(usize) -> i32),
                append: export!(
                    "XEdit_AddTextUser",
                    unsafe extern "system" fn(usize, *const u16)
                ),
                rows: export!("XEdit_GetRowCount", unsafe extern "system" fn(usize) -> i32),
                delete_row: export!(
                    "XEdit_DeleteRow",
                    unsafe extern "system" fn(usize, i32) -> i32
                ),
                move_end: export!("XEdit_MoveEnd", unsafe extern "system" fn(usize)),
            })
        }
    }

    impl PaneApi for XcguiApi {
        fn create(&self, main: usize) -> Result<View, ToolError> {
            if main == 0 || unsafe { (self.is_window)(main) == 0 || (self.kind)(main) != 3 } {
                return Err(host_unavailable("MCP pane frame is invalid"));
            }
            let pane = unsafe { (self.pane_create)(wide("MCP 输出").as_ptr(), 620, 220, main) };
            if pane == 0 {
                return Err(host_unavailable("MCP output pane could not be created"));
            }
            let edit = unsafe { (self.edit_create)(0, 0, 600, 180, pane) };
            if edit == 0 {
                // The host has not adopted this pane yet; it is ours to retire.
                unsafe { (self.destroy)(pane) };
                return Err(host_unavailable("MCP output editor could not be created"));
            }
            unsafe {
                (self.multiline)(edit, 1);
                (self.read_only)(edit, 1);
                (self.auto_wrap)(edit, 1);
                (self.width)(edit, 3, 1);
                (self.height)(edit, 3, 1);
                (self.set_view)(pane, edit);
                (self.set_id)(pane, PANE_ID);
                (self.set_id)(edit, PANE_ID + 1);

                const DEBUG_OUTPUT: i32 = 1012;
                const XC_PANE: i32 = 42;
                const ALIGN_BOTTOM: i32 = 3;
                let dest = (self.by_id)(main, DEBUG_OUTPUT);
                let merged = dest != 0
                    && (self.is_element)(dest) != 0
                    && (self.kind)(dest) == XC_PANE
                    && (self.merge)(main, dest, pane) != 0;
                if !merged && (self.add)(main, 0, pane, ALIGN_BOTTOM) == 0 {
                    (self.destroy)(pane);
                    return Err(host_unavailable("MCP output pane could not be docked"));
                }
                (self.show)(pane, 0);
                (self.adjust)(main);
            }
            Ok(View {
                frame: main,
                pane,
                edit,
            })
        }

        fn valid(&self, view: View) -> bool {
            unsafe {
                (self.is_window)(view.frame) != 0
                    && (self.is_element)(view.pane) != 0
                    && (self.is_element)(view.edit) != 0
                    && (self.get_id)(view.pane) == PANE_ID
                    && (self.get_id)(view.edit) == PANE_ID + 1
            }
        }

        fn select(&self, view: View) {
            unsafe {
                (self.select)(view.pane);
                (self.adjust)(view.frame);
            }
            #[cfg(feature = "ide-acceptance")]
            unsafe {
                let mut rect = [0; 4];
                (self.rect)(view.edit, &mut rect);
                let grouped = (self.tab)(view.pane) != 0;
                let active = (self.active)(view.pane) != 0;
                let [left, top, right, bottom] = rect;
                crate::trace_lifecycle(&format!(
                    "pane.{grouped}.{active}.{left}.{top}.{right}.{bottom}"
                ));
            }
        }

        fn append(&self, view: View, text: &str) {
            let text = wide(&format!("{text}\r\n"));
            unsafe { (self.append)(view.edit, text.as_ptr()) };
        }

        fn trim(&self, view: View) -> (i32, bool) {
            let mut rows = unsafe { (self.rows)(view.edit) };
            while rows > MAX_EDITOR_ROWS {
                if unsafe { (self.delete_row)(view.edit, 0) } == 0 {
                    break;
                }
                rows -= 1;
            }
            unsafe { (self.move_end)(view.edit) };
            let visible = unsafe { (self.visible)(view.pane) } != 0;
            (unsafe { (self.rows)(view.edit) }.max(0), visible)
        }
    }

    #[repr(C)]
    struct WindowClass {
        style: u32,
        proc: Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
        class_extra: i32,
        window_extra: i32,
        module: *mut c_void,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: *mut c_void,
        menu: *const u16,
        name: *const u16,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(class: *const WindowClass) -> u16;
        fn UnregisterClassW(name: *const u16, module: *mut c_void) -> i32;
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: *mut c_void,
            menu: *mut c_void,
            module: *mut c_void,
            parameter: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(window: *mut c_void) -> i32;
        fn DefWindowProcW(window: *mut c_void, message: u32, wparam: usize, lparam: isize)
            -> isize;
        fn SetWindowLongPtrW(window: *mut c_void, index: i32, value: isize) -> isize;
        fn GetWindowLongPtrW(window: *mut c_void, index: i32) -> isize;
        fn PostMessageW(window: *mut c_void, message: u32, wparam: usize, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(window: *mut c_void, process: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetModuleHandleExW(flags: u32, address: *const u16, module: *mut *mut c_void) -> i32;
        fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
        fn ReadProcessMemory(
            process: *mut c_void,
            address: *const c_void,
            output: *mut c_void,
            length: usize,
            read: *mut usize,
        ) -> i32;
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[derive(Default)]
        struct FakeUi {
            creations: AtomicUsize,
            lines: Mutex<Vec<String>>,
            rows: AtomicUsize,
            visible: AtomicBool,
            selections: AtomicUsize,
            valid: AtomicBool,
            owner: Mutex<Weak<Inner>>,
            rejected_reentrant_shutdown: AtomicBool,
        }

        impl PaneApi for Arc<FakeUi> {
            fn create(&self, main: usize) -> Result<View, ToolError> {
                assert_eq!(main, 99);
                self.creations.fetch_add(1, Ordering::AcqRel);
                self.visible.store(true, Ordering::Release);
                self.valid.store(true, Ordering::Release);
                Ok(View {
                    frame: main,
                    pane: 100,
                    edit: 101,
                })
            }

            fn valid(&self, _view: View) -> bool {
                let owner = lock(&self.owner).upgrade().unwrap();
                let _stats = lock(&owner.queue).snapshot();
                self.valid.load(Ordering::Acquire)
            }

            fn select(&self, _view: View) {
                assert!(self.visible.load(Ordering::Acquire));
                self.selections.fetch_add(1, Ordering::AcqRel);
            }

            fn append(&self, _view: View, text: &str) {
                let owner = lock(&self.owner).upgrade().unwrap();
                assert_eq!(current_thread(), owner.owner);
                assert!(owner.request_view(99).is_err());
                owner.flush();
                if shutdown(&owner).is_err() {
                    self.rejected_reentrant_shutdown
                        .store(true, Ordering::Release);
                }
                lock(&self.lines).push(text.to_owned());
                self.rows.fetch_add(1, Ordering::AcqRel);
            }

            fn trim(&self, _view: View) -> (i32, bool) {
                let rows = self
                    .rows
                    .load(Ordering::Acquire)
                    .min(MAX_EDITOR_ROWS as usize);
                self.rows.store(rows, Ordering::Release);
                (rows as i32, self.visible.load(Ordering::Acquire))
            }
        }

        #[repr(C)]
        struct Message {
            window: *mut c_void,
            message: u32,
            wparam: usize,
            lparam: isize,
            time: u32,
            point_x: i32,
            point_y: i32,
            private: u32,
        }

        #[link(name = "user32")]
        extern "system" {
            fn PeekMessageW(
                message: *mut Message,
                window: *mut c_void,
                min: u32,
                max: u32,
                flags: u32,
            ) -> i32;
            fn DispatchMessageW(message: *const Message) -> isize;
            fn IsWindow(window: *mut c_void) -> i32;
        }

        fn pump_one(inner: &Inner) -> bool {
            let mut message = std::mem::MaybeUninit::<Message>::uninit();
            let found = unsafe {
                PeekMessageW(
                    message.as_mut_ptr(),
                    inner.window.load(Ordering::Acquire) as _,
                    WM_FLUSH,
                    WM_FLUSH,
                    1,
                )
            };
            if found == 0 {
                return false;
            }
            unsafe { DispatchMessageW(message.as_ptr()) };
            true
        }

        fn test_lock() -> std::sync::MutexGuard<'static, ()> {
            static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
            lock(TEST_LOCK.get_or_init(|| Mutex::new(())))
        }

        fn test_owner(
            ui: Box<dyn PaneApi>,
            retired: Box<dyn Fn() -> Result<bool, ToolError> + Send + Sync>,
        ) -> Arc<Inner> {
            let owner = prepare_owner(ui, retired).unwrap();
            create_window(&owner, -3isize as *mut c_void).unwrap();
            owner
        }

        #[test]
        fn real_notification_window_preserves_event_slots_and_unwinds_before_shutdown() {
            let _test_guard = test_lock();
            let ui = Arc::new(FakeUi::default());
            let retired = Arc::new(AtomicBool::new(false));
            let retirement = retired.clone();
            let inner = test_owner(
                Box::new(ui.clone()),
                Box::new(move || Ok(retirement.load(Ordering::Acquire))),
            );
            inner.binding_attempted.store(true, Ordering::Release);
            *lock(&ui.owner) = Arc::downgrade(&inner);
            *lock(active()) = Arc::downgrade(&inner);
            let log = Arc::new(McpLogPane {
                inner: inner.clone(),
            });
            log.notice("queued before create-view");
            assert_eq!(log.stats().pending, 1);
            assert!(!pump_one(&inner));

            let mut event = Data::zeroed(EVENT_CREATE_VIEW, 0);
            event.v[0] = 99usize as _;
            unsafe { on_host_event(&mut event) };
            assert_eq!(event.v[0] as usize, 99);
            assert!(event.v[1].is_null());
            assert!(pump_one(&inner));
            assert_eq!(log.stats().lines, 1);
            assert_eq!(ui.selections.load(Ordering::Acquire), 1);
            assert!(log.stats().visible);
            assert!(ui.rejected_reentrant_shutdown.load(Ordering::Acquire));

            let worker_log = log.clone();
            let off_thread = std::thread::spawn(move || {
                for _ in 0..1100 {
                    worker_log.record_exchange("request metadata", "response metadata");
                }
                worker_log.shutdown()
            })
            .join()
            .unwrap();
            assert!(off_thread.is_err());
            assert_eq!(log.stats().exchanges, 1100);
            assert_eq!(log.stats().pending, 2200);
            assert!(pump_one(&inner));
            assert_eq!(log.stats().lines, 129);
            while log.stats().pending != 0 {
                assert!(pump_one(&inner));
            }
            assert_eq!(log.stats().lines, 2201);
            assert_eq!(ui.selections.load(Ordering::Acquire), 1);
            assert_eq!(log.stats().rows, 2000);

            assert!(
                log.shutdown().is_err(),
                "registered host callback must block unload"
            );
            log.notice("still operational after retirement rejection");
            assert!(pump_one(&inner));
            retired.store(true, Ordering::Release);
            let window = inner.window.load(Ordering::Acquire);
            assert_ne!(unsafe { IsWindow(window as _) }, 0);
            log.shutdown().unwrap();
            assert_eq!(inner.callbacks.load(Ordering::Acquire), 0);
            assert_eq!(unsafe { IsWindow(window as _) }, 0);
            log.shutdown().unwrap();
            log.record_exchange("ignored", "ignored");
            assert_eq!(log.stats().pending, 0);
            assert_eq!(log.stats().exchanges, 1100);
            assert!(!log.stats().pane);

            // A new owner can reuse the class after successful unregistration.
            let next = test_owner(Box::new(ui), Box::new(|| Ok(true)));
            shutdown(&next).unwrap();
        }

        #[test]
        fn repeated_create_events_defer_one_dock_and_return_no_layout_slots() {
            let _test_guard = test_lock();
            let ui = Arc::new(FakeUi::default());
            let inner = test_owner(Box::new(ui.clone()), Box::new(|| Ok(true)));
            *lock(&ui.owner) = Arc::downgrade(&inner);
            *lock(active()) = Arc::downgrade(&inner);
            let log = McpLogPane {
                inner: inner.clone(),
            };

            let mut event = Data::zeroed(EVENT_CREATE_VIEW, 0);
            event.v[0] = 99usize as _;
            for _ in 0..7 {
                event.v[1] = 100usize as _;
                unsafe { on_host_event(&mut event) };
                assert!(event.v[1].is_null());
            }
            assert_eq!(ui.creations.load(Ordering::Acquire), 0);
            assert_eq!(log.stats().pending, 0);
            assert!(pump_one(&inner));
            unsafe { on_host_event(&mut event) };
            assert!(!pump_one(&inner));
            assert_eq!(ui.creations.load(Ordering::Acquire), 1);
            assert!(ui.visible.load(Ordering::Acquire));
            assert!(log.stats().visible);
            assert!(shutdown(&inner).is_ok());
        }

        #[test]
        fn successful_bind_is_confirmed_from_its_postcondition() {
            let _test_guard = test_lock();
            let registered = Arc::new(AtomicBool::new(false));
            let state = registered.clone();
            let inner = prepare_owner(
                Box::new(Arc::new(FakeUi::default())),
                Box::new(move || Ok(!state.load(Ordering::Acquire))),
            )
            .unwrap();
            let result = bind_callback(&inner, |_| registered.store(true, Ordering::Release));
            assert!(result.is_ok(), "registration is accepted when present");
            assert!(shutdown(&inner).is_err(), "a live callback blocks teardown");
            registered.store(false, Ordering::Release);
            shutdown(&inner).unwrap();
        }

        #[test]
        fn failed_window_creation_and_class_retirement_remain_retryable() {
            let _test_guard = test_lock();
            let inner = prepare_owner(Box::new(Arc::new(FakeUi::default())), Box::new(|| Ok(true)))
                .unwrap();

            assert!(create_window(&inner, 1usize as *mut c_void).is_err());
            assert_eq!(inner.window.load(Ordering::Acquire), 0);
            assert!(inner.class_registered.load(Ordering::Acquire));

            let name = wide(CLASS_NAME);
            let external = unsafe {
                CreateWindowExW(
                    0,
                    name.as_ptr(),
                    [0u16].as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    -3isize as *mut c_void,
                    std::ptr::null_mut(),
                    inner.module as *mut c_void,
                    std::ptr::null_mut(),
                )
            };
            assert!(!external.is_null());
            assert!(
                shutdown(&inner).is_err(),
                "an extant class window blocks unregister"
            );
            assert!(inner.class_registered.load(Ordering::Acquire));

            assert_ne!(unsafe { DestroyWindow(external) }, 0);
            shutdown(&inner).unwrap();
            assert!(!inner.class_registered.load(Ordering::Acquire));
        }

        #[test]
        fn callback_retirement_reads_current_owned_list_and_rejects_bad_bounds() {
            let mut image = vec![0u8; 0x4b9288 + 24];
            let mut entries = vec![0x1234usize, on_host_event as *const () as usize];
            let start = entries.as_mut_ptr() as usize;
            for (index, value) in [start, start + 16, start + 16].into_iter().enumerate() {
                image[0x4b9288 + index * 8..0x4b9288 + index * 8 + 8]
                    .copy_from_slice(&value.to_le_bytes());
            }
            let callback = on_host_event as *const () as usize;
            assert!(callback_list_contains(image.as_ptr() as usize, callback).unwrap());
            image[0x4b9290..0x4b9298].copy_from_slice(&start.to_le_bytes());
            assert!(!callback_list_contains(image.as_ptr() as usize, callback).unwrap());
            image[0x4b9290..0x4b9298].copy_from_slice(&(start + 17).to_le_bytes());
            assert!(callback_list_contains(image.as_ptr() as usize, callback).is_err());
            assert!(
                checked_host_image().is_err(),
                "test executable is not the measured IDE"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_bound_batch_and_counts_preserve_ui_meaning() {
        let mut queue = Queue::default();
        for index in 0..MAX_QUEUED_LINES + 7 {
            queue.push(index.to_string());
        }
        assert_eq!(queue.snapshot().pending, MAX_QUEUED_LINES);
        assert_eq!(queue.snapshot().dropped, 7);
        assert_eq!(queue.snapshot().lines, 0);
        let batch = queue.take_batch();
        assert_eq!(batch.len(), MAX_UI_BATCH);
        assert_eq!(batch[0], "7");
        queue.closing = true;
        queue.push("ignored".into());
        assert_eq!(queue.snapshot().pending, MAX_QUEUED_LINES - MAX_UI_BATCH);
    }

    #[test]
    fn summaries_are_single_line_utf8_and_bounded() {
        assert_eq!(one_line("a\rb\nc\td\0e", 99), "a b c de");
        assert_eq!(one_line("甲乙丙", 6), "甲乙...");
    }
}
