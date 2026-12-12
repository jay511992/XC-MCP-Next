//! Windows-only primitives owned by the concrete workspace adapter.
//!
//! This module is the single boundary for workspace-specific Win32/CRT FFI.

use std::sync::Arc;
use xcmcp_core::{ErrorKind, RetrySafety, ToolError};

#[cfg(windows)]
use std::ffi::OsStr;

fn unavailable(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}

#[cfg(windows)]
fn remove_created_directory_after_failure(
    path: &std::path::Path,
    original: ToolError,
) -> ToolError {
    match std::fs::remove_dir(path) {
        Ok(()) => original,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => original,
        Err(error) => ToolError::new(
            original.kind,
            format!(
                "{}; failed junction directory remains at {}: {error}",
                original.message,
                path.display()
            ),
            RetrySafety::OutcomeUnknown,
        ),
    }
}

/// A Windows job object used only for a child process created by the workspace
/// adapter. Closing its handle kills the complete attached process tree.
#[cfg(windows)]
pub struct ProcessTree {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for ProcessTree {}
#[cfg(windows)]
unsafe impl Sync for ProcessTree {}

#[cfg(windows)]
impl ProcessTree {
    pub fn attach(process_id: u32) -> Result<Arc<Self>, ToolError> {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        // SAFETY: Null creates an unnamed, current-process-owned job object.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(unavailable("Windows could not create a process job"));
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` has the exact API-defined structure and size.
        let configured = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            // SAFETY: `job` is a handle returned by CreateJobObjectW.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(job) };
            return Err(unavailable("Windows could not configure the process job"));
        }
        // SAFETY: We request only access required to assign/terminate this
        // process. The PID came directly from the child we just spawned.
        let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, process_id) };
        if process.is_null() {
            // SAFETY: `job` is still owned here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(job) };
            return Err(unavailable(
                "Windows could not open the owned child process",
            ));
        }
        // SAFETY: Both handles are valid and belong to the adapter's child/job.
        let assigned = unsafe { AssignProcessToJobObject(job, process) };
        // SAFETY: `process` was returned by OpenProcess.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
        if assigned == 0 {
            // SAFETY: `job` is still owned here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(job) };
            return Err(unavailable(
                "Windows could not attach the owned child to its job",
            ));
        }
        Ok(Arc::new(Self { handle: job }))
    }

    pub fn terminate(&self) -> Result<(), ToolError> {
        // SAFETY: The job is retained for this call and owns only this adapter's
        // spawned process tree.
        if unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.handle, 1) }
            == 0
        {
            return Err(unavailable(
                "Windows could not terminate the owned process tree",
            ));
        }
        Ok(())
    }
}

/// Set a directory junction created inside the adapter's private IDE copy.
#[cfg(windows)]
pub fn create_junction(link: &std::path::Path, target: &std::path::Path) -> Result<(), ToolError> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let destination = std::fs::canonicalize(target)
        .map_err(|_| unavailable("Private IDE junction target cannot be resolved"))?;
    let destination_text = destination.to_string_lossy();
    if destination_text.starts_with("\\\\") {
        return Err(unavailable("UNC junction targets are unsupported"));
    }
    let link_wide = nul_terminated_os(link.as_os_str());
    let destination_wide = nul_terminated_os(destination.as_os_str());
    // SAFETY: The path is an owned private-session path and must not already exist.
    if unsafe { CreateDirectoryW(link_wide.as_ptr(), std::ptr::null()) } == 0 {
        return Err(unavailable(
            "Private IDE junction directory cannot be created",
        ));
    }
    let handle: HANDLE = unsafe {
        CreateFileW(
            link_wide.as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(remove_created_directory_after_failure(
            link,
            unavailable("Private IDE junction cannot be opened"),
        ));
    }

    let substitute = format!("\\??\\{}", destination_text);
    let substitute_wide = substitute.encode_utf16().collect::<Vec<_>>();
    let mut bytes = Vec::new();
    let name_bytes = (substitute_wide.len() + 1 + destination_wide.len()) * 2;
    let data_length = 8 + name_bytes;
    bytes.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    bytes.extend_from_slice(&(data_length as u16).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&((substitute_wide.len() * 2) as u16).to_le_bytes());
    bytes.extend_from_slice(&(((substitute_wide.len() + 1) * 2) as u16).to_le_bytes());
    bytes.extend_from_slice(&(((destination_wide.len() - 1) * 2) as u16).to_le_bytes());
    for unit in substitute_wide {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    for unit in destination_wide
        .iter()
        .take(destination_wide.len().saturating_sub(1))
    {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    let mut returned = 0u32;
    // SAFETY: The buffer matches the mount-point reparse structure and the
    // handle refers to the just-created directory link, not its target.
    let applied = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    } != 0;
    // SAFETY: `handle` was returned by CreateFileW above.
    unsafe { CloseHandle(handle) };
    if !applied {
        return Err(remove_created_directory_after_failure(
            link,
            unavailable("Private IDE junction could not be created"),
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn remove_junction(link: &std::path::Path) -> Result<(), ToolError> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, RemoveDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, INVALID_FILE_ATTRIBUTES,
    };

    let path = nul_terminated_os(link.as_os_str());
    // SAFETY: The path points to a nul-terminated string.
    let attributes = unsafe { GetFileAttributesW(path.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES || attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Err(unavailable(
            "Refusing to remove a non-junction private path",
        ));
    }
    // SAFETY: This removes the reparse-point directory entry itself, not its target.
    if unsafe { RemoveDirectoryW(path.as_ptr()) } == 0 {
        return Err(unavailable("Private IDE junction could not be removed"));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn create_junction(
    _link: &std::path::Path,
    _target: &std::path::Path,
) -> Result<(), ToolError> {
    Err(unavailable(
        "Windows directory junctions are unavailable on this platform",
    ))
}

#[cfg(not(windows))]
pub fn remove_junction(_link: &std::path::Path) -> Result<(), ToolError> {
    Err(unavailable(
        "Windows directory junctions are unavailable on this platform",
    ))
}

/// Make a loopback-only HTTP request to the MCP endpoint of a private IDE.
pub fn private_http_request(
    port: u16,
    path: &str,
    instance_id: &str,
    body: Option<&[u8]>,
    timeout_ms: u32,
) -> Result<Vec<u8>, ToolError> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Networking::WinHttp::{
            WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
            WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
            WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_NO_PROXY,
            WINHTTP_DISABLE_REDIRECTS, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
            WINHTTP_QUERY_STATUS_CODE,
        };

        struct HttpHandle(*mut std::ffi::c_void);
        impl Drop for HttpHandle {
            fn drop(&mut self) {
                // SAFETY: WinHTTP owns each handle wrapped here.
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
        let agent = nul_terminated("XC-MCP-Native/1.4");
        let host = nul_terminated("127.0.0.1");
        let path_wide = nul_terminated(path);
        let method = nul_terminated(if body.is_some() { "POST" } else { "GET" });
        let headers = nul_terminated(&format!(
            "Content-Type: application/json\r\nAccept: application/json\r\n{}",
            if instance_id.is_empty() {
                String::new()
            } else {
                format!("X-XC-Instance: {instance_id}\r\n")
            }
        ));
        // SAFETY: All strings are nul-terminated and WinHTTP handles are closed
        // through HttpHandle on both success and failure paths.
        let session = HttpHandle(unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        });
        if session.0.is_null() {
            return Err(unavailable(&format!(
                "Private IDE HTTP open failed: {}",
                unsafe { GetLastError() }
            )));
        }
        let timeout = timeout_ms.min(i32::MAX as u32) as i32;
        // SAFETY: The session handle is valid and retained for the request.
        if unsafe { WinHttpSetTimeouts(session.0, 1000, 1000, timeout, timeout) } == 0 {
            return Err(unavailable("Private IDE HTTP timeout setup failed"));
        }
        // SAFETY: The session is valid; endpoint is strictly loopback.
        let connection = HttpHandle(unsafe { WinHttpConnect(session.0, host.as_ptr(), port, 0) });
        if connection.0.is_null() {
            return Err(unavailable("Private IDE loopback connection failed"));
        }
        // SAFETY: The path and method are nul-terminated; no redirect or
        // external host is accepted for this local private endpoint.
        let request = HttpHandle(unsafe {
            WinHttpOpenRequest(
                connection.0,
                method.as_ptr(),
                path_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        });
        if request.0.is_null() {
            return Err(unavailable("Private IDE HTTP request could not be created"));
        }
        let disabled = WINHTTP_DISABLE_REDIRECTS;
        // SAFETY: `disabled` is the API-defined option value.
        if unsafe {
            WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&disabled as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        } == 0
        {
            return Err(unavailable("Private IDE HTTP redirect protection failed"));
        }
        let (body_ptr, body_length) = match body {
            Some(body) => (
                if body.is_empty() {
                    std::ptr::null()
                } else {
                    body.as_ptr().cast()
                },
                u32::try_from(body.len())
                    .map_err(|_| unavailable("Private IDE request body is too large"))?,
            ),
            None => (std::ptr::null(), 0),
        };
        // SAFETY: Request strings/body remain alive through this synchronous call.
        if unsafe {
            WinHttpSendRequest(
                request.0,
                headers.as_ptr(),
                headers.len().saturating_sub(1) as u32,
                body_ptr,
                body_length,
                body_length,
                0,
            )
        } == 0
            || unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) } == 0
        {
            return Err(unavailable(&format!(
                "Private IDE HTTP exchange failed: {}",
                unsafe { GetLastError() }
            )));
        }
        let mut status = 0u32;
        let mut status_size = std::mem::size_of::<u32>() as u32;
        // SAFETY: `status` is writable and the query requests a numeric status.
        if unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status as *mut u32).cast(),
                &mut status_size,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(unavailable("Private IDE HTTP status could not be read"));
        }
        if status != 200 {
            return Err(unavailable(&format!("Private IDE HTTP status {status}")));
        }
        let mut response = Vec::new();
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let mut received = 0u32;
            // SAFETY: The output buffer is writable and request remains valid.
            if unsafe {
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut received,
                )
            } == 0
            {
                return Err(unavailable("Private IDE HTTP response read failed"));
            }
            if received == 0 {
                return Ok(response);
            }
            if response.len() + received as usize > 16 * 1024 * 1024 {
                return Err(unavailable("Private IDE response exceeds 16 MiB"));
            }
            response.extend_from_slice(&buffer[..received as usize]);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (port, path, instance_id, body, timeout_ms);
        Err(unavailable(
            "Private IDE HTTP is unavailable on this platform",
        ))
    }
}

/// Private window-station desktop for runtime checks. It is never switched into
/// the user's visible desktop.
#[cfg(windows)]
pub struct PrivateDesktop {
    handle: windows_sys::Win32::System::StationsAndDesktops::HDESK,
    name: String,
    token: String,
}

#[cfg(windows)]
unsafe impl Send for PrivateDesktop {}
#[cfg(windows)]
unsafe impl Sync for PrivateDesktop {}

#[cfg(windows)]
impl PrivateDesktop {
    pub fn create() -> Result<Self, ToolError> {
        use windows_sys::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };
        use windows_sys::Win32::System::StationsAndDesktops::{
            CreateDesktopW, DESKTOP_CREATEWINDOW, DESKTOP_ENUMERATE, DESKTOP_READOBJECTS,
            DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS,
        };

        let mut random = [0u8; 16];
        // SAFETY: `random` is a writable 16-byte buffer and the null algorithm
        // selects Windows' system-preferred cryptographic RNG.
        if unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                random.as_mut_ptr(),
                random.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } < 0
        {
            return Err(unavailable(
                "Windows could not create a private desktop token",
            ));
        }
        let token = random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let name = format!("xcide-test-{token}");
        let name_wide = nul_terminated(&name);
        // SAFETY: The desktop name is nul-terminated; other optional pointers
        // are null, and the handle is uniquely owned by this value.
        let handle = unsafe {
            CreateDesktopW(
                name_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                DESKTOP_CREATEWINDOW
                    | DESKTOP_ENUMERATE
                    | DESKTOP_READOBJECTS
                    | DESKTOP_WRITEOBJECTS
                    | DESKTOP_SWITCHDESKTOP,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(unavailable("Windows could not create a private desktop"));
        }
        Ok(Self {
            handle,
            name,
            token,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

#[cfg(windows)]
impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        // SAFETY: This value uniquely owns the handle returned by CreateDesktopW.
        unsafe { windows_sys::Win32::System::StationsAndDesktops::CloseDesktop(self.handle) };
    }
}

#[cfg(windows)]
#[derive(Clone, Debug)]
pub struct DesktopWindow {
    pub handle: isize,
    pub title: String,
}

#[cfg(windows)]
impl PrivateDesktop {
    pub fn windows(&self, process_id: u32) -> Result<Vec<DesktopWindow>, ToolError> {
        use windows_sys::Win32::System::StationsAndDesktops::EnumDesktopWindows;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, GW_OWNER,
        };

        struct State {
            process_id: u32,
            windows: Vec<DesktopWindow>,
        }
        unsafe extern "system" fn collect(
            window: windows_sys::Win32::Foundation::HWND,
            parameter: isize,
        ) -> i32 {
            // SAFETY: `parameter` points to the stack State passed to the
            // synchronous EnumDesktopWindows call below.
            let state = unsafe { &mut *(parameter as *mut State) };
            let mut process_id = 0;
            // SAFETY: `window` is provided by EnumDesktopWindows.
            let _ = unsafe { GetWindowThreadProcessId(window, &mut process_id) };
            if process_id != state.process_id
                || unsafe { IsWindowVisible(window) } == 0
                || !unsafe { GetWindow(window, GW_OWNER) }.is_null()
            {
                return 1;
            }
            let mut title = vec![0u16; 4096];
            // SAFETY: `title` is writable for the supplied UTF-16 capacity.
            let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
            title.truncate(length.max(0) as usize);
            state.windows.push(DesktopWindow {
                handle: window as isize,
                title: String::from_utf16_lossy(&title),
            });
            1
        }

        let mut state = State {
            process_id,
            windows: Vec::new(),
        };
        let mut enumeration_error = false;
        let selected = self.with_selected_thread(|| {
            // SAFETY: The callback and State remain alive for the entire
            // synchronous enumeration; the desktop handle is retained by self.
            if unsafe {
                EnumDesktopWindows(
                    self.handle,
                    Some(collect),
                    (&mut state as *mut State) as isize,
                )
            } == 0
            {
                enumeration_error = true;
            }
            Ok(())
        });
        selected?;
        if enumeration_error {
            return Err(unavailable(
                "Windows could not enumerate the private desktop",
            ));
        }
        Ok(state.windows)
    }

    pub fn client_size(&self, window: isize, process_id: u32) -> Result<(i32, i32), ToolError> {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

        self.with_selected_thread(|| {
            let window = window as windows_sys::Win32::Foundation::HWND;
            if !self.owns_window(window, process_id) {
                return Err(unavailable("Target window no longer belongs to this run"));
            }
            let mut rectangle = RECT::default();
            // SAFETY: `rectangle` is writable and `window` was just verified.
            if unsafe { GetClientRect(window, &mut rectangle) } == 0 {
                return Err(unavailable("Windows could not read target client bounds"));
            }
            Ok((
                rectangle.right - rectangle.left,
                rectangle.bottom - rectangle.top,
            ))
        })
    }

    pub fn window_title(&self, window: isize, process_id: u32) -> Result<String, ToolError> {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;

        self.with_selected_thread(|| {
            let window = window as windows_sys::Win32::Foundation::HWND;
            if !self.owns_window(window, process_id) {
                return Err(unavailable("Target window no longer belongs to this run"));
            }
            let mut title = vec![0u16; 4096];
            // SAFETY: `title` is writable for the supplied UTF-16 capacity.
            let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
            title.truncate(length.max(0) as usize);
            Ok(String::from_utf16_lossy(&title))
        })
    }

    pub fn post_close(&self, window: isize, process_id: u32) -> Result<(), ToolError> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

        self.with_selected_thread(|| {
            let window = window as windows_sys::Win32::Foundation::HWND;
            if !self.owns_window(window, process_id) {
                return Err(unavailable("Target window no longer belongs to this run"));
            }
            // SAFETY: The verified window belongs to the adapter-owned child.
            if unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
                return Err(unavailable("Windows could not close the target window"));
            }
            Ok(())
        })
    }

    pub fn send_copydata(
        &self,
        window: isize,
        process_id: u32,
        data_id: usize,
        payload: &mut [u8],
        timeout_ms: u32,
    ) -> Result<usize, ToolError> {
        use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT, WM_COPYDATA,
        };

        self.with_selected_thread(|| {
            let window = window as windows_sys::Win32::Foundation::HWND;
            if !self.owns_window(window, process_id) {
                return Err(unavailable("Target window no longer belongs to this run"));
            }
            let mut copy = COPYDATASTRUCT {
                dwData: data_id,
                cbData: u32::try_from(payload.len())
                    .map_err(|_| unavailable("Runtime automation request is too large"))?,
                lpData: payload.as_mut_ptr().cast(),
            };
            let mut answer = 0usize;
            // SAFETY: COPYDATASTRUCT and payload remain alive for this bounded
            // synchronous send; the message target belongs to the owned child.
            if unsafe {
                SendMessageTimeoutW(
                    window,
                    WM_COPYDATA,
                    0,
                    (&mut copy as *mut COPYDATASTRUCT) as isize,
                    SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT | SMTO_BLOCK,
                    timeout_ms,
                    &mut answer,
                )
            } == 0
            {
                return Err(unavailable("Native automation bridge rejected the request"));
            }
            Ok(answer)
        })
    }

    fn owns_window(&self, window: windows_sys::Win32::Foundation::HWND, process_id: u32) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};

        let mut owner = 0;
        // SAFETY: The value came from an enumerated target window and is
        // validated before any message or window operation is sent.
        unsafe {
            IsWindow(window) != 0
                && GetWindowThreadProcessId(window, &mut owner) != 0
                && owner == process_id
        }
    }

    fn with_selected_thread<T>(
        &self,
        operation: impl FnOnce() -> Result<T, ToolError> + Send,
    ) -> Result<T, ToolError>
    where
        T: Send,
    {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let previous = unsafe {
                        windows_sys::Win32::System::StationsAndDesktops::GetThreadDesktop(
                            windows_sys::Win32::System::Threading::GetCurrentThreadId(),
                        )
                    };
                    if previous.is_null()
                        || unsafe {
                            windows_sys::Win32::System::StationsAndDesktops::SetThreadDesktop(
                                self.handle,
                            )
                        } == 0
                    {
                        return Err(unavailable("Windows could not select the private desktop"));
                    }
                    let result = operation();
                    let restored = unsafe {
                        windows_sys::Win32::System::StationsAndDesktops::SetThreadDesktop(previous)
                    } != 0;
                    if restored {
                        result
                    } else {
                        Err(unavailable("Windows could not restore the worker desktop"))
                    }
                })
                .join()
                .map_err(|_| unavailable("Private desktop worker thread panicked"))?
        })
    }
}

#[cfg(not(windows))]
#[derive(Clone, Debug)]
pub struct DesktopWindow {
    pub handle: isize,
    pub title: String,
}

#[cfg(not(windows))]
impl PrivateDesktop {
    pub fn windows(&self, _process_id: u32) -> Result<Vec<DesktopWindow>, ToolError> {
        Err(unavailable(
            "Private Windows desktops are unavailable on this platform",
        ))
    }
    pub fn client_size(&self, _window: isize, _process_id: u32) -> Result<(i32, i32), ToolError> {
        Err(unavailable(
            "Private Windows desktops are unavailable on this platform",
        ))
    }
    pub fn window_title(&self, _window: isize, _process_id: u32) -> Result<String, ToolError> {
        Err(unavailable(
            "Private Windows desktops are unavailable on this platform",
        ))
    }
    pub fn post_close(&self, _window: isize, _process_id: u32) -> Result<(), ToolError> {
        Err(unavailable(
            "Private Windows desktops are unavailable on this platform",
        ))
    }
    pub fn send_copydata(
        &self,
        _window: isize,
        _process_id: u32,
        _data_id: usize,
        _payload: &mut [u8],
        _timeout_ms: u32,
    ) -> Result<usize, ToolError> {
        Err(unavailable(
            "Private Windows desktops are unavailable on this platform",
        ))
    }
}

#[cfg(not(windows))]
pub struct PrivateDesktop;

#[cfg(not(windows))]
impl PrivateDesktop {
    pub fn create() -> Result<Self, ToolError> {
        Err(unavailable(
            "Private Windows desktops are unavailable on this platform",
        ))
    }

    pub fn name(&self) -> &str {
        ""
    }

    pub fn token(&self) -> &str {
        ""
    }
}

/// A child created suspended, assigned to an owned job, then resumed. Debug
/// events are handled on the caller thread so OutputDebugString and exceptions
/// are observed without attaching to unrelated processes.
#[cfg(windows)]
pub struct OwnedChild {
    process: windows_sys::Win32::Foundation::HANDLE,
    thread: windows_sys::Win32::Foundation::HANDLE,
    pid: u32,
    tree: Arc<ProcessTree>,
    debug: bool,
    exited: bool,
    terminated: bool,
    unhandled_exception: bool,
    initial_breakpoint: bool,
    exit_code: u32,
    debug_output: String,
    pipes: Option<(std::fs::File, std::fs::File)>,
}

#[cfg(windows)]
unsafe impl Send for OwnedChild {}

#[cfg(windows)]
fn close_if_valid(handle: windows_sys::Win32::Foundation::HANDLE) {
    if !handle.is_null() {
        // SAFETY: Every call site passes a handle returned by a Windows API and
        // transfers ownership exactly once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
    }
}

#[cfg(windows)]
fn nul_terminated(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn nul_terminated_os(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn quote_wide(value: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let mut quoted = vec![b'"' as u16];
    let mut backslashes = 0usize;
    for unit in value.encode_wide() {
        if unit == b'\\' as u16 {
            backslashes += 1;
            continue;
        }
        if unit == b'"' as u16 {
            quoted.extend(std::iter::repeat(b'\\' as u16).take(backslashes * 2 + 1));
        } else {
            quoted.extend(std::iter::repeat(b'\\' as u16).take(backslashes));
        }
        quoted.push(unit);
        backslashes = 0;
    }
    quoted.extend(std::iter::repeat(b'\\' as u16).take(backslashes * 2));
    quoted.push(b'"' as u16);
    quoted
}

#[cfg(windows)]
fn environment_block(overrides: &[(String, std::ffi::OsString)]) -> Result<Vec<u16>, ToolError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Environment::{
        FreeEnvironmentStringsW, GetEnvironmentStringsW,
    };

    let raw = unsafe { GetEnvironmentStringsW() };
    if raw.is_null() {
        return Err(unavailable("Windows could not read the environment"));
    }
    let mut entries: Vec<(Vec<u16>, Vec<u16>)> = Vec::new();
    // SAFETY: GetEnvironmentStringsW returns a double-null-terminated block.
    unsafe {
        let mut cursor = raw;
        while *cursor != 0 {
            let mut length = 0usize;
            while *cursor.add(length) != 0 {
                length += 1;
            }
            let item = std::slice::from_raw_parts(cursor, length);
            let separator = item
                .iter()
                .enumerate()
                .skip(usize::from(item.first() == Some(&(b'=' as u16))))
                .find_map(|(index, unit)| (*unit == b'=' as u16).then_some(index));
            if let Some(separator) = separator {
                entries.push((item[..separator].to_vec(), item[separator + 1..].to_vec()));
            }
            cursor = cursor.add(length + 1);
        }
        FreeEnvironmentStringsW(raw);
    }

    for (key, value) in overrides {
        if key.is_empty() || key.contains(['=', '\0']) || value.encode_wide().any(|unit| unit == 0)
        {
            return Err(unavailable("Windows environment override is invalid"));
        }
        let key_wide = key.encode_utf16().collect::<Vec<_>>();
        let value_wide = value.encode_wide().collect::<Vec<_>>();
        if let Some((_, existing)) = entries
            .iter_mut()
            .find(|(name, _)| String::from_utf16_lossy(name).eq_ignore_ascii_case(key))
        {
            *existing = value_wide;
        } else {
            entries.push((key_wide, value_wide));
        }
    }

    entries.sort_by_key(|(name, _)| String::from_utf16_lossy(name).to_lowercase());
    let mut block = Vec::new();
    for (name, value) in entries {
        block.extend(name);
        block.push(b'=' as u16);
        block.extend(value);
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(windows)]
fn decode_acp(input: &[u8]) -> Result<String, ToolError> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};

    if input.is_empty() {
        return Ok(String::new());
    }
    let length = i32::try_from(input.len())
        .map_err(|_| unavailable("Windows debug output exceeds the conversion limit"))?;
    // SAFETY: The first call only asks Windows to size the result.
    let needed =
        unsafe { MultiByteToWideChar(CP_ACP, 0, input.as_ptr(), length, std::ptr::null_mut(), 0) };
    if needed <= 0 {
        return Err(unavailable("Windows could not decode child debug output"));
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` is writable for `needed` code units.
    let written = unsafe {
        MultiByteToWideChar(CP_ACP, 0, input.as_ptr(), length, wide.as_mut_ptr(), needed)
    };
    if written != needed {
        return Err(unavailable(
            "Windows returned incomplete child debug output",
        ));
    }
    Ok(String::from_utf16_lossy(&wide))
}

/// Emit a process-local debug string for isolated runtime fixtures.
#[cfg(windows)]
pub fn output_debug_string(text: &str) {
    let wide = nul_terminated(text);
    // SAFETY: `wide` is a valid nul-terminated UTF-16 string.
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::OutputDebugStringW(wide.as_ptr()) };
}

#[cfg(windows)]
impl OwnedChild {
    pub fn spawn(
        executable: &std::path::Path,
        arguments: &[String],
        working_directory: &std::path::Path,
        desktop: &str,
        environment: &[(String, std::ffi::OsString)],
        debug: bool,
        capture_output: bool,
    ) -> Result<Self, ToolError> {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HANDLE_FLAG_INHERIT};
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::System::Pipes::CreatePipe;
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, ResumeThread, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
            DEBUG_ONLY_THIS_PROCESS, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
            STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let executable_wide = nul_terminated_os(executable.as_os_str());
        let working_wide = nul_terminated_os(working_directory.as_os_str());
        let desktop_wide = nul_terminated(desktop);
        let mut command = quote_wide(executable.as_os_str());
        for argument in arguments {
            command.push(' ' as u16);
            command.extend(quote_wide(OsStr::new(argument)));
        }
        command.push(0);
        let mut environment_block = environment_block(environment)?;

