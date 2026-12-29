//! The user's own recipes: files in ~/.config/kazeta-creator/recipes, in the format of contentdb.yaml, which are
//! used in addition to its recipes (see `recipes::load`).

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use crate::catalog::Owned;
use crate::command::run_quietly;
use crate::host;
use crate::places::config_dir;

/// How to write a recipe
pub const HELP: &str = "https://github.com/kazetaos/kazeta-creator#create-a-recipe";

pub fn dir() -> PathBuf {
    config_dir().join("recipes")
}

/// The recipe files, by name
pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml" || e == "yml") && p.is_file())
        // (what editors leave next to a file)
        .filter(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    files.sort();
    files
}

/// Differs once a file was added, changed or removed
pub fn state(dir: &Path) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
    files(dir).into_iter().map(|p| {
        let meta = fs::metadata(&p).ok();
        (p, meta.as_ref().and_then(|m| m.modified().ok()), meta.map_or(0, |m| m.len()))
    }).collect()
}

/// An id for a game: only lower case letters, digits and single dashes
fn id_of(owned: &Owned) -> String {
    let words = |text: &str| {
        let text: String = text.to_lowercase().chars().filter(|c| !"'’™®©".contains(*c)).collect();
        text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join("-")
    };
    let id = words(&owned.game.title);
    // titles in other scripts
    if id.is_empty() { words(&format!("{}-{}", owned.store, owned.game.key)) } else { id }
}

/// The file the recipe for a game goes in
pub fn file_for(dir: &Path, owned: &Owned) -> PathBuf {
    dir.join(format!("{}.yaml", id_of(owned)))
}

/// The platform a new recipe is for: Linux only if there's nothing for Windows
pub fn platform(owned: &Owned) -> &'static str {
    let has = |name: &str| owned.game.platforms.iter().any(|p| p == name);
    if has("linux") && !has("windows") { "linux" } else { "windows" }
}

/// Starts a recipe for a game, unless there's a file for it already. `downloads`: the names of the files to
/// download from GOG or itch.io, if they're known
pub fn create(dir: &Path, owned: &Owned, downloads: &[String]) -> Result<PathBuf, String> {
    let path = file_for(dir, owned);
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    fs::create_dir_all(dir).map_err(failed)?;
    match fs::File::create_new(&path) {
        Ok(mut file) => file.write_all(draft(owned, downloads).as_bytes()).map_err(failed)?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(failed(e)),
    }
    Ok(path)
}

