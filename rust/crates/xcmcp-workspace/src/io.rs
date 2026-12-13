use crate::{operation, validate_path};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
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

/// Atomic commit primitives for the file-system boundary. Implementations must
/// leave `target` untouched if they return an error. `create_new` must fail
/// rather than replace a target created by another writer.
pub trait AtomicFileCommit: Send + Sync {
    fn replace(&self, temporary: &Path, target: &Path) -> io::Result<()>;
    fn create_new(&self, temporary: &Path, target: &Path) -> io::Result<()>;
}

/// Uses the platform's atomic rename for replacement and an atomic hard-link
/// create for no-replace writes. If the file system cannot provide either
/// operation, the write fails closed without deleting the current target.
#[derive(Default)]
pub struct NativeAtomicFileCommit;

impl AtomicFileCommit for NativeAtomicFileCommit {
    fn replace(&self, temporary: &Path, target: &Path) -> io::Result<()> {
        // On Windows std::fs::rename maps to MoveFileExW with REPLACE_EXISTING;
        // on Unix it is the atomic same-filesystem rename operation.
        fs::rename(temporary, target)
    }

    fn create_new(&self, temporary: &Path, target: &Path) -> io::Result<()> {
        // link(2)/CreateHardLinkW creates the directory entry atomically and
        // fails if it already exists, closing the exists-then-rename race.
        fs::hard_link(temporary, target)
    }
}

pub struct LocalFileSystem {
    commit: Arc<dyn AtomicFileCommit>,
}

impl Default for LocalFileSystem {
    fn default() -> Self {
        Self::with_commit(Arc::new(NativeAtomicFileCommit))
    }
}

impl LocalFileSystem {
    pub fn with_commit(commit: Arc<dyn AtomicFileCommit>) -> Self {
        Self { commit }
    }

    pub(crate) fn write_atomic_without_parent_creation(
        &self,
        root: &Path,
        path: &str,
        bytes: &[u8],
        replace: bool,
    ) -> Result<(), ToolError> {
        self.write_atomic_inner(root, path, bytes, replace, false)
    }

    fn write_atomic_inner(
        &self,
        root: &Path,
        path: &str,
        bytes: &[u8],
        replace: bool,
        create_parents: bool,
    ) -> Result<(), ToolError> {
        if bytes.len() as u64 > DEFAULT_FILE_LIMIT {
            return Err(operation("File exceeds size limit"));
        }
        let target = validate_path(root, path)?;
        let parent = target
            .parent()
            .ok_or_else(|| operation("Target has no parent directory"))?;
        if create_parents {
            fs::create_dir_all(parent)
                .map_err(|_| operation("Target directory cannot be created"))?;
        } else if !parent.is_dir() {
            return Err(operation("Target directory does not exist"));
        }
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
            if replace {
                self.commit
                    .replace(&temp, &target)
                    .map_err(|_| operation("Atomic file replacement failed"))?;
            } else {
                self.commit
                    .create_new(&temp, &target)
                    .map_err(|_| operation("File cannot be created without replacement"))?;
                // The target is committed. If cleanup fails, both names still
                // reference the same complete file; do not report a failed write.
                let _ = fs::remove_file(&temp);
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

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
        self.write_atomic_inner(root, path, bytes, replace, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    static NEXT_TEST_ROOT: AtomicU64 = AtomicU64::new(0);

    struct FailReplacement;

    impl AtomicFileCommit for FailReplacement {
        fn replace(&self, _temporary: &Path, _target: &Path) -> io::Result<()> {
            Err(io::Error::other("injected replacement failure"))
        }

        fn create_new(&self, temporary: &Path, target: &Path) -> io::Result<()> {
            NativeAtomicFileCommit.create_new(temporary, target)
        }
    }

    struct ContendedCreate(Barrier);

    impl AtomicFileCommit for ContendedCreate {
        fn replace(&self, temporary: &Path, target: &Path) -> io::Result<()> {
            NativeAtomicFileCommit.replace(temporary, target)
        }

        fn create_new(&self, temporary: &Path, target: &Path) -> io::Result<()> {
            self.0.wait();
            NativeAtomicFileCommit.create_new(temporary, target)
        }
    }

    fn root() -> PathBuf {
        loop {
            let id = NEXT_TEST_ROOT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("xcmcp-workspace-test-{}-{id}", std::process::id(),));
            match fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test root {}: {error}", path.display()),
            }
        }
    }

    #[test]
    fn boundary_blocks_traversal_and_atomic_round_trip_works() {
        let root = root();
        let io = LocalFileSystem::default();
        io.write_atomic(&root, "src/a.xc", b"hello", false).unwrap();
        assert_eq!(io.read(&root, "src/a.xc", 10).unwrap(), b"hello");
        assert!(io.read(&root, "../outside", 10).is_err());
        assert!(io.write_atomic(&root, "src/a.xc", b"again", false).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_commits_complete_new_contents() {
        let root = root();
        let io = LocalFileSystem::default();
        io.write_atomic(&root, "project.xc", b"old contents", false)
            .unwrap();
        io.write_atomic(&root, "project.xc", b"complete new contents", true)
            .unwrap();
        assert_eq!(
            io.read(&root, "project.xc", 100).unwrap(),
            b"complete new contents"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_replacement_preserves_old_target() {
        let root = root();
        let io = LocalFileSystem::default();
        io.write_atomic(&root, "project.xc", b"old complete contents", false)
            .unwrap();
        let failing = LocalFileSystem::with_commit(Arc::new(FailReplacement));
        assert!(failing
            .write_atomic(&root, "project.xc", b"new contents", true)
            .is_err());
        assert_eq!(
            io.read(&root, "project.xc", 100).unwrap(),
            b"old complete contents"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_no_replace_has_one_winner_without_overwrite() {
        let root = root();
        let commit = Arc::new(ContendedCreate(Barrier::new(2)));
        let workers: Vec<_> = [b"first".as_slice(), b"second".as_slice()]
            .into_iter()
            .map(|contents| {
                let root = root.clone();
                let commit = commit.clone();
                thread::spawn(move || {
                    let io = LocalFileSystem::with_commit(commit);
                    io.write_atomic(&root, "new-file.xc", contents, false)
                })
            })
            .collect();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
        let contents = LocalFileSystem::default()
            .read(&root, "new-file.xc", 100)
            .unwrap();
        assert!(contents == b"first" || contents == b"second");
        fs::remove_dir_all(root).unwrap();
    }
}
