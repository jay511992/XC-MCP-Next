use crate::HostMetadata;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) struct Identity {
    pub(crate) port: u16,
    pub(crate) id: String,
    pub(crate) pid: u32,
    pub(crate) started_at: String,
    pub(crate) ide_exe: String,
    pub(crate) token: String,
    record_path: PathBuf,
    token_path: PathBuf,
    published: bool,
}

impl Identity {
    pub(crate) fn new(port: u16) -> Result<Self, String> {
        let (pid, started_at) = process_identity()?;
        let id = format!("{pid}-{started_at}");
        let ide_exe = current_executable()?;
        let registry_dir = registry_directory()?;
        fs::create_dir_all(&registry_dir)
            .map_err(|error| format!("cannot create MCP instance directory: {error}"))?;
        let token = load_token()?;
        let record_path = registry_dir.join(format!("{id}.json"));
        let token_path = registry_dir.join(format!("{id}.token"));

        Ok(Self {
            port,
            id,
            pid,
            started_at,
            ide_exe,
            token,
            record_path,
            token_path,
            published: false,
        })
    }

    pub(crate) fn info(&self, host: &HostMetadata) -> Value {
        json!({
            "schemaVersion": 1,
            "server": "xc-mcp-next",
            "status": "ok",
            "instanceId": self.id,
            "pid": self.pid,
            "startedAt": self.started_at,
            "port": self.port,
            "url": format!("http://127.0.0.1:{}/mcp", self.port),
            "ideExe": self.ide_exe,
            "hwnd": host.hwnd,
            "projectFile": host.project_file,
            "projectDir": host.project_dir,
            "projectName": host.project_name,
            "tokenFile": path_to_string(&self.token_path),
        })
    }

    pub(crate) fn publish(&mut self, host: &HostMetadata) -> Result<(), String> {
        atomic_write(&self.token_path, self.token.as_bytes())
            .map_err(|error| format!("cannot publish instance token metadata: {error}"))?;
        let record = serde_json::to_vec(&self.info(host))
            .map_err(|error| format!("cannot encode instance metadata: {error}"))?;
        if let Err(error) = atomic_write(&self.record_path, &record) {
            let _ = fs::remove_file(&self.token_path);
            return Err(format!("cannot publish instance metadata: {error}"));
        }
        self.published = true;
        Ok(())
    }

    pub(crate) fn unpublish(&mut self) {
        if !self.published {
            return;
        }
        let _ = fs::remove_file(&self.record_path);
        let _ = fs::remove_file(&self.token_path);
        self.published = false;
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        self.unpublish();
    }
}

fn registry_directory() -> Result<PathBuf, String> {
    let configured = std::env::var_os("XC_MCP_INSTANCE_DIR");
    let path = if let Some(path) = configured.filter(|value| !value.is_empty()) {
        PathBuf::from(path)
    } else {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| "LOCALAPPDATA is missing; set XC_MCP_INSTANCE_DIR".to_string())?;
        PathBuf::from(local_app_data)
            .join("xc-mcp")
            .join("instances")
    };
    absolute_path(path)
}

fn load_token() -> Result<String, String> {
    if let Ok(token) = std::env::var("XC_MCP_TOKEN") {
        let token = token.trim();
        if !token.is_empty() {
            return Ok(token.to_owned());
        }
    }

    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA is missing; set XC_MCP_TOKEN".to_string())?;
    let directory = PathBuf::from(local_app_data).join("xc-mcp");
    fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create MCP compatibility metadata directory: {error}"))?;
    let path = directory.join("token");
    match read_small_text(&path) {
        Ok(token) if !token.trim().is_empty() => return Ok(token.trim().to_owned()),
        Ok(_) => return Err("existing token file is empty; refusing to overwrite it".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot read token metadata: {error}")),
    }

    let candidate = random_hex(32)?;
    match atomic_write_new(&path, candidate.as_bytes()) {
        Ok(()) => Ok(candidate),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let winner = read_small_text(&path).map_err(|read_error| {
                format!("cannot read existing token metadata: {read_error}")
            })?;
            if winner.trim().is_empty() {
                Err("existing token file is empty; refusing to overwrite it".to_string())
            } else {
                Ok(winner.trim().to_owned())
            }
        }
        Err(error) => Err(format!("cannot create token metadata: {error}")),
    }
}

fn read_small_text(path: &Path) -> std::io::Result<String> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "token metadata is too large",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "token is not UTF-8"))
}

fn atomic_write(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "metadata path has no parent",
        )
    })?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "metadata path has no file name",
        )
    })?;
    let temp = parent.join(format!(
        "{}.{}.tmp",
        name.to_string_lossy(),
        random_hex(8).map_err(|_| { std::io::Error::other("secure random generator failed") })?
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn atomic_write_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "metadata path has no parent",
        )
    })?;
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "metadata path has no file name",
        )
    })?;
    let temp = parent.join(format!(
        "{}.{}.tmp",
        name.to_string_lossy(),
        random_hex(8).map_err(|_| { std::io::Error::other("secure random generator failed") })?
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&temp, path)?;
        fs::remove_file(&temp)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut random = vec![0; bytes];
    fill_random(&mut random)?;
    let mut result = String::with_capacity(bytes * 2);
    for byte in random {
        use std::fmt::Write as _;
        write!(result, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(result)
}

#[cfg(windows)]
fn fill_random(buffer: &mut [u8]) -> Result<(), String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };
    let length = u32::try_from(buffer.len()).map_err(|_| "random request is too large")?;
    // Windows CNG supplies system-preferred cryptographic randomness; token data
    // is retained only as compatibility metadata and is not used for auth. The
    // mutable slice is valid for the checked length and CNG does not retain it.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buffer.as_mut_ptr(),
            length,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(format!("Windows CNG random generator failed: {status}"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn fill_random(buffer: &mut [u8]) -> Result<(), String> {
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(buffer))
        .map_err(|error| format!("operating system random generator failed: {error}"))
}

#[cfg(windows)]
fn process_identity() -> Result<(u32, String), String> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetProcessTimes,
    };

    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // GetCurrentProcess returns a pseudo-handle valid for this process; all
    // FILETIME outputs point to live stack values and the kernel copies the
    // immutable process creation time into `created`.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return Err("cannot identify IDE process creation time".to_string());
    }
    let stamp = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
    // GetCurrentProcessId has no pointer inputs and returns the current process.
    Ok((unsafe { GetCurrentProcessId() }, format!("{stamp:016x}")))
}