        let mut stdout_read: HANDLE = std::ptr::null_mut();
        let mut stdout_write: HANDLE = std::ptr::null_mut();
        let mut stderr_read: HANDLE = std::ptr::null_mut();
        let mut stderr_write: HANDLE = std::ptr::null_mut();
        if capture_output {
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: std::ptr::null_mut(),
                bInheritHandle: 1,
            };
            // SAFETY: Handle outputs and the initialized attributes live through
            // each CreatePipe call. Writer handles inherit; parent readers do not.
            if unsafe { CreatePipe(&mut stdout_read, &mut stdout_write, &attributes, 0) } == 0
                || unsafe { CreatePipe(&mut stderr_read, &mut stderr_write, &attributes, 0) } == 0
            {
                close_if_valid(stdout_read);
                close_if_valid(stdout_write);
                close_if_valid(stderr_read);
                close_if_valid(stderr_write);
                return Err(unavailable("Windows could not create runtime output pipes"));
            }
            // SAFETY: Read ends are valid handles returned by CreatePipe.
            if unsafe {
                windows_sys::Win32::Foundation::SetHandleInformation(
                    stdout_read,
                    HANDLE_FLAG_INHERIT,
                    0,
                )
            } == 0
                || unsafe {
                    windows_sys::Win32::Foundation::SetHandleInformation(
                        stderr_read,
                        HANDLE_FLAG_INHERIT,
                        0,
                    )
                } == 0
            {
                close_if_valid(stdout_read);
                close_if_valid(stdout_write);
                close_if_valid(stderr_read);
                close_if_valid(stderr_write);
                return Err(unavailable(
                    "Windows could not isolate runtime output pipes",
                ));
            }
        }

        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop_wide.as_ptr() as *mut u16,
            dwFlags: STARTF_USESHOWWINDOW
                | if capture_output {
                    STARTF_USESTDHANDLES
                } else {
                    0
                },
            wShowWindow: SW_SHOWNORMAL as u16,
            hStdOutput: stdout_write,
            hStdError: stderr_write,
            ..STARTUPINFOW::default()
        };
        let mut information = PROCESS_INFORMATION::default();
        let flags = CREATE_SUSPENDED
            | CREATE_UNICODE_ENVIRONMENT
            | if debug { DEBUG_ONLY_THIS_PROCESS } else { 0 };

        // STARTUPINFOW's handle list is restricted to the two pipe writers;
        // this avoids leaking other inheritable service handles into a child.
        let mut attribute_storage = Vec::<usize>::new();
        if capture_output {
            use windows_sys::Win32::System::Threading::{
                DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
                UpdateProcThreadAttribute, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW,
            };
            let mut required = 0usize;
            // SAFETY: The first call only reports the storage size for one attribute.
            unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut required) };
            if required == 0 {
                close_if_valid(stdout_read);
                close_if_valid(stdout_write);
                close_if_valid(stderr_read);
                close_if_valid(stderr_write);
                return Err(unavailable(
                    "Windows could not size the process handle list",
                ));
            }
            attribute_storage.resize(required.div_ceil(std::mem::size_of::<usize>()), 0);
            let attribute_list = attribute_storage.as_mut_ptr().cast();
            // SAFETY: The aligned buffer has the size returned by Windows and
            // remains alive until process creation completes.
            if unsafe { InitializeProcThreadAttributeList(attribute_list, 1, 0, &mut required) }
                == 0
            {
                close_if_valid(stdout_read);
                close_if_valid(stdout_write);
                close_if_valid(stderr_read);
                close_if_valid(stderr_write);
                return Err(unavailable(
                    "Windows could not initialize the process handle list",
                ));
            }
            let inherited = [stdout_write, stderr_write];
            // SAFETY: The handle list is initialized, and `inherited` remains
            // alive until CreateProcessW returns.
            if unsafe {
                UpdateProcThreadAttribute(
                    attribute_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    inherited.as_ptr().cast(),
                    std::mem::size_of_val(&inherited),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            } == 0
            {
                unsafe { DeleteProcThreadAttributeList(attribute_list) };
                close_if_valid(stdout_read);
                close_if_valid(stdout_write);
                close_if_valid(stderr_read);
                close_if_valid(stderr_write);
                return Err(unavailable(
                    "Windows could not restrict inherited process handles",
                ));
            }
            let mut extended = STARTUPINFOEXW {
                StartupInfo: startup,
                lpAttributeList: attribute_list,
            };
            extended.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            let created = unsafe {
                CreateProcessW(
                    executable_wide.as_ptr(),
                    command.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    flags | EXTENDED_STARTUPINFO_PRESENT,
                    environment_block.as_mut_ptr().cast(),
                    working_wide.as_ptr(),
                    &extended.StartupInfo,
                    &mut information,
                )
            };
            // SAFETY: The list was initialized and process creation is complete.
            unsafe { DeleteProcThreadAttributeList(attribute_list) };
            if created == 0 {
                close_if_valid(stdout_read);
                close_if_valid(stdout_write);
                close_if_valid(stderr_read);
                close_if_valid(stderr_write);
                return Err(unavailable(
                    "Windows could not launch the selected executable",
                ));
            }
        } else {
            let created = unsafe {
                CreateProcessW(
                    executable_wide.as_ptr(),
                    command.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    flags,
                    environment_block.as_mut_ptr().cast(),
                    working_wide.as_ptr(),
                    &startup,
                    &mut information,
                )
            };
            if created == 0 {
                return Err(unavailable(
                    "Windows could not launch the selected executable",
                ));
            }
        }

        // The parent must close its writer references or readers will never
        // observe EOF after the process tree exits.
        close_if_valid(stdout_write);
        close_if_valid(stderr_write);
        let tree = match ProcessTree::attach(information.dwProcessId) {
            Ok(tree) => tree,
            Err(error) => {
                // SAFETY: The process handle belongs to the suspended process
                // created above; no unrelated process is targeted.
                unsafe {
                    windows_sys::Win32::System::Threading::TerminateProcess(
                        information.hProcess,
                        1,
                    );
                    CloseHandle(information.hThread);
                    CloseHandle(information.hProcess);
                }
                close_if_valid(stdout_read);
                close_if_valid(stderr_read);
                return Err(error);
            }
        };
        // SAFETY: `hThread` is the primary thread of this suspended process.
        if unsafe { ResumeThread(information.hThread) } == u32::MAX {
            let _ = tree.terminate();
            unsafe {
                CloseHandle(information.hThread);
                CloseHandle(information.hProcess);
            }
            close_if_valid(stdout_read);
            close_if_valid(stderr_read);
            return Err(unavailable(
                "Windows could not resume the selected executable",
            ));
        }

        let pipes = if capture_output {
            use std::os::windows::io::FromRawHandle;

            // SAFETY: Ownership of the two read handles transfers to File; no
            // other value closes them after this point.
            Some(unsafe {
                (
                    std::fs::File::from_raw_handle(stdout_read),
                    std::fs::File::from_raw_handle(stderr_read),
                )
            })
        } else {
            None
        };
        Ok(Self {
            process: information.hProcess,
            thread: information.hThread,
            pid: information.dwProcessId,
            tree,
            debug,
            exited: false,
            terminated: false,
            unhandled_exception: false,
            initial_breakpoint: false,
            exit_code: windows_sys::Win32::Foundation::STILL_ACTIVE as u32,
            debug_output: String::new(),
            pipes,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn process_tree(&self) -> Arc<ProcessTree> {
        self.tree.clone()
    }

    pub fn take_pipes(&mut self) -> Result<(std::fs::File, std::fs::File), ToolError> {
        self.pipes
            .take()
            .ok_or_else(|| unavailable("Runtime output pipes are unavailable"))
    }

    pub fn pump(&mut self, timeout_ms: u32, collect_output: bool) -> Result<bool, ToolError> {
        use windows_sys::Win32::Foundation::{DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED};
        use windows_sys::Win32::System::Diagnostics::Debug::{
            ReadProcessMemory, WaitForDebugEventEx, CREATE_PROCESS_DEBUG_EVENT, DEBUG_EVENT,
            EXCEPTION_DEBUG_EVENT, EXIT_PROCESS_DEBUG_EVENT, LOAD_DLL_DEBUG_EVENT,
            OUTPUT_DEBUG_STRING_EVENT,
        };
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

        if self.exited {
            return Ok(true);
        }
        if !self.debug {
            // SAFETY: `process` is an owned process handle retained until Drop.
            let waited = unsafe { WaitForSingleObject(self.process, timeout_ms) };
            if waited == windows_sys::Win32::Foundation::WAIT_OBJECT_0 {
                let mut exit_code = 0;
                // SAFETY: The output pointer is valid and the process handle is owned.
                if unsafe { GetExitCodeProcess(self.process, &mut exit_code) } == 0 {
                    return Err(unavailable("Windows could not read the child exit code"));
                }
                self.exit_code = exit_code;
                self.exited = true;
            }
            return Ok(self.exited);
        }

        let mut event = DEBUG_EVENT::default();
        // SAFETY: `event` is writable for the API-defined DEBUG_EVENT size.
        if unsafe { WaitForDebugEventEx(&mut event, timeout_ms) } == 0 {
            return Ok(false);
        }
        let mut continuation = DBG_CONTINUE;
        let handled = (|| {
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => {
                    // SAFETY: The union member is valid for this event code.
                    let info = unsafe { event.u.CreateProcessInfo };
                    close_if_valid(info.hFile);
                }
                LOAD_DLL_DEBUG_EVENT => {
                    // SAFETY: The union member is valid for this event code.
                    let info = unsafe { event.u.LoadDll };
                    close_if_valid(info.hFile);
                }
                OUTPUT_DEBUG_STRING_EVENT if collect_output => {
                    // SAFETY: The union member is valid for this event code.
                    let info = unsafe { event.u.DebugString };
                    let size = usize::from(info.nDebugStringLength);
                    let mut bytes = vec![0u8; size];
                    let mut read = 0usize;
                    // SAFETY: The target address and process ID came from the
                    // debug event for this exact adapter-owned process.
                    let copied = unsafe {
                        ReadProcessMemory(
                            self.process,
                            info.lpDebugStringData.cast(),
                            bytes.as_mut_ptr().cast(),
                            size,
                            &mut read,
                        )
                    };
                    if copied == 0 && size != 0 {
                        return Err(unavailable("Windows could not read child debug output"));
                    }
                    bytes.truncate(read.min(bytes.len()));
                    let text = if info.fUnicode != 0 {
                        let wide = bytes
                            .chunks_exact(2)
                            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                            .take_while(|unit| *unit != 0)
                            .collect::<Vec<_>>();
                        String::from_utf16_lossy(&wide)
                    } else {
                        decode_acp(&bytes)?
                    };
                    if text.len() > 4 * 1024 * 1024 - self.debug_output.len() {
                        return Err(unavailable("Child debug output exceeds 4 MiB"));
                    }
                    self.debug_output.push_str(&text);
                }
                EXCEPTION_DEBUG_EVENT => {
                    // SAFETY: The union member is valid for this event code.
                    let info = unsafe { event.u.Exception };
                    let code = info.ExceptionRecord.ExceptionCode;
                    if !self.initial_breakpoint
                        && info.dwFirstChance != 0
                        && (code == windows_sys::Win32::Foundation::EXCEPTION_BREAKPOINT
                            || code == 0x4000_001f_u32 as i32)
                    {
                        self.initial_breakpoint = true;
                    } else {
                        continuation = DBG_EXCEPTION_NOT_HANDLED;
                        if info.dwFirstChance == 0 {
                            self.unhandled_exception = true;
                        }
                    }
                }
                EXIT_PROCESS_DEBUG_EVENT => {
                    // SAFETY: The union member is valid for this event code.
                    self.exit_code = unsafe { event.u.ExitProcess }.dwExitCode;
                    self.exited = true;
                }
                _ => {}
            }
            Ok::<(), ToolError>(())
        })();
        let continued = self.continue_event(&event, continuation);
        handled?;
        continued?;
        Ok(self.exited)
    }

    fn continue_event(
        &self,
        event: &windows_sys::Win32::System::Diagnostics::Debug::DEBUG_EVENT,
        status: windows_sys::Win32::Foundation::NTSTATUS,
    ) -> Result<(), ToolError> {
        // SAFETY: The event is the live debug event returned by WaitForDebugEventEx.
        if unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ContinueDebugEvent(
                event.dwProcessId,
                event.dwThreadId,
                status,
            )
        } == 0
        {
            return Err(unavailable(
                "Windows could not continue the child debug event",
            ));
        }
        Ok(())
    }

    pub fn terminate(&mut self) -> Result<(), ToolError> {
        if self.exited {
            return Ok(());
        }
        self.terminated = true;
        self.tree.terminate()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !self.exited && std::time::Instant::now() < deadline {
            self.pump(20, false)?;
        }
        if self.exited {
            Ok(())
        } else {
            Err(unavailable("Owned child did not exit within 5 seconds"))
        }
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    pub fn exit_code(&self) -> u32 {
        self.exit_code
    }

    pub fn terminated(&self) -> bool {
        self.terminated
    }

    pub fn unhandled_exception(&self) -> bool {
        self.unhandled_exception
    }

    pub fn debug_output(&self) -> &str {
        &self.debug_output
    }
}

