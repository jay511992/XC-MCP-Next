//! Owned, fixed-content modal fixtures for the private IDE acceptance build.
//! The pane window's callback guard covers the entire nested message loop.
use crate::{abi::xcgui_proc, host_paths, trace_lifecycle, ToolError};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

const COMMAND: u32 = WM_APP + 0x4d44;
const WATCHDOG: usize = 0x4d44;

type Create = unsafe extern "system" fn(*const u16, *const u16, i32, HWND, i32) -> usize;
type Run = unsafe extern "system" fn(usize) -> i32;
type End = unsafe extern "system" fn(usize, i32);

pub(super) struct Fixture {
    main: usize,
    busy: AtomicBool,
    native: AtomicBool,
    xmsg: AtomicUsize,
    create: Create,
    run: Run,
    end: End,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn title(source: &str) -> String {
    format!("XCMCP {} {source} 验收", std::process::id())
}

impl Fixture {
    pub(super) fn load(main: usize) -> Result<Option<Self>, ToolError> {
        let marker = host_paths()?.plugin_file.with_extension("dialogs");
        if std::fs::read(marker).as_deref().ok() != Some(b"xcmcp-dialog-test") {
            return Ok(None);
        }
        // SAFETY: The private IDE keeps XCGUI loaded through plugin shutdown.
        // These signatures match the installed SDK and test/dialogs_host.cpp.
        unsafe {
            Ok(Some(Self {
                main,
                busy: AtomicBool::new(false),
                native: AtomicBool::new(false),
                xmsg: AtomicUsize::new(0),
                create: std::mem::transmute::<*mut _, Create>(xcgui_proc(b"XMsg_Create\0")?),
                run: std::mem::transmute::<*mut _, Run>(xcgui_proc(b"XModalWnd_DoModal\0")?),
                end: std::mem::transmute::<*mut _, End>(xcgui_proc(b"XModalWnd_EndModal\0")?),
            }))
        }
    }

    pub(super) fn dispatch(
        &self,
        window: HWND,
        message: u32,
        command: usize,
        param: isize,
    ) -> bool {
        match (message, command, param) {
            (COMMAND, 0, 0) | (WM_TIMER, WATCHDOG, 0) => self.close(),
            (COMMAND, 1 | 2, 0) => {
                if !self.busy.swap(true, Ordering::Relaxed) {
                    // SAFETY: This is our own message-only window's UI thread.
                    if unsafe { SetTimer(window, WATCHDOG, 20_000, None) } != 0 {
                        let source = if command == 1 { "win32" } else { "xcgui" };
                        self.open(source);
                        unsafe { KillTimer(window, WATCHDOG) };
                        trace_lifecycle(&format!("dialog.closed.{source}"));
                    }
                    self.busy.store(false, Ordering::Relaxed);
                }
            }
            _ => return false,
        }
        true
    }

    fn open(&self, source: &str) {
        let caption = wide(&title(source));
        let mut body = format!("{source} 第一行\n");
        body.push_str(&"测".repeat(127 - body.chars().count()));
        body.push_str("😀\n末行校验");
        let text = wide(&body);
        let owner = self.main as HWND;
        // SAFETY: Strings live across the modal call. The checked main HWND
        // belongs to this thread. Never dereference an XMsg after EndModal.
        unsafe {
            if source == "win32" {
                self.native.store(true, Ordering::Relaxed);
                MessageBoxW(owner, text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONERROR);
                self.native.store(false, Ordering::Relaxed);
            } else {
                let handle = (self.create)(caption.as_ptr(), text.as_ptr(), 0x8001, owner, 0x04c7);
                if handle != 0 {
                    self.xmsg.store(handle, Ordering::Relaxed);
                    (self.run)(handle);
                    self.xmsg.store(0, Ordering::Relaxed);
                }
            }
        }
    }

    fn close(&self) {
        // SAFETY: Only our nested UI loop can enter here. Clear the single-use
        // handle before calling EndModal, which may destroy it synchronously.
        unsafe {
            let handle = self.xmsg.swap(0, Ordering::Relaxed);
            if handle != 0 {
                (self.end)(handle, 0);
            } else if self.native.load(Ordering::Relaxed) {
                let owner = self.main as HWND;
                let popup = GetLastActivePopup(owner);
                let mut class = [0; 32];
                let mut caption = [0; 128];
                let mut pid = 0;
                if !popup.is_null()
                    && GetWindow(popup, GW_OWNER) == owner
                    && GetWindowThreadProcessId(popup, &mut pid)
                        == crate::ui_dispatch::current_thread_id()
                    && pid == std::process::id()
                    && GetClassNameW(popup, class.as_mut_ptr(), class.len() as i32) > 0
                    && class.starts_with(&wide("#32770"))
                    && GetWindowTextW(popup, caption.as_mut_ptr(), caption.len() as i32) > 0
                    && caption.starts_with(&wide(&title("win32")))
                {
                    PostMessageW(popup, WM_CLOSE, 0, 0);
                }
            }
        }
    }
}