#[cfg(not(windows))]
fn process_identity() -> Result<(u32, String), String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("cannot identify process start time: {error}"))?;
    Ok((std::process::id(), format!("{:016x}", elapsed.as_nanos())))
}

#[cfg(windows)]
fn current_executable() -> Result<String, String> {
    use std::os::windows::ffi::OsStrExt;
    let path = std::env::current_exe()
        .map_err(|error| format!("cannot identify IDE executable: {error}"))?;
    String::from_utf16(&path.as_os_str().encode_wide().collect::<Vec<_>>())
        .map_err(|_| "IDE executable path is not valid UTF-16".to_string())
}

#[cfg(not(windows))]
fn current_executable() -> Result<String, String> {
    std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(|error| format!("cannot identify executable: {error}"))
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn absolute_path(path: PathBuf) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|error| format!("cannot resolve instance directory: {error}"))?
            .join(path)
    };
    Ok(absolute)
}

pub(crate) fn matches_project(encoded: &str, actual: &str) -> bool {
    if encoded.is_empty() || actual.is_empty() {
        return false;
    }
    let Some(decoded) = percent_decode(encoded) else {
        return false;
    };
    if decoded.is_empty() {
        return false;
    }
    let Ok(expected) = std::str::from_utf8(&decoded) else {
        return false;
    };
    if expected.chars().any(char::is_control) {
        return false;
    }
    project_paths_equal(expected, actual)
}

fn percent_decode(encoded: &str) -> Option<Vec<u8>> {
    let input = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' {
            if index + 2 >= input.len() {
                return None;
            }
            let high = hex(input[index + 1])?;
            let low = hex(input[index + 2])?;
            decoded.push(high * 16 + low);
            index += 3;
        } else {
            decoded.push(input[index]);
            index += 1;
        }
    }
    Some(decoded)
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(windows)]
fn project_paths_equal(expected: &str, actual: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::CompareStringOrdinal;
    use windows_sys::Win32::Storage::FileSystem::GetFullPathNameW;
    if !Path::new(expected).is_absolute() || !Path::new(actual).is_absolute() {
        return false;
    }

    fn full_path(path: &str) -> Option<Vec<u16>> {
        let source = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        // `source` is NUL-terminated and remains alive for both sizing and copy
        // calls; a null output buffer is the documented sizing form.
        let size = unsafe {
            GetFullPathNameW(
                source.as_ptr(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if size == 0 {
            return None;
        }
        let mut result = vec![0; size as usize];
        // `result` has exactly the capacity returned by the sizing call.
        let length = unsafe {
            GetFullPathNameW(
                source.as_ptr(),
                size,
                result.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        if length == 0 || length >= size {
            return None;
        }
        result.truncate(length as usize);
        Some(result)
    }

    let Some(expected) = full_path(expected) else {
        return false;
    };
    let Some(actual) = full_path(actual) else {
        return false;
    };
    if expected.len() > i32::MAX as usize || actual.len() > i32::MAX as usize {
        return false;
    }
    // Windows' ordinal case-insensitive comparison matches the native project
    // guard. Both slices remain alive with checked i32 lengths; the OS retains
    // neither pointer and performs no filesystem open or symlink resolution.
    unsafe {
        CompareStringOrdinal(
            expected.as_ptr(),
            expected.len() as i32,
            actual.as_ptr(),
            actual.len() as i32,
            1,
        ) == 2
    }
}

#[cfg(not(windows))]
fn project_paths_equal(expected: &str, actual: &str) -> bool {
    use std::path::Path;
    if !Path::new(expected).is_absolute() || !Path::new(actual).is_absolute() {
        return false;
    }
    expected
        .replace('/', "\\")
        .eq_ignore_ascii_case(&actual.replace('/', "\\"))
}

#[cfg(test)]
mod tests {
    use super::{matches_project, percent_decode};

    #[test]
    fn project_guard_decodes_utf8_and_rejects_bad_escapes() {
        let path = if cfg!(windows) {
            r"C:\Projects\新工程.xcproj"
        } else {
            "/Projects/新工程.xcproj"
        };
        let encoded = path
            .as_bytes()
            .iter()
            .map(|byte| format!("%{byte:02X}"))
            .collect::<String>();
        assert!(matches_project(&encoded, path));
        assert!(!matches_project("C%2", path));
        assert!(!matches_project("%FF", path));
        assert!(!matches_project("%00", path));
        assert_eq!(percent_decode("a%2Fb").unwrap(), b"a/b");
    }
}