#[cfg(windows)]
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.terminate();
        }
        // SAFETY: Both handles are owned by this process wrapper.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.thread);
            windows_sys::Win32::Foundation::CloseHandle(self.process);
        }
    }
}

#[cfg(not(windows))]
pub struct OwnedChild;

#[cfg(not(windows))]
impl OwnedChild {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        _executable: &std::path::Path,
        _arguments: &[String],
        _working_directory: &std::path::Path,
        _desktop: &str,
        _environment: &[(String, std::ffi::OsString)],
        _debug: bool,
        _capture_output: bool,
    ) -> Result<Self, ToolError> {
        Err(unavailable(
            "Owned Windows child processes are unavailable on this platform",
        ))
    }

    pub fn pid(&self) -> u32 {
        0
    }
    pub fn process_tree(&self) -> Arc<ProcessTree> {
        Arc::new(ProcessTree)
    }
    pub fn take_pipes(&mut self) -> Result<(std::fs::File, std::fs::File), ToolError> {
        Err(unavailable("Runtime output pipes are unavailable"))
    }
    pub fn pump(&mut self, _timeout_ms: u32, _collect_output: bool) -> Result<bool, ToolError> {
        Err(unavailable(
            "Owned Windows child processes are unavailable on this platform",
        ))
    }
    pub fn terminate(&mut self) -> Result<(), ToolError> {
        Err(unavailable(
            "Owned Windows child processes are unavailable on this platform",
        ))
    }
    pub fn exited(&self) -> bool {
        true
    }
    pub fn exit_code(&self) -> u32 {
        0
    }
    pub fn terminated(&self) -> bool {
        false
    }
    pub fn unhandled_exception(&self) -> bool {
        false
    }
    pub fn debug_output(&self) -> &str {
        ""
    }
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // SAFETY: The job handle is uniquely owned by this final Arc drop.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
    }
}

