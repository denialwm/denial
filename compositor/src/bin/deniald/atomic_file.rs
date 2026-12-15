//! Shared XDG base-directory resolution, bounded regular-file reads, and
//! hardened atomic file replacement for `deniald` persistence stores.

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tracing::warn;

const TEMP_FILE_ATTEMPTS: usize = 64;
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub(super) enum AtomicFileError {
    NotRegularFile(PathBuf),
    TooLarge { max_bytes: usize },
    ParentNotDirectory(PathBuf),
    MissingParent(PathBuf),
    MissingFileName(PathBuf),
    TempAllocationFailed(PathBuf),
    Io(io::Error),
}

impl AtomicFileError {
    pub(super) fn into_io_error(self) -> io::Error {
        match self {
            Self::Io(error) => error,
            Self::NotRegularFile(path) => io::Error::new(
                io::ErrorKind::InvalidData,
                format!("refusing non-regular file {}", path.display()),
            ),
            Self::TooLarge { max_bytes } => io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file exceeds {max_bytes} bytes"),
            ),
            Self::ParentNotDirectory(parent) => io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} is not a directory", parent.display()),
            ),
            Self::MissingParent(path) => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no parent directory", path.display()),
            ),
            Self::MissingFileName(path) => io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no file name", path.display()),
            ),
            Self::TempAllocationFailed(path) => io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "could not allocate a unique temporary file for {}",
                    path.display()
                ),
            ),
        }
    }
}

impl fmt::Display for AtomicFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRegularFile(path) => {
                write!(formatter, "refusing non-regular file {}", path.display())
            }
            Self::TooLarge { max_bytes } => {
                write!(formatter, "file exceeds {max_bytes} bytes")
            }
            Self::ParentNotDirectory(parent) => {
                write!(formatter, "{} is not a directory", parent.display())
            }
            Self::MissingParent(path) => {
                write!(formatter, "{} has no parent directory", path.display())
            }
            Self::MissingFileName(path) => {
                write!(formatter, "{} has no file name", path.display())
            }
            Self::TempAllocationFailed(path) => write!(
                formatter,
                "could not allocate a unique temporary file for {}",
                path.display()
            ),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl Error for AtomicFileError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::NotRegularFile(_)
            | Self::TooLarge { .. }
            | Self::ParentNotDirectory(_)
            | Self::MissingParent(_)
            | Self::MissingFileName(_)
            | Self::TempAllocationFailed(_) => None,
        }
    }
}

impl From<io::Error> for AtomicFileError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Resolves an XDG base directory from `env_var`, falling back to
/// `$HOME/<home_fallback>`, requiring an absolute path in either case.
pub(super) fn xdg_dir(env_var: &str, home_fallback: &str) -> Option<PathBuf> {
    xdg_dir_from(
        std::env::var_os(env_var),
        std::env::var_os("HOME"),
        home_fallback,
    )
}

fn xdg_dir_from(
    override_dir: Option<OsString>,
    home: Option<OsString>,
    home_fallback: &str,
) -> Option<PathBuf> {
    override_dir
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(home_fallback))
        })
}

/// Reads a regular, non-symlink file up to `max_bytes`.
///
/// Missing files return `Ok(None)`. Symlinks, directories, special files, and
/// files larger than `max_bytes` are rejected without following links or
/// reading beyond `max_bytes + 1` bytes.
pub(super) fn read_regular_file_bounded(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, AtomicFileError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AtomicFileError::Io(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(AtomicFileError::NotRegularFile(path.to_path_buf()));
    }
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if metadata.len() > limit {
        return Err(AtomicFileError::TooLarge { max_bytes });
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(AtomicFileError::NotRegularFile(path.to_path_buf()));
        }
        Err(error) => return Err(AtomicFileError::Io(error)),
    };
    let opened_metadata = file.metadata()?;
    if !opened_metadata.file_type().is_file() {
        return Err(AtomicFileError::NotRegularFile(path.to_path_buf()));
    }
    if opened_metadata.len() > limit {
        return Err(AtomicFileError::TooLarge { max_bytes });
    }
    let capacity = usize::try_from(opened_metadata.len())
        .unwrap_or(max_bytes)
        .min(max_bytes);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(AtomicFileError::TooLarge { max_bytes });
    }
    Ok(Some(bytes))
}

/// Writes `bytes` to a newly created, `0o600`, `fsync`ed dot-prefixed
/// temporary file in `target`'s parent directory and returns its path.
///
/// Rejects symlink or non-directory parent paths before creating or modifying
/// directory permissions, rejects existing non-regular target paths, and
/// removes the temporary file if writing or syncing fails.
pub(super) fn write_temporary_file(
    target: &Path,
    bytes: &[u8],
    ensure_private_dir: bool,
) -> Result<PathBuf, AtomicFileError> {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| AtomicFileError::MissingParent(target.to_path_buf()))?;
    let file_name = target
        .file_name()
        .ok_or_else(|| AtomicFileError::MissingFileName(target.to_path_buf()))?;

    ensure_parent_and_target(parent, target, ensure_private_dir)?;

    let pid = std::process::id();
    let base_name = file_name.to_string_lossy();
    for _ in 0..TEMP_FILE_ATTEMPTS {
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".{base_name}.{pid}.{sequence}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&temporary)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                    let _ = fs::remove_file(&temporary);
                    return Err(AtomicFileError::Io(error));
                }
                return Ok(temporary);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(AtomicFileError::Io(error)),
        }
    }
    Err(AtomicFileError::TempAllocationFailed(target.to_path_buf()))
}