fn draft(owned: &Owned, downloads: &[String]) -> String {
    // JSON's strings are YAML's too
    let quoted = |text: &str| serde_json::Value::from(text).to_string();
    let game = &owned.game;
    let platform = platform(owned);
    let linux = platform == "linux";
    let runtime = if linux { "none" } else { "windows" };
    let folder = game.folder.as_deref().unwrap_or(&game.title);
    let source = match owned.store.as_str() {
        store @ ("steam" | "amazon") => format!("     - uri: {}\n", quoted(&format!("{store}://{folder}"))),
        "epic" => format!("     - uri: {}\n       exclude: .egstore\n", quoted(&format!("epic://{folder}"))),
        _ if !downloads.is_empty() => {
            // an installer unpacks its other parts itself
            let is_part = |name: &str| name.ends_with(".bin") && downloads.iter().any(|d| d.ends_with(".exe"));
            let (parts, whole): (Vec<&String>, Vec<&String>) = downloads.iter().partition(|d| is_part(d));
            let source = |name: &String, more: &str| format!("     - uri: {}\n{more}", quoted(&format!("file://{name}")));
            parts.iter().map(|p| source(p, "       process: false\n")).chain(whole.iter().map(|w| source(w, ""))).collect()
        }
        store => {
            let name = match (store, linux) {
                ("gog", false) => "placeholder-installer.exe",
                ("gog", true) => "placeholder-installer.sh",
                _ => "placeholder-game.zip",
            };
            // (the store tells the real names when this one is downloaded)
            format!("     - uri: \"file://{name}\"\n")
        }
    };
    format!(" - name: {}
   id: {}
   provider: {}
   platform: {platform}
   runtime: {runtime}
   exec:
   sources:
{source}", quoted(&game.title), quoted(&id_of(owned)), owned.store)
}

/// Opens a file or directory with the program the system has for it. This can take until that program is closed
pub fn open(path: &Path) -> Result<(), String> {
    let (mut command, args): (Command, Vec<OsString>) = if cfg!(windows) {
        (Command::new("cmd"), vec!["/C".into(), "start".into(), "".into(), path.into()])
    } else {
        (host::command("xdg-open"), vec![path.into()])
    };
    command.args(args);
    let failed = |why: &str| format!("Couldn't open {} ({why})", path.display());
    match run_quietly(command) {
        Ok((true, _, _)) => Ok(()),
        Ok((false, _, messages)) => Err(failed(messages.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no program for it was found"))),
        Err(e) => Err(failed(&e)),
    }
}

/// Shows a file, selected in the file manager. For a game's directory, what's in it
pub fn show(path: &Path) -> Result<(), String> {
    if path.is_dir() || select(path).is_err() {
        return open(folder(path));
    }
    Ok(())
}

/// Not all file managers can do this
#[cfg(target_os = "linux")]
fn select(path: &Path) -> Result<(), String> {
    const NAME: &str = "org.freedesktop.FileManager1";
    // (it takes several, but some open a window for each)
    let uris = [file_uri(path)];
    let bus = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    bus.call_method(Some(NAME), "/org/freedesktop/FileManager1", Some(NAME), "ShowItems", &(&uris[..], "")).map(drop).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn select(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // (it has its own way of quoting, and its status doesn't tell anything)
    Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn().map(drop).map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn select(_: &Path) -> Result<(), String> {
    Err("not supported".into())
}

#[cfg(target_os = "linux")]
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let encoded = path.as_os_str().as_bytes().iter().map(|b| match b {
        b'/' | b'-' | b'.' | b'_' | b'~' => (*b as char).to_string(),
        b if b.is_ascii_alphanumeric() => (*b as char).to_string(),
        b => format!("%{b:02X}"),
    });
    format!("file://{}", encoded.collect::<String>())
}

/// The directory to show for a file or a game's directory
pub fn folder(path: &Path) -> &Path {
    if path.is_dir() { path } else { path.parent().unwrap_or(path) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::LibraryGame;
    use crate::recipes;

    fn owned(store: &str, title: &str, platforms: &[&str], folder: Option<&str>) -> Owned {
        Owned { store: store.into(), game: LibraryGame {
            title: title.into(), key: "12".into(), platforms: platforms.iter().map(|p| p.to_string()).collect(), recipes: vec![],
            folder: folder.map(String::from),
        } }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn makes_uris() {
        assert_eq!(file_uri(Path::new("/a b/é_(64bit)#1%.exe")), "file:///a%20b/%C3%A9_%2864bit%29%231%25.exe");
    }

    #[test]
    fn starts_recipes() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-drafts", std::process::id()));
        for (game, id, platform, uri) in [
            (owned("steam", "Tom's \"Big\" Game™: 2", &["windows", "linux"], Some("Big Game")), "toms-big-game-2", "windows", "steam://Big Game"),
            (owned("gog", "Yes", &["linux", "osx"], None), "yes", "linux", "file://placeholder-installer.sh"),
            (owned("epic", "007", &[], Some("Bond")), "007", "windows", "epic://Bond"),
            (owned("amazon", "A: B", &["windows"], None), "a-b", "windows", "amazon://A: B"),
            (owned("itch", "ゲーム", &["windows"], None), "itch-12", "windows", "file://placeholder-game.zip"),
        ] {
            let path = create(&dir, &game, &[]).unwrap();
            assert_eq!(path, file_for(&dir, &game));
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.starts_with(" - name: ") && !text.contains('#'), "{text}");
            let found = recipes::parse(&text).unwrap();
            let r = &found[0];
            assert_eq!((r.name.as_str(), r.id.as_str(), r.platform.as_str(), r.sources[0].uri.as_deref()), (game.game.title.as_str(), id, platform, Some(uri)));
            assert_eq!((r.provider == game.store, r.runtime.is_none(), &r.exec), (true, platform == "linux", &None));
        }
        assert_eq!(files(&dir).len(), 5);

        let downloads = ["setup_a_(1).exe".to_string(), "setup_a_(1)-1.bin".to_string()];
        let path = create(&dir, &owned("gog", "Parts", &["windows"], None), &downloads).unwrap();
        let found = recipes::parse(&fs::read_to_string(path).unwrap()).unwrap();
        let sources: Vec<_> = found[0].sources.iter().map(|s| (s.uri.as_deref().unwrap(), s.process)).collect();
        assert_eq!(sources, [("file://setup_a_(1)-1.bin", Some(false)), ("file://setup_a_(1).exe", None)]);

        // what the user wrote stays
        let game = owned("gog", "Yes", &["linux"], None);
        let before = state(&dir);
        fs::write(file_for(&dir, &game), "mine").unwrap();
        assert_ne!(state(&dir), before);
        assert_eq!(fs::read_to_string(create(&dir, &game, &[]).unwrap()).unwrap(), "mine");
        fs::remove_dir_all(dir).unwrap();
    }
}