#[cfg(not(windows))]
pub struct ProcessTree;

#[cfg(not(windows))]
impl ProcessTree {
    pub fn attach(_process_id: u32) -> Result<Arc<Self>, ToolError> {
        Err(unavailable(
            "Owned process trees are unavailable on this platform",
        ))
    }

    pub fn terminate(&self) -> Result<(), ToolError> {
        Err(unavailable(
            "Owned process trees are unavailable on this platform",
        ))
    }
}

/// Decode GB18030 using the Windows implementation used by the original host.
pub fn decode_gb18030(input: &[u8]) -> Result<String, ToolError> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::MultiByteToWideChar;

        const GB18030: u32 = 54936;
        if input.is_empty() {
            return Ok(String::new());
        }
        let input_len = i32::try_from(input.len())
            .map_err(|_| unavailable("GB18030 text exceeds the Windows conversion limit"))?;
        // SAFETY: The input is an initialized byte slice and the first call only
        // asks Windows to size the output buffer.
        let needed = unsafe {
            MultiByteToWideChar(
                GB18030,
                0,
                input.as_ptr(),
                input_len,
                std::ptr::null_mut(),
                0,
            )
        };
        if needed <= 0 {
            return Err(unavailable("Windows could not decode GB18030 text"));
        }
        let mut output = vec![0u16; needed as usize];
        // SAFETY: `output` is writable for `needed` UTF-16 code units.
        let written = unsafe {
            MultiByteToWideChar(
                GB18030,
                0,
                input.as_ptr(),
                input_len,
                output.as_mut_ptr(),
                needed,
            )
        };
        if written != needed {
            return Err(unavailable("Windows returned incomplete GB18030 text"));
        }
        String::from_utf16(&output)
            .map_err(|_| unavailable("Windows returned invalid GB18030 UTF-16"))
    }
    #[cfg(not(windows))]
    {
        let _ = input;
        Err(unavailable("Windows GB18030 codec is unavailable"))
    }
}