/// Synchronizes `target`'s parent directory on a best-effort basis after an
/// atomic rename.
///
/// Rename is the point of no return: returning an error on filesystems that
/// reject directory `fsync` would cause callers to roll back state already
/// committed on disk.
pub(super) fn sync_parent(target: &Path) {
    let Some(parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        warn!(
            path = %target.display(),
            "committed file has no parent directory to fsync"
        );
        return;
    };
    let result = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)
        .and_then(|directory| directory.sync_all());
    if let Err(error) = result {
        warn!(
            %error,
            path = %target.display(),
            "file was committed but directory fsync failed"
        );
    }
}

/// Atomically writes `bytes` to `target` via a hardened temporary file,
/// renaming it into place and syncing the parent directory on a best-effort
/// basis.
pub(super) fn atomic_replace_file(
    target: &Path,
    bytes: &[u8],
    ensure_private_dir: bool,
) -> Result<(), AtomicFileError> {
    let temporary = write_temporary_file(target, bytes, ensure_private_dir)?;
    rename_or_cleanup(&temporary, target)?;
    sync_parent(target);
    Ok(())
}

fn ensure_parent_and_target(
    parent: &Path,
    target: &Path,
    ensure_private_dir: bool,
) -> Result<(), AtomicFileError> {
    match fs::symlink_metadata(parent) {
        Ok(metadata) if metadata.file_type().is_dir() => {
            ensure_regular_or_missing_target(target)?;
            if ensure_private_dir {
                fs::set_permissions(parent, Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Ok(_) => Err(AtomicFileError::ParentNotDirectory(parent.to_path_buf())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            if ensure_private_dir {
                builder.mode(0o700);
            }
            builder.create(parent)?;
            let metadata = fs::symlink_metadata(parent)?;
            if !metadata.file_type().is_dir() {
                return Err(AtomicFileError::ParentNotDirectory(parent.to_path_buf()));
            }
            ensure_regular_or_missing_target(target)?;
            if ensure_private_dir {
                fs::set_permissions(parent, Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(error) => Err(AtomicFileError::Io(error)),
    }
}

fn ensure_regular_or_missing_target(target: &Path) -> Result<(), AtomicFileError> {
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(AtomicFileError::NotRegularFile(target.to_path_buf())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AtomicFileError::Io(error)),
    }
}

fn rename_or_cleanup(temporary: &Path, target: &Path) -> Result<(), AtomicFileError> {
    if let Err(error) = fs::rename(temporary, target) {
        let _ = fs::remove_file(temporary);
        return Err(AtomicFileError::Io(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    static TEST_DIR_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let sequence = TEST_DIR_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "denial-atomic-file-{label}-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create test directory");
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn xdg_dir_prefers_absolute_override_and_falls_back_to_absolute_home() {
        assert_eq!(
            xdg_dir_from(
                Some(OsString::from("/custom/config")),
                Some(OsString::from("/home/user")),
                ".config",
            ),
            Some(PathBuf::from("/custom/config"))
        );
        assert_eq!(
            xdg_dir_from(
                Some(OsString::from("relative/config")),
                Some(OsString::from("/home/user")),
                ".config",
            ),
            Some(PathBuf::from("/home/user/.config"))
        );
        assert_eq!(
            xdg_dir_from(
                Some(OsString::new()),
                Some(OsString::from("/home/user")),
                ".local/state",
            ),
            Some(PathBuf::from("/home/user/.local/state"))
        );
        assert_eq!(
            xdg_dir_from(
                Some(OsString::from("relative/cache")),
                Some(OsString::from("relative/home")),
                ".cache",
            ),
            None
        );
        assert_eq!(xdg_dir_from(None, None, ".config"), None);
    }

    #[test]
    fn read_regular_file_bounded_handles_missing_regular_and_exact_limit() {
        let directory = TestDirectory::new("read-ok");
        let missing = directory.0.join("missing.json");
        assert_eq!(read_regular_file_bounded(&missing, 64).unwrap(), None);

        let file = directory.0.join("data.bin");
        let payload = b"0123456789abcdef";
        fs::write(&file, payload).unwrap();
        assert_eq!(
            read_regular_file_bounded(&file, payload.len()).unwrap(),
            Some(payload.to_vec())
        );
        assert_eq!(
            read_regular_file_bounded(&file, payload.len() + 16).unwrap(),
            Some(payload.to_vec())
        );
    }

    #[test]
    fn read_regular_file_bounded_rejects_symlinks_directories_and_oversized_files() {
        let directory = TestDirectory::new("read-reject");
        let regular = directory.0.join("regular.bin");
        fs::write(&regular, b"12345").unwrap();

        assert!(matches!(
            read_regular_file_bounded(&regular, 4),
            Err(AtomicFileError::TooLarge { max_bytes: 4 })
        ));

        let link = directory.0.join("link.bin");
        symlink(&regular, &link).unwrap();
        assert!(matches!(
            read_regular_file_bounded(&link, 64),
            Err(AtomicFileError::NotRegularFile(_))
        ));

        let dangling = directory.0.join("dangling.bin");
        symlink(directory.0.join("absent"), &dangling).unwrap();
        assert!(matches!(
            read_regular_file_bounded(&dangling, 64),
            Err(AtomicFileError::NotRegularFile(_))
        ));

        let subdir = directory.0.join("subdir");
        fs::create_dir(&subdir).unwrap();
        assert!(matches!(
            read_regular_file_bounded(&subdir, 64),
            Err(AtomicFileError::NotRegularFile(_))
        ));
    }

    #[test]
    fn write_and_replace_reject_symlinked_or_non_directory_parent() {
        let directory = TestDirectory::new("bad-parent");
        let real_dir = directory.0.join("real");
        fs::create_dir(&real_dir).unwrap();
        fs::set_permissions(&real_dir, Permissions::from_mode(0o755)).unwrap();

        let symlink_parent = directory.0.join("linked-parent");
        symlink(&real_dir, &symlink_parent).unwrap();
        let target = symlink_parent.join("settings.json");

        assert!(matches!(
            write_temporary_file(&target, b"{}\n", true),
            Err(AtomicFileError::ParentNotDirectory(_))
        ));
        assert_eq!(
            fs::metadata(&real_dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read_dir(&real_dir).unwrap().count(), 0);

        let file_parent = directory.0.join("file-parent");
        fs::write(&file_parent, b"not a dir").unwrap();
        assert!(matches!(
            atomic_replace_file(&file_parent.join("settings.json"), b"{}\n", false),
            Err(AtomicFileError::ParentNotDirectory(_))
        ));
    }

    #[test]
    fn write_and_replace_reject_existing_non_regular_target() {
        let directory = TestDirectory::new("bad-target");
        fs::set_permissions(&directory.0, Permissions::from_mode(0o755)).unwrap();
        let outside = directory.0.join("outside.txt");
        fs::write(&outside, b"original").unwrap();

        let symlink_target = directory.0.join("linked.json");
        symlink(&outside, &symlink_target).unwrap();
        assert!(matches!(
            atomic_replace_file(&symlink_target, b"replacement", true),
            Err(AtomicFileError::NotRegularFile(_))
        ));
        assert_eq!(fs::read(&outside).unwrap(), b"original");
        assert_eq!(
            fs::symlink_metadata(&directory.0)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );

        let dir_target = directory.0.join("dir-target");
        fs::create_dir(&dir_target).unwrap();
        assert!(matches!(
            write_temporary_file(&dir_target, b"replacement", true),
            Err(AtomicFileError::NotRegularFile(_))
        ));
        assert_eq!(
            fs::symlink_metadata(&directory.0)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );

        let leftover_temps = fs::read_dir(&directory.0)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftover_temps, 0);
    }

    #[test]
    fn atomic_replace_sets_permissions_replaces_content_and_cleans_up_on_rename_error() {
        let directory = TestDirectory::new("replace");
        let private_dir = directory.0.join("private");
        let target = private_dir.join("state.json");

        atomic_replace_file(&target, b"first\n", true).unwrap();
        assert_eq!(
            fs::symlink_metadata(&private_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read(&target).unwrap(), b"first\n");

        atomic_replace_file(&target, b"second\n", true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second\n");
        let entries = fs::read_dir(&private_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries, vec![OsString::from("state.json")]);

        // Ensure a non-private directory keeps its permissions when ensure_private_dir is false.
        let shared_dir = directory.0.join("shared");
        fs::create_dir(&shared_dir).unwrap();
        fs::set_permissions(&shared_dir, Permissions::from_mode(0o755)).unwrap();
        let shared_target = shared_dir.join("data.json");
        atomic_replace_file(&shared_target, b"hello\n", false).unwrap();
        assert_eq!(
            fs::symlink_metadata(&shared_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs::symlink_metadata(&shared_target)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // Verify temporary file is dot-prefixed and removed when rename fails.
        let temp = write_temporary_file(&target, b"staged\n", true).unwrap();
        let temp_name = temp.file_name().unwrap().to_string_lossy().into_owned();
        assert!(temp_name.starts_with(".state.json."));
        assert!(temp_name.ends_with(".tmp"));
        let blocking_dir = private_dir.join("blocking");
        fs::create_dir(&blocking_dir).unwrap();
        assert!(matches!(
            rename_or_cleanup(&temp, &blocking_dir),
            Err(AtomicFileError::Io(_))
        ));
        assert!(!temp.exists());

        // Best-effort sync_parent handles valid targets and missing parents without panicking.
        sync_parent(&target);
        sync_parent(&directory.0.join("missing-parent/file.json"));
    }
}
