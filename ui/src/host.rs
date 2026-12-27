//! How Kazeta Creator is installed: started from a copy of the repository, or as an AppImage or Flatpak,
//! which bring the recipes and the programs that make carts (see packaging/). And how a Flatpak uses
//! programs of the system it runs on, which it doesn't see.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

/// Releases are named after their tag
pub const VERSION: &str = match option_env!("KAZETA_CREATOR_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// The directory with the package's `bin`, `lib` and `share`
fn prefix() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.parent()?.to_path_buf())
}

/// The directory of a package's recipes. None for a copy of the repository
pub fn packaged_recipes() -> Option<&'static Path> {
    static DIR: LazyLock<Option<PathBuf>> = LazyLock::new(||
        prefix().map(|p| p.join("share/kazeta-creator")).filter(|d| d.join("contentdb.yaml").is_file()));
    DIR.as_deref()
}

/// Puts a package's own programs before the system's, so its carts get the same hash everywhere. Has to be
/// called before any thread is started
pub fn use_packaged_tools() {
    let Some(tools) = prefix().map(|p| p.join("lib/kazeta-creator/bin")).filter(|d| d.is_dir()) else { return };
    let path = std::env::var_os("PATH").unwrap_or_default();
    if let Ok(path) = std::env::join_paths([tools].into_iter().chain(std::env::split_paths(&path))) {
        unsafe { std::env::set_var("PATH", path) };
    }
}

const FLATPAK_INFO: &str = "/.flatpak-info";

pub fn in_flatpak() -> bool {
    static FLATPAK: LazyLock<bool> = LazyLock::new(|| cfg!(target_os = "linux") && Path::new(FLATPAK_INFO).is_file());
    *FLATPAK
}

/// Runs a program of the system. It gets this one's output and SIGTERM, and goes on if this one is killed
pub fn command(program: &str) -> Command {
    if !in_flatpak() {
        return Command::new(program);
    }
    let mut command = Command::new("flatpak-spawn");
    // the current directory may not exist outside of the sandbox
    command.args(["--host", "--directory=/", program]);
    command
}

/// The system's command that runs this program, for pkexec. Root can't read an AppImage mounted by the
/// user, but can mount the AppImage itself; outside of a Flatpak its files are somewhere else
pub fn own_command() -> Result<OsString, String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    if in_flatpak() {
        let info = fs::read_to_string(FLATPAK_INFO).map_err(|e| format!("{FLATPAK_INFO}: {e}"))?;
        let dir = app_path(&info).ok_or("the Flatpak's directory wasn't found")?;
        return Ok(Path::new(dir).join("bin").join(program.file_name().unwrap_or_default()).into());
    }
    // (these are also set for programs that another AppImage starts)
    if let (Some(image), Some(dir)) = (std::env::var_os("APPIMAGE"), std::env::var_os("APPDIR")) {
        if program.starts_with(dir) {
            return Ok(image);
        }
    }
    Ok(program.into())
}

fn app_path(info: &str) -> Option<&str> {
    info.lines().find_map(|l| l.strip_prefix("app-path="))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_flatpak() {
        let info = "[Application]\nname=org.kazeta.creator\n\n[Instance]\ninstance-id=1\napp-path=/var/lib/flatpak/app/x/files\n";
        assert_eq!(app_path(info), Some("/var/lib/flatpak/app/x/files"));
        assert_eq!(app_path("[Instance]\n"), None);
    }

    #[test]
    fn is_not_packaged() {
        assert_eq!(packaged_recipes(), None);
        assert_eq!(own_command().unwrap(), std::env::current_exe().unwrap());
    }
}
