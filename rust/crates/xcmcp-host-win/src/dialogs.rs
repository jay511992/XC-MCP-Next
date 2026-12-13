//! Bounded, read-only snapshots of IDE error dialogs.
//!
//! Window enumeration runs on the requesting transport worker. Control and
//! XCGUI reads run only after the host adapter marshals them to the IDE UI
//! thread. Private XCGUI message-box storage is read only for the exact image
//! and instruction pattern documented by the C++ acceptance fixture.

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DialogDiagnostic {
    pub code: String,
    pub message: String,
    pub hwnd: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DialogRow {
    pub hwnd: String,
    pub pid: u32,
    pub class_name: String,
    pub source: String,
    pub title: String,
    pub text: String,
    pub readable: bool,
    pub truncated: bool,
    pub candidate: Option<bool>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DialogReadResult {
    pub ok: bool,
    pub complete: bool,
    pub pid: u32,
    pub count: usize,
    pub truncated: bool,
    pub dialogs: Vec<DialogRow>,
    pub errors: Vec<DialogDiagnostic>,
}

impl DialogReadResult {
    pub fn empty() -> Self {
        Self {
            ok: true,
            complete: true,
            pid: std::process::id(),
            count: 0,
            truncated: false,
            dialogs: Vec::new(),
            errors: Vec::new(),
        }
    }

    pub fn failure(code: &str, hwnd: Option<String>) -> Self {
        Self::from_parts(Vec::new(), vec![diagnostic(code, hwnd)])
    }

    pub(crate) fn from_parts(dialogs: Vec<DialogRow>, errors: Vec<DialogDiagnostic>) -> Self {
        let truncated = dialogs.iter().any(|row| row.truncated);
        let count = dialogs.len();
        Self {
            ok: errors.is_empty(),
            complete: errors.is_empty() && !truncated,
            pid: std::process::id(),
            count,
            truncated,
            dialogs,
            errors,
        }
    }
}

pub(crate) fn diagnostic(code: &str, hwnd: Option<String>) -> DialogDiagnostic {
    DialogDiagnostic {
        code: code.to_owned(),
        message: message(code),
        hwnd,
    }
}

fn message(code: &str) -> String {
    match code {
        "ui_timeout" => "IDE UI 未在 1800ms 内完成读取；没有返回过期正文".into(),
        "read_deadline" => "读取超过时间预算，快照不完整".into(),
        "window_disappeared" => "弹窗在读取过程中关闭、隐藏或句柄失效".into(),
        "ui_thread_unavailable" => "弹窗不属于已注册的 IDE UI 线程，未跨线程访问控件".into(),
        "reader_unavailable" => "IDE UI 读取窗口未初始化或已关闭".into(),
        "invalid_arguments" => "maxChars 必须是 128..65536 的整数；不接受其他参数".into(),
        "node_limit" => "控件节点超过安全上限，快照不完整".into(),
        "window_limit" => "候选弹窗超过 32 个，快照不完整".into(),
        "window_enumeration_failed" => "弹窗枚举失败".into(),
        "xcgui_api_unavailable" => "当前 XCGUI 缺少已验证的正文读取 API".into(),
        "xcgui_layout_unverified" => "XMsg 对象结构与已验证版本不符；拒绝读取私有正文".into(),
        "body_unavailable" => "识别到提示弹窗但取不到正文；未以标题冒充正文".into(),
        _ => format!("弹窗读取失败: {code}"),
    }
}

#[cfg(windows)]
pub(crate) mod win32 {
    use super::{diagnostic, DialogReadResult, DialogRow};
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::Instant;
    use xcmcp_core::{ToolContext, ToolError};

    #[cfg(test)]
    use std::time::SystemTime;

    type Hwnd = *mut c_void;
    type Hdesk = *mut c_void;
    type Hmodule = *mut c_void;
    type Bool = i32;
    type LongPtr = isize;
    type Lparam = isize;
    type Wparam = usize;

    const FALSE: Bool = 0;
    const TRUE: Bool = 1;
    const GW_OWNER: u32 = 4;
    const GWL_STYLE: i32 = -16;
    const GCLP_WNDPROC: i32 = -24;
    const WS_CHILD: usize = 0x4000_0000;
    const WS_POPUP: usize = 0x8000_0000;
    const WM_GETTEXT: u32 = 0x000D;
    const WM_GETTEXTLENGTH: u32 = 0x000E;
    const SS_TYPEMASK: usize = 0x1F;
    const SS_ICON: usize = 3;
    const SS_BITMAP: usize = 14;
    const SS_OWNERDRAW: usize = 13;
    const SS_BLACKRECT: usize = 4;
    const SS_GRAYRECT: usize = 5;
    const SS_WHITERECT: usize = 6;
    const SS_BLACKFRAME: usize = 7;
    const SS_GRAYFRAME: usize = 8;
    const SS_WHITEFRAME: usize = 9;
    const SS_ETCHEDHORZ: usize = 0x10;
    const SS_ETCHEDVERT: usize = 0x11;
    const SS_ETCHEDFRAME: usize = 0x12;
    const BS_TYPEMASK: usize = 0xF;
    const BS_PUSHBUTTON: usize = 0;
    const BS_DEFPUSHBUTTON: usize = 1;
    const BS_GROUPBOX: usize = 7;
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_GUARD: u32 = 0x100;
    const PAGE_NOACCESS: u32 = 0x01;
    const PAGE_READONLY: u32 = 0x02;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_WRITECOPY: u32 = 0x08;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
    const MODULE_FROM_ADDRESS: u32 = 0x4;
    const MODULE_UNCHANGED_REFCOUNT: u32 = 0x2;
    const MAX_WINDOWS: usize = 32;
    const MAX_NODES: usize = 512;
    const MAX_TEXT_UNITS: usize = 131_072;
    const VALID_XCG_TIMESTAMP: u32 = 0x69DD_049C;
    const VALID_XCG_IMAGE_SIZE: usize = 0x3A3000;
    const XCG_PRIVATE_MIN_RVA: usize = 0x33A5D0;
    const XCG_PRIVATE_MAX_RVA: usize = 0x33A5D4;
    const XCG_PRIVATE_REGISTRY_RVA: usize = 0x33A5C8;
    const XCG_MESSAGE_VTABLE_RVA: usize = 0x2DBA68;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
        fn GetModuleHandleW(name: *const u16) -> Hmodule;
        fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut Hmodule) -> Bool;
        fn GetProcAddress(module: Hmodule, name: *const i8) -> *mut c_void;
        fn ReadProcessMemory(
            process: *mut c_void,
            address: *const c_void,
            output: *mut c_void,
            size: usize,
            read: *mut usize,
        ) -> Bool;
        fn VirtualQuery(address: *const c_void, information: *mut c_void, length: usize) -> usize;
        fn GetTickCount64() -> u64;
        fn SetLastError(error: u32);
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumDesktopWindows(
            desktop: Hdesk,
            callback: Option<unsafe extern "system" fn(Hwnd, Lparam) -> Bool>,
            parameter: Lparam,
        ) -> Bool;
        fn GetThreadDesktop(thread_id: u32) -> Hdesk;
        fn GetWindowThreadProcessId(window: Hwnd, process_id: *mut u32) -> u32;
        fn GetWindowLongPtrW(window: Hwnd, index: i32) -> LongPtr;
        fn GetClassLongPtrW(window: Hwnd, index: i32) -> LongPtr;
        fn GetClassNameW(window: Hwnd, buffer: *mut u16, maximum: i32) -> i32;
        fn IsWindow(window: Hwnd) -> Bool;
        fn IsWindowVisible(window: Hwnd) -> Bool;
        fn IsWindowEnabled(window: Hwnd) -> Bool;
        fn GetWindow(window: Hwnd, command: u32) -> Hwnd;
        fn EnumChildWindows(
            parent: Hwnd,
            callback: Option<unsafe extern "system" fn(Hwnd, Lparam) -> Bool>,
            parameter: Lparam,
        ) -> Bool;
        fn SendMessageW(window: Hwnd, message: u32, wparam: Wparam, lparam: Lparam) -> isize;
    }

    #[repr(C)]
    struct MemoryBasicInformation {
        base_address: *mut c_void,
        allocation_base: *mut c_void,
        allocation_protect: u32,
        partition_id: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct Window {
        hwnd: usize,
        thread: u32,
        class_name: Vec<u16>,
    }

    #[derive(Clone, Default)]
    pub(crate) struct Discovery {
        pub(crate) windows: Vec<Window>,
        pub(crate) error: Option<String>,
    }

    #[derive(Default)]
    struct Inspection {
        matched: bool,
        truncated: bool,
        title: String,
        text: String,
        error: Option<String>,
    }

    #[derive(Default)]
    struct NativeChildren {
        text: Vec<usize>,
        nodes: usize,
        buttons: usize,
        interactive: bool,
        limited: bool,
    }

    #[derive(Clone, Copy)]
    struct XcgApi {
        module: usize,
        from_hwnd: usize,
        is_window: usize,
        is_element: usize,
        is_shape: usize,
        type_of: usize,
        base: usize,
        extended: usize,
        window_count: usize,
        window_child: usize,
        element_count: usize,
        element_child: usize,
        shown: usize,
        title: usize,
        shape_text: usize,
        read_only: usize,
        edit_text: usize,
    }

    impl XcgApi {
        fn load() -> Option<Self> {
            let module_name = wide_null("XCGUI.dll");
            // SAFETY: The NUL-terminated module name is valid for this lookup.
            let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
            if module.is_null() {
                return None;
            }
            let mut api = Self {
                module: module as usize,
                from_hwnd: export(module, "XC_hWindowFromHWnd")?,
                is_window: export(module, "XC_IsHWINDOW")?,
                is_element: export(module, "XC_IsHELE")?,
                is_shape: export(module, "XC_IsShape")?,
                type_of: export(module, "XObj_GetType")?,
                base: export(module, "XObj_GetTypeBase")?,
                extended: export(module, "XObj_GetTypeEx")?,
                window_count: export(module, "XWnd_GetChildCount")?,
                window_child: export(module, "XWnd_GetChildByIndex")?,
                element_count: export(module, "XEle_GetChildCount")?,
                element_child: export(module, "XEle_GetChildByIndex")?,
                shown: export(module, "XWidget_IsShow")?,
                title: export(module, "XWnd_GetTitle")?,
                shape_text: export(module, "XShapeText_GetText")?,
                read_only: 0,
                edit_text: 0,
            };
            // These two APIs are required only when a dialog contains an XC_EDIT.
            api.read_only = export(module, "XEdit_IsReadOnly").unwrap_or(0);
            api.edit_text = export(module, "XEdit_GetText_Temp").unwrap_or(0);
            Some(api)
        }

        fn base_available(self) -> bool {
            self.from_hwnd != 0
                && self.is_window != 0
                && self.is_element != 0
                && self.is_shape != 0
                && self.type_of != 0
                && self.base != 0
                && self.extended != 0
                && self.window_count != 0
                && self.window_child != 0
                && self.element_count != 0
                && self.element_child != 0
                && self.shown != 0
                && self.title != 0
                && self.shape_text != 0
        }

        fn is_valid_window(self, object: usize) -> bool {
            type Fn = unsafe extern "system" fn(*mut c_void) -> Bool;
            // SAFETY: `XC_IsHWINDOW` validates the window handle returned by
            // the same loaded XCGUI library's HWND conversion API.
            (unsafe { std::mem::transmute::<usize, Fn>(self.is_window)(object as *mut c_void) })
                != FALSE
        }

        fn is_valid_element(self, object: usize) -> bool {
            type Fn = unsafe extern "system" fn(*mut c_void) -> Bool;
            // SAFETY: `object` came from a live XCGUI child-enumeration API.
            (unsafe { std::mem::transmute::<usize, Fn>(self.is_element)(object as *mut c_void) })
                != FALSE
        }

        fn is_valid_shape(self, object: usize) -> bool {
            type Fn = unsafe extern "system" fn(*mut c_void) -> Bool;
            // SAFETY: `object` came from a live XCGUI child-enumeration API.
            (unsafe { std::mem::transmute::<usize, Fn>(self.is_shape)(object as *mut c_void) })
                != FALSE
        }

        fn is_valid_child(self, object: usize) -> bool {
            self.is_valid_element(object) || self.is_valid_shape(object)
        }

        unsafe fn window_object_from_hwnd(self, window: Hwnd) -> usize {
            type Fn = unsafe extern "system" fn(Hwnd) -> *mut c_void;
            // SAFETY: The XCGUI symbol has the measured `XC_hWindowFromHWnd`
            // WINAPI signature and the HWND belongs to the current process.
            unsafe { std::mem::transmute::<usize, Fn>(self.from_hwnd)(window) as usize }
        }

        unsafe fn type_of(self, object: usize) -> i32 {
            type Fn = unsafe extern "system" fn(*mut c_void) -> i32;
            // SAFETY: Callers validate this object with its public category
            // validator before asking XCGUI for its type.
            unsafe { std::mem::transmute::<usize, Fn>(self.type_of)(object as *mut c_void) }
        }

        unsafe fn base_of(self, object: usize) -> i32 {
            type Fn = unsafe extern "system" fn(*mut c_void) -> i32;
            // SAFETY: Callers validate this object with its public category
            // validator before asking XCGUI for its base type.
            unsafe { std::mem::transmute::<usize, Fn>(self.base)(object as *mut c_void) }
        }

        unsafe fn extended_of(self, object: usize) -> i32 {
            type Fn = unsafe extern "system" fn(*mut c_void) -> i32;
            // SAFETY: Callers validate this object with its public category
            // validator before asking XCGUI for its extended type.
            unsafe { std::mem::transmute::<usize, Fn>(self.extended)(object as *mut c_void) }
        }

        unsafe fn child_count(self, window: usize) -> i32 {
            type Fn = unsafe extern "system" fn(*mut c_void) -> i32;
            // SAFETY: `window` is a validated XCGUI window object.
            unsafe { std::mem::transmute::<usize, Fn>(self.window_count)(window as *mut c_void) }
        }

        unsafe fn window_child(self, window: usize, index: i32) -> usize {
            type Fn = unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void;
            // SAFETY: `window` is valid and `index` is below its measured count.
            unsafe {
                std::mem::transmute::<usize, Fn>(self.window_child)(window as *mut c_void, index)
                    as usize
            }
        }

        unsafe fn element_count_of(self, element: usize) -> i32 {
            type Fn = unsafe extern "system" fn(*mut c_void) -> i32;
            // SAFETY: `element` is a validated XCGUI element object.
            unsafe { std::mem::transmute::<usize, Fn>(self.element_count)(element as *mut c_void) }
        }

        unsafe fn element_child(self, element: usize, index: i32) -> usize {
            type Fn = unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void;
            // SAFETY: `element` is valid and `index` is below its measured count.
            unsafe {
                std::mem::transmute::<usize, Fn>(self.element_child)(element as *mut c_void, index)
                    as usize
            }
        }

        unsafe fn is_shown(self, object: usize) -> bool {
            type Fn = unsafe extern "system" fn(*mut c_void) -> Bool;
            // SAFETY: The object passed its public XCGUI validator for its
            // window, element, or shape category.
            unsafe { std::mem::transmute::<usize, Fn>(self.shown)(object as *mut c_void) != FALSE }
        }

        unsafe fn window_title(self, object: usize) -> usize {
            type Fn = unsafe extern "system" fn(*mut c_void) -> *const u16;
            // SAFETY: `object` is a validated XCGUI window object.
            unsafe { std::mem::transmute::<usize, Fn>(self.title)(object as *mut c_void) as usize }
        }

        unsafe fn shape_text_value(self, object: usize) -> usize {
            type Fn = unsafe extern "system" fn(*mut c_void) -> *const u16;
            // SAFETY: `object` is a validated XCGUI shape-text object.
            unsafe {
                std::mem::transmute::<usize, Fn>(self.shape_text)(object as *mut c_void) as usize
            }
        }

        unsafe fn edit_read_only(self, object: usize) -> bool {
            type Fn = unsafe extern "system" fn(*mut c_void) -> Bool;
            // SAFETY: `object` is a validated XCGUI edit object.
            unsafe {
                std::mem::transmute::<usize, Fn>(self.read_only)(object as *mut c_void) != FALSE
            }
        }

        unsafe fn edit_text_value(self, object: usize) -> usize {
            type Fn = unsafe extern "system" fn(*mut c_void) -> *const u16;
            // SAFETY: `object` is a validated XCGUI edit object.
            unsafe {
                std::mem::transmute::<usize, Fn>(self.edit_text)(object as *mut c_void) as usize
            }
        }
    }

    #[derive(Clone, Copy)]
    struct XcgRegistry {
        minimum: usize,
        maximum: usize,
        objects: usize,
    }

    impl XcgRegistry {
        fn from_values(minimum: usize, maximum: usize, objects: usize) -> Option<Self> {
            (minimum <= maximum && maximum <= 0x100000 && objects != 0).then_some(Self {
                minimum,
                maximum,
                objects,
            })
        }

        fn load(api: XcgApi) -> Option<Self> {
            let headers = image_headers(api.module)?;
            if headers.timestamp != VALID_XCG_TIMESTAMP
                || headers.image_size != VALID_XCG_IMAGE_SIZE
            {
                return None;
            }
            let code = read_memory(api.type_of, XCG_PRIVATE_INSTRUCTIONS.len()).ok()?;
            if code != XCG_PRIVATE_INSTRUCTIONS {
                return None;
            }
            let minimum = read_u32(api.module.checked_add(XCG_PRIVATE_MIN_RVA)?).ok()? as usize;
            let maximum = read_u32(api.module.checked_add(XCG_PRIVATE_MAX_RVA)?).ok()? as usize;
            let objects = read_usize(api.module.checked_add(XCG_PRIVATE_REGISTRY_RVA)?).ok()?;
            Self::from_values(minimum, maximum, objects)
        }

        fn object_index(self, object: usize) -> Option<usize> {
            (object >= self.minimum && object < self.maximum).then_some(object)
        }

        fn entry_address(self, object: usize) -> Option<usize> {
            self.objects
                .checked_add(object.checked_mul(size_of::<usize>())?)
        }
    }

    #[derive(Clone, Copy)]
    struct XcgMessageAdapter {
        module: usize,
    }

    impl XcgMessageAdapter {
        fn load(api: XcgApi) -> Option<Self> {
            let headers = image_headers(api.module)?;
            if headers.timestamp != VALID_XCG_TIMESTAMP
                || headers.image_size != VALID_XCG_IMAGE_SIZE
            {
                return None;
            }
            let code = read_memory(api.type_of, XCG_PRIVATE_INSTRUCTIONS.len()).ok()?;
            if code != XCG_PRIVATE_INSTRUCTIONS {
                return None;
            }
            Some(Self { module: api.module })
        }

        fn read(
            self,
            api: XcgApi,
            registry: XcgRegistry,
            window: &Window,
            root: usize,
        ) -> Option<String> {
            if registry.object_index(root).is_none() || unsafe { api.type_of(root) } != 2 {
                return None;
            }
            let registry_entry = registry.entry_address(root)?;
            let object = read_usize(registry_entry).ok()?;
            if object == 0
                || read_usize(object.checked_add(208)?).ok()? != window.hwnd
                || read_usize(object.checked_add(200)?).ok()? != root
            {
                return None;
            }
            let types = read_usize(object.checked_add(32)?).ok()?;
            let end = read_usize(object.checked_add(40)?).ok()?;
            if types == 0
                || end != types.checked_add(4 * size_of::<i32>())?
                || read_memory(types, 4 * size_of::<i32>()).ok()?
                    != [19i32, 1, 124, 2]
                        .into_iter()
                        .flat_map(i32::to_le_bytes)
                        .collect::<Vec<_>>()
            {
                return None;
            }
            if read_usize(object).ok()? != self.module.checked_add(XCG_MESSAGE_VTABLE_RVA)? {
                return None;
            }
            let text = object.checked_add(848)?;
            let length = read_u64(text.checked_add(16)?).ok()? as usize;
            let capacity = read_u64(text.checked_add(24)?).ok()? as usize;
            if length > MAX_TEXT_UNITS || capacity > MAX_TEXT_UNITS || length > capacity {
                return None;
            }
            let body = if capacity >= 8 {
                read_usize(text).ok()?
            } else {
                text
            };
            let units = read_u16_array(body, length).ok()?;
            String::from_utf16(&units).ok()
        }
    }

    const XCG_PRIVATE_INSTRUCTIONS: [u8; 41] = [
        0x48, 0x63, 0x05, 0xA9, 0x16, 0x32, 0x00, 0x8B, 0xD1, 0x48, 0x3B, 0xD0, 0x7C, 0x26, 0x48,
        0x63, 0x05, 0x9F, 0x16, 0x32, 0x00, 0x48, 0x3B, 0xD0, 0x7D, 0x1A, 0x48, 0x8B, 0x05, 0x87,
        0x16, 0x32, 0x00, 0x4C, 0x8B, 0x04, 0xD0, 0x49, 0x8D, 0x48, 0xFF,
    ];

    struct ImageHeaders {
        timestamp: u32,
        image_size: usize,
    }

    struct WindowScan {
        main: usize,
        windows: Vec<Window>,
        error: Option<String>,
        deadline_ms: u64,
    }

    struct ChildScan {
        data: *mut NativeChildren,
    }

    pub(crate) fn discover(main_window: usize, owner_thread: u32, deadline: Instant) -> Discovery {
        let mut result = Discovery::default();
        let now = Instant::now();
        if now >= deadline {
            result.error = Some("read_deadline".into());
            return result;
        }
        let deadline_ms = unsafe { GetTickCount64() }.saturating_add(
            deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(u64::MAX as u128) as u64,
        );
        let desktop = unsafe { GetThreadDesktop(owner_thread) };
        if desktop.is_null() {
            result.error = Some("window_enumeration_failed".into());
            return result;
        }
        let mut scan = WindowScan {
            main: main_window,
            windows: Vec::new(),
            error: None,
            deadline_ms,
        };
        unsafe { SetLastError(0) };
        // SAFETY: `scan` remains pinned on this stack until enumeration returns;
        // the callback only uses the pointer for the duration of the call.
        let enumerated = unsafe {
            EnumDesktopWindows(
                desktop,
                Some(enum_window),
                (&mut scan as *mut WindowScan) as isize,
            )
        };
        if enumerated == FALSE && scan.error.is_none() {
            scan.error = Some("window_enumeration_failed".into());
        }
        result.windows = scan.windows;
        result.error = scan.error;
        result
    }

    pub(crate) fn inspect(
        discovery: Discovery,
        max_chars: usize,
        deadline: Instant,
        context: &ToolContext<'_>,
    ) -> Result<DialogReadResult, ToolError> {
        let mut rows = Vec::new();
        let mut errors = Vec::new();
        if let Some(error) = discovery.error.as_deref() {
            errors.push(diagnostic(error, None));
        }
        for window in discovery.windows {
            context.check()?;
            let identity = hwnd_text(window.hwnd);
            let mut row = row_for(&window);
            let mut found = if Instant::now() >= deadline {
                Inspection {
                    matched: true,
                    error: Some("read_deadline".into()),
                    ..Inspection::default()
                }
            } else if !same_window(&window) {
                Inspection {
                    matched: true,
                    error: Some("window_disappeared".into()),
                    ..Inspection::default()
                }
            } else if window.thread != unsafe { GetCurrentThreadId() } {
                Inspection {
                    matched: true,
                    error: Some("ui_thread_unavailable".into()),
                    ..Inspection::default()
                }
            } else {
                let native = class_name_equals(&window.class_name, "#32770");
                if native {
                    inspect_native(&window, max_chars, deadline)
                } else {
                    inspect_xcg(&window, max_chars, deadline)
                }
            };
            if found.matched && found.error.is_none() && !same_window(&window) {
                found.error = Some("window_disappeared".into());
            }
            if !found.matched {
                continue;
            }
            if found.error.is_none() {
                row.title = found.title;
                row.text = found.text;
            }
            row.readable = found.error.is_none();
            row.truncated = found.truncated;
            if let Some(error) = found.error {
                row.error = Some(error.clone());
                errors.push(diagnostic(&error, Some(identity)));
            }
            rows.push(row);
        }
        Ok(DialogReadResult::from_parts(rows, errors))
    }

    pub(crate) fn failure(discovery: Discovery, code: &str) -> DialogReadResult {
        let errors = vec![diagnostic(code, None)];
        let rows = discovery
            .windows
            .iter()
            .map(|window| {
                let mut row = row_for(window);
                row.candidate = Some(true);
                row.error = Some(code.to_owned());
                row
            })
            .collect();
        DialogReadResult::from_parts(rows, errors)
    }

    unsafe extern "system" fn enum_window(window: Hwnd, parameter: Lparam) -> Bool {
        // SAFETY: `parameter` points to the live WindowScan passed by discover.
        let scan = unsafe { &mut *(parameter as *mut WindowScan) };
        if unsafe { GetTickCount64() } >= scan.deadline_ms {
            scan.error = Some("read_deadline".into());
            return FALSE;
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
        if pid != unsafe { GetCurrentProcessId() }
            || window as usize == scan.main
            || unsafe { IsWindowVisible(window) } == FALSE
        {
            return TRUE;
        }
        let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) } as usize;
        if style & WS_CHILD != 0 {
            return TRUE;
        }
        let class_name = class_name(window);
        if class_name == wide_null("#32768") || class_name == wide_null("tooltips_class32") {
            return TRUE;
        }
        if class_name != wide_null("#32770") && style & WS_POPUP == 0 {
            return TRUE;
        }
        if class_name != wide_null("#32770") {
            let procedure = unsafe { GetClassLongPtrW(window, GCLP_WNDPROC) } as usize;
            let mut owner = std::ptr::null_mut();
            if procedure == 0
                || unsafe {
                    GetModuleHandleExW(
                        MODULE_FROM_ADDRESS | MODULE_UNCHANGED_REFCOUNT,
                        procedure as *const u16,
                        &mut owner,
                    )
                } == FALSE
                || owner != unsafe { GetModuleHandleW(wide_null("XCGUI.dll").as_ptr()) }
            {
                return TRUE;
            }
        }
        if scan.windows.len() == MAX_WINDOWS {
            scan.error = Some("window_limit".into());
            return FALSE;
        }
        scan.windows.push(Window {
            hwnd: window as usize,
            thread,
            class_name,
        });
        TRUE
    }

    unsafe extern "system" fn enum_native_child(window: Hwnd, parameter: Lparam) -> Bool {
        // SAFETY: `parameter` points to a live ChildScan for the duration of
        // EnumChildWindows; the scan's parent is on the current UI thread.
        let scan = unsafe { &mut *(parameter as *mut ChildScan) };
        let out = unsafe { &mut *scan.data };
        out.nodes += 1;
        if out.nodes > MAX_NODES {
            out.limited = true;
            return FALSE;
        }
        if unsafe { IsWindowVisible(window) } == FALSE {
            return TRUE;
        }
        let cls = class_name(window);
        let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) } as usize;
        if cls == wide_null("Static") {
            let kind = style & SS_TYPEMASK;
            if !matches!(
                kind,
                SS_ICON
                    | SS_BITMAP
                    | SS_OWNERDRAW
                    | SS_BLACKRECT
                    | SS_GRAYRECT
                    | SS_WHITERECT
                    | SS_BLACKFRAME
                    | SS_GRAYFRAME
                    | SS_WHITEFRAME
                    | SS_ETCHEDHORZ
                    | SS_ETCHEDVERT
                    | SS_ETCHEDFRAME
            ) {
                out.text.push(window as usize);
            }
        } else if cls == wide_null("Edit") && style & 0x1000 != 0 {
            // ES_READONLY
            out.text.push(window as usize);
        } else if cls == wide_null("Button")
            && (style & BS_TYPEMASK == BS_PUSHBUTTON || style & BS_TYPEMASK == BS_DEFPUSHBUTTON)
        {
            out.buttons += 1;
        } else if cls == wide_null("Button") && style & BS_TYPEMASK == BS_GROUPBOX {
            // A group box decorates the dialog; EnumChildWindows still visits
            // its children, which may contain the actual prompt text.
        } else {
            out.interactive = true;
        }
        TRUE
    }

    fn inspect_native(window: &Window, limit: usize, deadline: Instant) -> Inspection {
        let mut children = NativeChildren::default();
        let mut scan = ChildScan {
            data: &mut children,
        };
        // SAFETY: The candidate belongs to this UI thread, and the child-scan
        // callback pointer remains valid until EnumChildWindows returns.
        unsafe {
            EnumChildWindows(
                window.hwnd as Hwnd,
                Some(enum_native_child),
                (&mut scan as *mut ChildScan) as isize,
            )
        };
        if children.limited {
            return Inspection {
                matched: true,
                error: Some("node_limit".into()),
                ..Inspection::default()
            };
        }
        if children.interactive || children.buttons == 0 || children.text.is_empty() {
            return Inspection::default();
        }
        let mut out = Inspection {
            matched: true,
            ..Inspection::default()
        };
        if !native_text(window.hwnd, 1024, &mut out.title, &mut out.truncated) {
            out.error = Some("title_read_failed".into());
            return out;
        }
        for child in children.text {
            if Instant::now() >= deadline {
                out.error = Some("read_deadline".into());
                break;
            }
            let mut text = String::new();
            if !native_text(child, limit, &mut text, &mut out.truncated) {
                out.error = Some("body_read_failed".into());
                break;
            }
            append_body(&mut out, &text, limit);
        }
        if out.error.is_none() && out.text.is_empty() {
            out.error = Some("body_unavailable".into());
        }
        out
    }

    fn inspect_xcg(window: &Window, limit: usize, deadline: Instant) -> Inspection {
        let Some(api) = xcg_api() else {
            return Inspection {
                matched: true,
                error: Some("xcgui_api_unavailable".into()),
                ..Inspection::default()
            };
        };
        inspect_xcg_with(window, limit, deadline, api, xcg_message_adapter(api))
    }

    fn inspect_xcg_with(
        window: &Window,
        limit: usize,
        deadline: Instant,
        api: XcgApi,
        message_adapter: Option<XcgMessageAdapter>,
    ) -> Inspection {
        if !api.base_available() {
            return Inspection {
                matched: true,
                error: Some("xcgui_api_unavailable".into()),
                ..Inspection::default()
            };
        }
        // SAFETY: `XC_hWindowFromHWnd` is the measured HWND-to-XCGUI-window
        // conversion; the HWND was validated as a same-process popup.
        let root = unsafe { api.window_object_from_hwnd(window.hwnd as Hwnd) };
        if root == 0 {
            return Inspection::default();
        }
        if !api.is_valid_window(root) {
            return Inspection {
                matched: true,
                error: Some("child_read_failed".into()),
                ..Inspection::default()
            };
        }
        // SAFETY: `root` was returned by XCGUI's public HWND conversion API.
        let root_type = unsafe { api.type_of(root) };
        // SAFETY: The popup owner query is a documented Win32 operation.
        let owner = unsafe { GetWindow(window.hwnd as Hwnd, GW_OWNER) };
        if root_type != 2
            && !(root_type == 1 && !owner.is_null() && unsafe { IsWindowEnabled(owner) } == FALSE)
        {
            return Inspection::default();
        }

        let mut out = Inspection {
            matched: true,
            ..Inspection::default()
        };
        // SAFETY: `root` is a live XCGUI window handle on the UI thread.
        let title = unsafe { api.window_title(root) };
        match read_wide_text(title, 1024) {
            Ok((text, truncated)) => {
                out.title = text;
                out.truncated |= truncated;
            }
            Err(()) => {
                out.error = Some("text_read_failed".into());
                return out;
            }
        }
        // SAFETY: `root` is a live XCGUI window handle on the UI thread.
        let count = unsafe { api.child_count(root) };
        if count < 0 {
            out.error = Some("child_read_failed".into());
            return out;
        }
        if count as usize > MAX_NODES {
            out.error = Some("node_limit".into());
            return out;
        }
        let mut nodes = Vec::with_capacity(count as usize);
        for index in (0..count).rev() {
            // SAFETY: `index` is below the checked child count.
            let node = unsafe { api.window_child(root, index) };
            if node == 0 || !api.is_valid_child(node) {
                out.error = Some("child_read_failed".into());
                return out;
            }
            nodes.push(node);
        }
        let mut visited = std::collections::HashSet::new();
        let mut buttons = 0;
        let mut interactive = false;
        while let Some(node) = nodes.pop() {
            if Instant::now() >= deadline {
                out.error = Some("read_deadline".into());
                return out;
            }
            if !visited.insert(node) {
                continue;
            }
            if visited.len() > MAX_NODES {
                out.error = Some("node_limit".into());
                return out;
            }
            // SAFETY: Each child passed its public XC_IsHELE or XC_IsShape
            // validator, as appropriate for its object category.
            if !unsafe { api.is_shown(node) } {
                continue;
            }
            // SAFETY: The child handle remains on the same UI thread and in the
            // validated XCGUI registry while its parent is being inspected.
            let kind = unsafe { api.type_of(node) };
            if kind == 62 {
                // XC_SHAPE_TEXT: body text, not a button label.
                // SAFETY: The handle is a visible XCGUI text shape.
                let pointer = unsafe { api.shape_text_value(node) };
                match read_wide_text(pointer, limit) {
                    Ok((text, truncated)) => {
                        out.truncated |= truncated;
                        append_body(&mut out, &text, limit);
                    }
                    Err(()) => {
                        out.error = Some("text_read_failed".into());
                        return out;
                    }
                }
            } else if kind == 45 {
                if api.read_only == 0 || api.edit_text == 0 {
                    out.error = Some("xcgui_api_unavailable".into());
                    return out;
                }
                // SAFETY: The handle is a visible XCGUI edit.
                if !unsafe { api.edit_read_only(node) } {
                    interactive = true;
                } else {
                    // SAFETY: The handle is a read-only XCGUI edit.
                    let pointer = unsafe { api.edit_text_value(node) };
                    match read_wide_text(pointer, limit) {
                        Ok((text, truncated)) => {
                            out.truncated |= truncated;
                            append_body(&mut out, &text, limit);
                        }
                        Err(()) => {
                            out.error = Some("text_read_failed".into());
                            return out;
                        }
                    }
                }
            } else if kind == 22 {
                // XC_BUTTON; default=0, radio=1, check=2, caption close=3.
                // SAFETY: The handle is a visible XCGUI button.
                match unsafe { api.extended_of(node) } {
                    0 => buttons += 1,
                    1 | 2 => interactive = true,
                    _ => {}
                }
            } else if (24..=40).contains(&kind) && ![25, 26, 33].contains(&kind)
                || [46, 47, 50, 51].contains(&kind)
            {
                interactive = true;
            }
            // XC_ELE (21) includes layout elements and scroll views; text
            // shapes are never passed to element APIs.
            // SAFETY: `node` is validated and the type check avoids XC_BUTTON
            // and XC_EDIT, which do not use the generic child enumeration path.
            if unsafe { api.base_of(node) } == 21 && kind != 22 && kind != 45 {
                let children = unsafe { api.element_count_of(node) };
                if children < 0 {
                    out.error = Some("child_read_failed".into());
                    return out;
                }
                if children as usize + visited.len() + nodes.len() > MAX_NODES {
                    out.error = Some("node_limit".into());
                    return out;
                }
                for index in (0..children).rev() {
                    let child = unsafe { api.element_child(node, index) };
                    if child == 0 || !api.is_valid_child(child) {
                        out.error = Some("child_read_failed".into());
                        return out;
                    }
                    nodes.push(child);
                }
            }
        }
        if interactive || buttons == 0 {
            out.matched = false;
            return out;
        }
        if out.text.is_empty() {
            let body = message_adapter.and_then(|adapter| {
                let registry = XcgRegistry::load(api)?;
                adapter.read(api, registry, window, root)
            });
            if let Some(body) = body {
                let (body, truncated) = trim_string(&body, limit);
                out.text = body;
                out.truncated |= truncated;
            } else {
                out.error = Some("xcgui_layout_unverified".into());
            }
        }
        if out.text.is_empty() && out.error.is_none() {
            out.error = Some("body_unavailable".into());
        }
        out
    }

    fn same_window(window: &Window) -> bool {
        let hwnd = window.hwnd as Hwnd;
        let mut pid = 0;
        (unsafe { IsWindow(hwnd) }) != FALSE
            && unsafe { IsWindowVisible(hwnd) } != FALSE
            && unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == window.thread
            && pid == unsafe { GetCurrentProcessId() }
            && class_name(hwnd) == window.class_name
    }

    fn row_for(window: &Window) -> DialogRow {
        DialogRow {
            hwnd: hwnd_text(window.hwnd),
            pid: unsafe { GetCurrentProcessId() },
            class_name: String::from_utf16_lossy(&window.class_name[..window.class_name.len() - 1]),
            source: if window.class_name == wide_null("#32770") {
                "win32".into()
            } else {
                "xcgui".into()
            },
            title: String::new(),
            text: String::new(),
            readable: false,
            truncated: false,
            candidate: None,
            error: None,
        }
    }

    fn class_name(window: Hwnd) -> Vec<u16> {
        let mut buffer = [0u16; 256];
        let count = unsafe { GetClassNameW(window, buffer.as_mut_ptr(), buffer.len() as i32) };
        if count <= 0 {
            return vec![0];
        }
        buffer[..count as usize]
            .iter()
            .copied()
            .chain([0])
            .collect()
    }

    fn native_text(window: usize, limit: usize, out: &mut String, truncated: &mut bool) -> bool {
        let hwnd = window as Hwnd;
        let mut pid = 0;
        if unsafe { IsWindow(hwnd) } == FALSE
            || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) }
                != unsafe { GetCurrentThreadId() }
            || pid != unsafe { GetCurrentProcessId() }
        {
            return false;
        }
        let length = unsafe { SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0) };
        if length < 0 || unsafe { IsWindow(hwnd) } == FALSE {
            return false;
        }
        if length == 0 {
            out.clear();
            return true;
        }
        let capacity = (length as usize).min(limit.saturating_mul(2).saturating_add(2)) + 1;
        let mut buffer = vec![0u16; capacity];
        let count =
            unsafe { SendMessageW(hwnd, WM_GETTEXT, capacity, buffer.as_mut_ptr() as isize) };
        if count <= 0 || count as usize >= capacity || unsafe { IsWindow(hwnd) } == FALSE {
            return false;
        }
        if count < length {
            *truncated = true;
        }
        buffer.truncate(count as usize);
        let (text, cut) = trim_utf16(&buffer, limit);
        *truncated |= cut;
        let Ok(text) = String::from_utf16(&text) else {
            return false;
        };
        *out = text;
        true
    }

    fn read_wide_text(pointer: usize, limit: usize) -> Result<(String, bool), ()> {
        if pointer == 0 {
            return Ok((String::new(), false));
        }
        let cap = limit.saturating_mul(2).saturating_add(2);
        let mut units = Vec::with_capacity(cap);
        let mut address = pointer;
        while units.len() < cap {
            let mut information: MemoryBasicInformation = unsafe { std::mem::zeroed() };
            let queried = unsafe {
                VirtualQuery(
                    address as *const c_void,
                    (&mut information as *mut MemoryBasicInformation).cast(),
                    size_of::<MemoryBasicInformation>(),
                )
            };
            if queried != size_of::<MemoryBasicInformation>()
                || information.state != MEM_COMMIT
                || information.protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
                || !matches!(
                    information.protect & 0xFF,
                    PAGE_READONLY
                        | PAGE_READWRITE
                        | PAGE_WRITECOPY
                        | PAGE_EXECUTE_READ
                        | PAGE_EXECUTE_READWRITE
                        | PAGE_EXECUTE_WRITECOPY
                )
            {
                return Err(());
            }
            let region_end = (information.base_address as usize)
                .checked_add(information.region_size)
                .ok_or(())?;
            if region_end <= address {
                return Err(());
            }
            let remaining = cap - units.len();
            let bytes_to_read = remaining
                .saturating_mul(size_of::<u16>())
                .min(region_end - address)
                & !1;
            if bytes_to_read == 0 {
                return Err(());
            }
            let mut bytes = vec![0u8; bytes_to_read];
            let mut read = 0;
            if unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    address as *const c_void,
                    bytes.as_mut_ptr().cast(),
                    bytes_to_read,
                    &mut read,
                )
            } == FALSE
                || read != bytes_to_read
            {
                return Err(());
            }
            for chunk in bytes.chunks_exact(2) {
                let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
                if unit == 0 {
                    let (trimmed, truncated) = trim_utf16(&units, limit);
                    return String::from_utf16(&trimmed)
                        .map(|text| (text, truncated))
                        .map_err(|_| ());
                }
                units.push(unit);
                if units.len() == cap {
                    let (trimmed, _) = trim_utf16(&units, limit);
                    return String::from_utf16(&trimmed)
                        .map(|text| (text, true))
                        .map_err(|_| ());
                }
            }
            address = address.checked_add(bytes_to_read).ok_or(())?;
        }
        unreachable!("the bounded UTF-16 reader returns at the cap")
    }

    fn trim_utf16(text: &[u16], limit: usize) -> (Vec<u16>, bool) {
        let mut at = 0;
        let mut points = 0;
        while at < text.len() && points < limit {
            let unit = text[at];
            at += 1;
            if (0xD800..=0xDBFF).contains(&unit)
                && at < text.len()
                && (0xDC00..=0xDFFF).contains(&text[at])
            {
                at += 1;
            }
            points += 1;
        }
        let mut truncated = at < text.len();
        let mut end = at;
        if end > 0 && (0xD800..=0xDBFF).contains(&text[end - 1]) {
            end -= 1;
            truncated = true;
        }
        (text[..end].to_vec(), truncated)
    }

    fn trim_string(text: &str, limit: usize) -> (String, bool) {
        let mut chars = text.chars();
        let kept = chars.by_ref().take(limit).collect::<String>();
        let truncated = chars.next().is_some();
        (kept, truncated)
    }

    fn append_body(out: &mut Inspection, text: &str, limit: usize) {
        if text.is_empty() {
            return;
        }
        if !out.text.is_empty() {
            out.text.push('\n');
        }
        out.text.push_str(text);
        let (trimmed, truncated) = trim_string(&out.text, limit);
        out.text = trimmed;
        out.truncated |= truncated;
    }

    fn xcg_api() -> Option<XcgApi> {
        static API: std::sync::OnceLock<Option<XcgApi>> = std::sync::OnceLock::new();
        *API.get_or_init(XcgApi::load)
    }

    fn xcg_message_adapter(api: XcgApi) -> Option<XcgMessageAdapter> {
        static ADAPTER: std::sync::OnceLock<Option<XcgMessageAdapter>> = std::sync::OnceLock::new();
        *ADAPTER.get_or_init(|| XcgMessageAdapter::load(api))
    }

    fn export(module: Hmodule, name: &str) -> Option<usize> {
        let mut name = name.as_bytes().to_vec();
        name.push(0);
        // SAFETY: The NUL-terminated name is owned for the lookup; the module
        // is a currently loaded process module.
        let address = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
        (!address.is_null()).then_some(address as usize)
    }

    fn image_headers(module: usize) -> Option<ImageHeaders> {
        let dos = read_memory(module, 64).ok()?;
        if u16::from_le_bytes(dos[0..2].try_into().ok()?) != 0x5A4D {
            return None;
        }
        let pe_offset = i32::from_le_bytes(dos[0x3C..0x40].try_into().ok()?);
        if pe_offset <= 0 || pe_offset > 0x100000 {
            return None;
        }
        let pe = read_memory(module.checked_add(pe_offset as usize)?, 84).ok()?;
        if u32::from_le_bytes(pe[0..4].try_into().ok()?) != 0x00004550
            || u16::from_le_bytes(pe[4..6].try_into().ok()?) != 0x8664
            || u16::from_le_bytes(pe[24..26].try_into().ok()?) != 0x20B
        {
            return None;
        }
        Some(ImageHeaders {
            timestamp: u32::from_le_bytes(pe[8..12].try_into().ok()?),
            image_size: u32::from_le_bytes(pe[80..84].try_into().ok()?) as usize,
        })
    }

    fn read_memory(address: usize, size: usize) -> Result<Vec<u8>, ()> {
        let mut bytes = vec![0u8; size];
        let mut read = 0;
        // SAFETY: Win32 copies no more than `size` bytes into the owned buffer.
        if unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                address as *const c_void,
                bytes.as_mut_ptr().cast(),
                size,
                &mut read,
            )
        } == FALSE
            || read != size
        {
            return Err(());
        }
        Ok(bytes)
    }

    fn read_u16_array(address: usize, count: usize) -> Result<Vec<u16>, ()> {
        let bytes = read_memory(address, count.checked_mul(size_of::<u16>()).ok_or(())?)?;
        Ok(bytes
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect())
    }

    fn read_u32(address: usize) -> Result<u32, ()> {
        let bytes = read_memory(address, size_of::<u32>())?;
        Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| ())?))
    }

    fn read_u64(address: usize) -> Result<u64, ()> {
        let bytes = read_memory(address, size_of::<u64>())?;
        Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| ())?))
    }

    fn read_usize(address: usize) -> Result<usize, ()> {
        let bytes = read_memory(address, size_of::<usize>())?;
        Ok(usize::from_le_bytes(bytes.try_into().map_err(|_| ())?))
    }

    fn wide_null(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    fn hwnd_text(hwnd: usize) -> String {
        format!("0x{hwnd:X}")
    }

    fn class_name_equals(value: &[u16], expected: &str) -> bool {
        value == wide_null(expected)
    }

    #[cfg(test)]
    pub(crate) mod tests {
        use super::*;
        use std::sync::mpsc;

        #[link(name = "user32")]
        extern "system" {
            fn CreateDesktopW(
                name: *const u16,
                device: *const u16,
                devmode: *mut c_void,
                flags: u32,
                access: u32,
                security: *mut c_void,
            ) -> Hdesk;
            fn CloseDesktop(desktop: Hdesk) -> Bool;
            fn SetThreadDesktop(desktop: Hdesk) -> Bool;
            fn CreateWindowExW(
                ex_style: u32,
                class_name: *const u16,
                window_name: *const u16,
                style: u32,
                x: i32,
                y: i32,
                width: i32,
                height: i32,
                parent: Hwnd,
                menu: Hwnd,
                instance: Hmodule,
                parameter: *mut c_void,
            ) -> Hwnd;
            fn DestroyWindow(window: Hwnd) -> Bool;
            fn ShowWindow(window: Hwnd, command: i32) -> Bool;
        }

        #[test]
        fn dialog_registry_snapshot_refreshes_live_bounds_and_table() {
            let before = XcgRegistry::from_values(10, 12, 0x1000).unwrap();
            assert_eq!(before.object_index(11), Some(11));
            assert_eq!(before.object_index(12), None);
            assert_eq!(before.entry_address(11), Some(0x1058));

            let after_create_replace = XcgRegistry::from_values(10, 13, 0x2000).unwrap();
            assert_eq!(after_create_replace.object_index(12), Some(12));
            assert_eq!(after_create_replace.entry_address(12), Some(0x2060));
            let after_destroy = XcgRegistry::from_values(10, 12, 0x3000).unwrap();
            assert_eq!(after_destroy.object_index(12), None);
            assert_eq!(after_destroy.entry_address(11), Some(0x3058));
            assert!(XcgRegistry::from_values(13, 12, 0x4000).is_none());
        }

        static FAKE_PUBLIC_TEXT_AVAILABLE: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(true);
        static FAKE_INCLUDE_INVALID_CHILD: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        static FAKE_ROOT_HANDLE: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(1);

        unsafe extern "system" fn fake_window_from_hwnd(_: Hwnd) -> *mut c_void {
            FAKE_ROOT_HANDLE.load(std::sync::atomic::Ordering::Acquire) as *mut c_void
        }

        unsafe extern "system" fn fake_is_window(handle: *mut c_void) -> Bool {
            i32::from(handle as usize == 1)
        }

        unsafe extern "system" fn fake_is_element(handle: *mut c_void) -> Bool {
            i32::from(matches!(handle as usize, 3 | 4))
        }

        unsafe extern "system" fn fake_is_shape(handle: *mut c_void) -> Bool {
            i32::from(handle as usize == 2)
        }

        unsafe extern "system" fn fake_type(handle: *mut c_void) -> i32 {
            match handle as usize {
                1 => 2,
                2 if FAKE_PUBLIC_TEXT_AVAILABLE.load(std::sync::atomic::Ordering::Acquire) => 62,
                2 => 0,
                3 => 21,
                4 => 22,
                _ => -1,
            }
        }

        unsafe extern "system" fn fake_base(handle: *mut c_void) -> i32 {
            match handle as usize {
                2 => 61,
                3 | 4 => 21,
                _ => 0,
            }
        }

        unsafe extern "system" fn fake_extended(_: *mut c_void) -> i32 {
            0
        }

        unsafe extern "system" fn fake_window_child(_: *mut c_void, index: i32) -> *mut c_void {
            match index {
                0 => 2usize as *mut c_void,
                1 => 3usize as *mut c_void,
                2 if FAKE_INCLUDE_INVALID_CHILD.load(std::sync::atomic::Ordering::Acquire) => {
                    5usize as *mut c_void
                }
                _ => std::ptr::null_mut(),
            }
        }

        unsafe extern "system" fn fake_child_count(_: *mut c_void) -> i32 {
            if FAKE_INCLUDE_INVALID_CHILD.load(std::sync::atomic::Ordering::Acquire) {
                3
            } else {
                2
            }
        }

        unsafe extern "system" fn fake_element_count(handle: *mut c_void) -> i32 {
            i32::from(handle as usize == 3)
        }

        unsafe extern "system" fn fake_element_child(
            handle: *mut c_void,
            index: i32,
        ) -> *mut c_void {
            if handle as usize == 3 && index == 0 {
                4usize as *mut c_void
            } else {
                std::ptr::null_mut()
            }
        }

        unsafe extern "system" fn fake_shown(_: *mut c_void) -> Bool {
            TRUE
        }

        unsafe extern "system" fn fake_title(_: *mut c_void) -> *const u16 {
            static TITLE: [u16; 12] = [80, 117, 98, 108, 105, 99, 32, 112, 114, 111, 109, 0];
            TITLE.as_ptr()
        }

        unsafe extern "system" fn fake_shape_text(_: *mut c_void) -> *const u16 {
            static BODY: [u16; 17] = [
                80, 117, 98, 108, 105, 99, 32, 98, 111, 100, 121, 32, 116, 101, 120, 116, 0,
            ];
            if FAKE_PUBLIC_TEXT_AVAILABLE.load(std::sync::atomic::Ordering::Acquire) {
                BODY.as_ptr()
            } else {
                std::ptr::null()
            }
        }

        unsafe extern "system" fn fake_read_only(_: *mut c_void) -> Bool {
            TRUE
        }

        unsafe extern "system" fn fake_edit_text(_: *mut c_void) -> *const u16 {
            std::ptr::null()
        }

        fn fake_xcg_api() -> XcgApi {
            XcgApi {
                module: 0,
                from_hwnd: fake_window_from_hwnd as *const () as usize,
                is_window: fake_is_window as *const () as usize,
                is_element: fake_is_element as *const () as usize,
                is_shape: fake_is_shape as *const () as usize,
                type_of: fake_type as *const () as usize,
                base: fake_base as *const () as usize,
                extended: fake_extended as *const () as usize,
                window_count: fake_child_count as *const () as usize,
                window_child: fake_window_child as *const () as usize,
                element_count: fake_element_count as *const () as usize,
                element_child: fake_element_child as *const () as usize,
                shown: fake_shown as *const () as usize,
                title: fake_title as *const () as usize,
                shape_text: fake_shape_text as *const () as usize,
                read_only: fake_read_only as *const () as usize,
                edit_text: fake_edit_text as *const () as usize,
            }
        }

        fn inspect_fake_xcg(api: XcgApi, window: &Window) -> Inspection {
            inspect_xcg_with(
                window,
                128,
                Instant::now() + std::time::Duration::from_secs(1),
                api,
                None,
            )
        }

        #[test]
        fn public_controls_are_read_when_private_xmsg_layout_is_unavailable() {
            FAKE_PUBLIC_TEXT_AVAILABLE.store(true, std::sync::atomic::Ordering::Release);
            FAKE_INCLUDE_INVALID_CHILD.store(false, std::sync::atomic::Ordering::Release);
            FAKE_ROOT_HANDLE.store(1, std::sync::atomic::Ordering::Release);
            let window = Window {
                hwnd: 1,
                thread: unsafe { GetCurrentThreadId() },
                class_name: wide_null("XCGUI fixture"),
            };
            let api = fake_xcg_api();
            assert!(XcgMessageAdapter::load(api).is_none());

            let public_text = inspect_fake_xcg(api, &window);
            assert!(
                public_text.error.is_none(),
                "unexpected public inspection error: {:?}",
                public_text.error
            );
            assert!(public_text.matched);
            assert_eq!(public_text.title, "Public prom");
            assert_eq!(public_text.text, "Public body text");

            FAKE_INCLUDE_INVALID_CHILD.store(true, std::sync::atomic::Ordering::Release);
            let stale_child = inspect_fake_xcg(api, &window);
            assert_eq!(stale_child.error.as_deref(), Some("child_read_failed"));
            FAKE_INCLUDE_INVALID_CHILD.store(false, std::sync::atomic::Ordering::Release);

            FAKE_ROOT_HANDLE.store(5, std::sync::atomic::Ordering::Release);
            let invalid_root = inspect_fake_xcg(api, &window);
            assert_eq!(invalid_root.error.as_deref(), Some("child_read_failed"));
            FAKE_ROOT_HANDLE.store(1, std::sync::atomic::Ordering::Release);

            FAKE_PUBLIC_TEXT_AVAILABLE.store(false, std::sync::atomic::Ordering::Release);
            let private_body = inspect_fake_xcg(api, &window);
            assert_eq!(
                private_body.error.as_deref(),
                Some("xcgui_layout_unverified")
            );
            FAKE_PUBLIC_TEXT_AVAILABLE.store(true, std::sync::atomic::Ordering::Release);
        }

        #[test]
        fn native_dialog_capture_uses_the_private_desktop_and_live_controls() {
            let desktop_name = wide_null(&format!(
                "xcmcp-dialog-test-{}",
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            // SAFETY: The desktop name is NUL-terminated and the returned
            // handle is closed after its isolated UI thread has exited.
            let desktop = unsafe {
                CreateDesktopW(
                    desktop_name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                    0x1FF,
                    std::ptr::null_mut(),
                )
            };
            assert!(!desktop.is_null());
            let desktop = desktop as usize;
            let (tx, rx) = mpsc::channel();
            let thread = std::thread::spawn(move || {
                // SAFETY: This newly-created thread owns no windows or hooks;
                // all fixture windows remain isolated on this test desktop.
                assert_ne!(unsafe { SetThreadDesktop(desktop as Hdesk) }, FALSE);
                let title = wide_null("Rust host dialog fixture");
                let parent = unsafe {
                    CreateWindowExW(
                        0,
                        wide_null("#32770").as_ptr(),
                        title.as_ptr(),
                        (WS_POPUP | 0x00C0_0000 | 0x0008 | 0x0004) as u32,
                        50,
                        50,
                        400,
                        200,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                assert!(!parent.is_null());
                let text_value = format!("{}😀Z", "a".repeat(127));
                let text = wide_null(&text_value);
                let _static = unsafe {
                    CreateWindowExW(
                        0,
                        wide_null("Static").as_ptr(),
                        text.as_ptr(),
                        0x4000_0000 | 0x1000_0000,
                        12,
                        12,
                        300,
                        30,
                        parent,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                let button = unsafe {
                    CreateWindowExW(
                        0,
                        wide_null("Button").as_ptr(),
                        wide_null("OK").as_ptr(),
                        0x4000_0000 | 0x1000_0000,
                        20,
                        70,
                        90,
                        28,
                        parent,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                assert!(!button.is_null());
                unsafe { ShowWindow(parent, 5) };
                let deadline = Instant::now() + std::time::Duration::from_secs(1);
                let found = discover(0, unsafe { GetCurrentThreadId() }, deadline);
                let cancellation = xcmcp_core::Cancellation::default();
                cancellation.cancel();
                let cancelled = inspect(
                    found.clone(),
                    128,
                    deadline,
                    &ToolContext {
                        cancellation: &cancellation,
                        deadline: None,
                    },
                )
                .unwrap_err();
                assert_eq!(cancelled.kind, xcmcp_core::ErrorKind::Cancelled);
                assert_eq!(
                    cancelled.retry_safety,
                    xcmcp_core::RetrySafety::OutcomeUnknown
                );

                let snapshot = inspect(
                    found,
                    128,
                    deadline,
                    &ToolContext {
                        cancellation: &xcmcp_core::Cancellation::default(),
                        deadline: None,
                    },
                );
                tx.send(snapshot).unwrap();
                unsafe { DestroyWindow(parent) };
            });
            let result = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
            thread.join().unwrap();
            // SAFETY: No UI thread uses the private desktop after join.
            assert_ne!(unsafe { CloseDesktop(desktop as Hdesk) }, FALSE);
            let result = result.unwrap();
            assert!(result.ok, "{result:?}");
            assert_eq!(result.count, 1);
            assert_eq!(result.dialogs[0].source, "win32");
            assert_eq!(result.dialogs[0].title, "Rust host dialog fixture");
            assert_eq!(result.dialogs[0].text, format!("{}😀", "a".repeat(127)));
            assert_eq!(result.dialogs[0].text.chars().count(), 128);
            assert!(result.dialogs[0].truncated);
            assert!(result.truncated);
            assert!(!result.complete);
        }
    }
}

#[cfg(not(windows))]
pub(crate) mod win32 {
    use super::DialogReadResult;
    use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError};
    use xcmcp_core::{ErrorKind, RetrySafety, ToolError};

    #[derive(Clone, Debug)]
    pub(crate) struct Window;

    #[derive(Default)]
    pub(crate) struct Discovery {
        pub(crate) windows: Vec<Window>,
        pub(crate) error: Option<String>,
    }

    pub(crate) fn discover(_: usize, _: u32, _: std::time::Instant) -> Discovery {
        Discovery::default()
    }

    pub(crate) fn inspect(
        _: Discovery,
        _: usize,
        _: std::time::Instant,
        _: &ToolContext<'_>,
    ) -> Result<DialogReadResult, ToolError> {
        Err(ToolError::new(
            ErrorKind::HostUnavailable,
            "Windows IDE host is unavailable",
            RetrySafety::SafeToRetry,
        ))
    }

    pub(crate) fn failure(_: Discovery, _: &str) -> DialogReadResult {
        DialogReadResult::empty()
    }
}
