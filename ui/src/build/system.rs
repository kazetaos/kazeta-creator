//! What the builder needs from the operating system. Building uses Unix tools and file modes; other
//! systems compile, but can't build carts yet.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Whether Ctrl+C was pressed (or the program was asked to end) since `catch_interrupts`
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Makes Ctrl+C stop the work in progress, so it can clean up, instead of the program. A second one
/// ends it
#[cfg(unix)]
pub fn catch_interrupts() {
    extern "C" fn stop(_: libc::c_int) {
        if INTERRUPTED.swap(true, Ordering::Relaxed) {
            unsafe { libc::_exit(130) };
        }
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(signal, stop as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
}

#[cfg(not(unix))]
pub fn catch_interrupts() {}

/// Keeps Ctrl+C from ending this program and those it starts
pub fn ignore_interrupts() {
    #[cfg(unix)]
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe { libc::signal(signal, libc::SIG_IGN) };
    }
}

/// Gives created files and directories the same modes on every machine, so carts get the same hash.
/// Programs started from here inherit it
pub fn set_umask() {
    #[cfg(unix)]
    unsafe { libc::umask(0o022) };
}

/// As root, extraction tools keep the archives' modes and owners instead of applying the umask
pub fn is_root() -> bool {
    #[cfg(unix)]
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    return fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode));
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// chmod +x
pub fn make_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return set_mode(path, std::os::unix::fs::PermissionsExt::mode(&fs::metadata(path)?.permissions()) & 0o7777 | 0o111);
    #[cfg(not(unix))]
    set_mode(path, 0)
}

pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(not(unix))]
    {
        let _ = (target, link);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Whether something is mounted at a directory
pub fn is_mount(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (Ok(here), Ok(above)) = (fs::symlink_metadata(path), fs::symlink_metadata(path.join(".."))) else { return false };
        here.is_dir() && here.dev() != above.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// What a DLC's overlayfs layer deletes or replaces of its game (carts can't: overlayfs marks these with
/// device files and an extended attribute only root can read)
#[cfg(target_os = "linux")]
pub fn deletions(layer: &Path) -> io::Result<Vec<String>> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let mut found = Vec::new();
    let mut dirs = vec![layer.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let shown = |p: &Path| p.strip_prefix(layer).unwrap_or(p).display().to_string();
        let path = CString::new(dir.as_os_str().as_bytes())?;
        let size = unsafe { libc::lgetxattr(path.as_ptr(), c"trusted.overlay.opaque".as_ptr(), std::ptr::null_mut(), 0) };
        if size >= 0 {
            found.push(format!("{}/ (replaced)", shown(&dir)));
        } else {
            let e = io::Error::last_os_error();
            if !matches!(e.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) {
                return Err(e);
            }
        }
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                dirs.push(path);
            } else if meta.file_type().is_char_device() && meta.rdev() == 0 {
                found.push(format!("{} (deleted)", shown(&path)));
            }
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(not(target_os = "linux"))]
pub fn deletions(_layer: &Path) -> io::Result<Vec<String>> {
    Err(io::ErrorKind::Unsupported.into())
}

/// rm -rf, also of what's in directories without write permission
pub fn remove(path: &Path) -> io::Result<()> {
    let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
    if !meta.is_dir() {
        return fs::remove_file(path);
    }
    if fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    let mut dirs = vec![path.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let _ = set_mode(&dir, 0o755);
        dirs.extend(fs::read_dir(&dir)?.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
    }
    fs::remove_dir_all(path)
}
