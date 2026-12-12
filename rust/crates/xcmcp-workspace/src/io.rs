use crate::{operation, validate_path};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use xcmcp_core::ToolError;

pub const DEFAULT_FILE_LIMIT: u64 = 32 * 1024 * 1024;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub trait FileSystem: Send + Sync {
    fn read(&self, root: &Path, path: &str, limit: u64) -> Result<Vec<u8>, ToolError>;
    fn write_atomic(
        &self,
        root: &Path,
        path: &str,
        bytes: &[u8],
        replace: bool,
    ) -> Result<(), ToolError>;
}

#[derive(Default)]
pub struct LocalFileSystem;

impl FileSystem for LocalFileSystem {
    fn read(&self, root: &Path, path: &str, limit: u64) -> Result<Vec<u8>, ToolError> {
        let path = validate_path(root, path)?;
        let metadata = fs::metadata(&path).map_err(|_| operation("File cannot be read"))?;
        if !metadata.is_file() || metadata.len() > limit {
            return Err(operation(
                "File exceeds size limit or is not a regular file",
            ));
        }
        let file = File::open(path).map_err(|_| operation("File cannot be read"))?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| operation("File read failed"))?;
        if bytes.len() as u64 > limit {
            return Err(operation("File exceeds size limit"));
        }
        Ok(bytes)
    }

    fn write_atomic(
        &self,
        root: &Path,
        path: &str,
        bytes: &[u8],
        replace: bool,
    ) -> Result<(), ToolError> {
        if bytes.len() as u64 > DEFAULT_FILE_LIMIT {
            return Err(operation("File exceeds size limit"));
        }
        let target = validate_path(root, path)?;
        let parent = target
            .parent()
            .ok_or_else(|| operation("Target has no parent directory"))?;
        fs::create_dir_all(parent).map_err(|_| operation("Target directory cannot be created"))?;
        // Re-check after creating parents so a symlink cannot redirect the write outside root.
        let target = validate_path(root, path)?;
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp: PathBuf =
            target.with_file_name(format!(".xcmcp-{}-{nonce}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|_| operation("Temporary file cannot be created"))?;
        let result = (|| {
            file.write_all(bytes)
                .map_err(|_| operation("File write failed"))?;
            file.sync_all()
                .map_err(|_| operation("File flush failed"))?;
            if !replace && target.exists() {
                return Err(operation("Target already exists"));
            }
            #[cfg(windows)]
            if replace && target.exists() {
                fs::remove_file(&target).map_err(|_| operation("Target cannot be replaced"))?;
            }
            fs::rename(&temp, &target).map_err(|_| operation("Atomic file replacement failed"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn root() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "xcmcp-workspace-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn boundary_blocks_traversal_and_atomic_round_trip_works() {
        let root = root();
        let io = LocalFileSystem;
        io.write_atomic(&root, "src/a.xc", b"hello", false).unwrap();
        assert_eq!(io.read(&root, "src/a.xc", 10).unwrap(), b"hello");
        assert!(io.read(&root, "../outside", 10).is_err());
        assert!(io.write_atomic(&root, "src/a.xc", b"again", false).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