/// Encode UTF-8 text to GB18030 without best-fit substitutions.
pub fn encode_gb18030(input: &str) -> Result<Vec<u8>, ToolError> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::WideCharToMultiByte;

        const GB18030: u32 = 54936;
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let wide = input.encode_utf16().collect::<Vec<_>>();
        let input_len = i32::try_from(wide.len())
            .map_err(|_| unavailable("GB18030 text exceeds the Windows conversion limit"))?;
        // SAFETY: `wide` is initialized, and this call only sizes the output.
        let needed = unsafe {
            WideCharToMultiByte(
                GB18030,
                0,
                wide.as_ptr(),
                input_len,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        if needed <= 0 {
            return Err(unavailable("Windows could not encode GB18030 text"));
        }
        let mut output = vec![0u8; needed as usize];
        // SAFETY: `output` is writable for `needed` bytes.
        let written = unsafe {
            WideCharToMultiByte(
                GB18030,
                0,
                wide.as_ptr(),
                input_len,
                output.as_mut_ptr(),
                needed,
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        if written != needed {
            return Err(unavailable("Windows returned incomplete GB18030 bytes"));
        }
        Ok(output)
    }
    #[cfg(not(windows))]
    {
        let _ = input;
        Err(unavailable("Windows GB18030 codec is unavailable"))
    }
}
