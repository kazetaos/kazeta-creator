//! The files carts are made from that Kazeta Creator downloaded, which it keeps to make them again: the
//! stores' games, and what recipes take from the web.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::build::system::remove;
use crate::catalog::STORES;
use crate::recipes::{ICON, Recipe, SourceDirs};
use crate::store::incomplete;

/// Where files from the web are, next to the stores' directories
pub const WEB: &str = "web";
/// What stands for a store in the files read from discs
pub const DISC: &str = "disc";

/// What the names of unfinished downloads end with: files, and Steam's games
pub const PART: &str = ".kazeta-part";
const STEAM_PART: &str = ".part";

/// A downloaded file, or the directory of an installed game
#[derive(Clone, Debug, PartialEq)]
pub struct SourceFile {
    pub path: PathBuf,
    /// Its name, without what marks an unfinished download
    pub name: String,
    pub size: u64,
    /// When it was downloaded (Unix time)
    pub time: u64,
    pub complete: bool,
    /// The store it's from, None for files from the web
    pub store: Option<String>,
    /// The platform of an installed game
    pub platform: Option<String>,
    /// The web address, if a recipe has it
    pub url: Option<String>,
    /// Whether it's only used as an icon
    pub is_icon: bool,
    /// Indexes of the recipes that use it
    pub used_by: Vec<usize>,
}

/// An unfinished download's name until it's complete
pub fn part_of(file: &Path) -> PathBuf {
    let mut name = OsString::from(file);
    name.push(PART);
    name.into()
}

struct Use<'a> {
    recipes: Vec<usize>,
    url: Option<&'a str>,
    is_icon: bool,
}

/// Everything that was downloaded, the largest first. Reads whole game directories for their sizes
pub fn list(dirs: &SourceDirs, recipes: &[Recipe]) -> Vec<SourceFile> {
    let mut uses: HashMap<PathBuf, Use> = HashMap::new();
    for (i, r) in recipes.iter().enumerate() {
        for s in &r.sources {
            let web = dirs.web_file(s);
            let url = s.uri.as_deref().filter(|_| web.is_some());
            let Some(path) = web.or_else(|| dirs.own(r, s)) else { continue };
            let is_icon = s.destination.as_deref() == Some(ICON) || s.kind.as_deref() == Some("icon")
                || s.uri.as_deref().is_some_and(|u| u.ends_with(".ico"));
            let u = uses.entry(path).or_insert(Use { recipes: Vec::new(), url, is_icon: true });
            u.is_icon &= is_icon;
            if !u.recipes.contains(&i) {
                u.recipes.push(i);
            }
        }
    }
    let mut out = Vec::new();
    let mut add = |path: PathBuf, store: Option<&str>, platform: Option<&str>| {
        let Some(full) = path.file_name().and_then(|n| n.to_str()) else { return };
        // (the marker of a game that isn't complete)
        if platform.is_some() && full.ends_with(".incomplete") {
            return;
        }
        let ending = if platform.is_some() { STEAM_PART } else { PART };
        let name = full.strip_suffix(ending).unwrap_or(full).to_string();
        let Ok(meta) = fs::symlink_metadata(&path) else { return };
        let used = uses.get(&path.with_file_name(&name));
        out.push(SourceFile {
            size: size_of(&path),
            time: meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
            complete: name == full && !incomplete(&path).exists(),
            store: store.map(String::from),
            platform: platform.map(String::from),
            url: used.and_then(|u| u.url).map(String::from),
            is_icon: used.is_some_and(|u| u.is_icon),
            used_by: used.map(|u| u.recipes.clone()).unwrap_or_default(),
            name, path,
        });
    };
    for dir in entries(&dirs.sources.join(WEB)) {
        entries(&dir).into_iter().for_each(|f| add(f, None, None));
    }
    // only where this program puts downloads: the user can have chosen a directory with other things in it
    for (store, _) in STORES {
        let dir = dirs.sources.join(store);
        if SourceDirs::has_files(store) {
            entries(&dir).into_iter().filter(|f| f.is_file()).for_each(|f| add(f, Some(store), None));
            continue;
        }
        for platform in ["windows", "linux"] {
            entries(&dir.join(platform)).into_iter().filter(|d| d.is_dir()).for_each(|d| add(d, Some(store), Some(platform)));
        }
    }
    // from discs: images, and files in a directory for each game
    for path in entries(&dirs.sources.join("disc")) {
        let files = if path.is_dir() { entries(&path) } else { vec![path] };
        files.into_iter().filter(|f| f.is_file()).for_each(|f| add(f, Some(DISC), None));
    }
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    out
}

/// What a group of source files is for
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum For {
    /// A game, by name: its recipes for several stores and platforms are together
    Game(String),
    Several,
    Nothing,
}

#[derive(Debug)]
pub struct Group {
    pub of: For,
    /// Indexes of the files, in their order
    pub files: Vec<usize>,
    pub size: u64,
}

/// Groups some of the files by game, the largest first, then those of several games or none
pub fn by_game(files: &[SourceFile], some: &[usize], recipes: &[Recipe]) -> Vec<Group> {
    let mut groups: HashMap<For, Group> = HashMap::new();
    for i in some {
        let mut names = files[*i].used_by.iter().map(|r| &recipes[*r].name);
        let of = match names.next() {
            None => For::Nothing,
            Some(name) if names.all(|n| n == name) => For::Game(name.clone()),
            Some(_) => For::Several,
        };
        let group = groups.entry(of.clone()).or_insert(Group { of, files: Vec::new(), size: 0 });
        group.files.push(*i);
        group.size += files[*i].size;
    }
    let mut out: Vec<Group> = groups.into_values().collect();
    let place = |g: &Group| match &g.of {
        For::Game(name) => (0, name.clone()),
        For::Several => (1, String::new()),
        For::Nothing => (2, String::new()),
    };
    out.sort_by_key(|g| (place(g).0, std::cmp::Reverse(g.size), place(g).1));
    out
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect()
}

/// The size of a file or of all in a directory, without following links
fn size_of(path: &Path) -> u64 {
    let mut size = 0;
    let mut left = vec![path.to_path_buf()];
    while let Some(path) = left.pop() {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => left.extend(entries(&path)),
            Ok(meta) => size += meta.len(),
            Err(_) => {}
        }
    }
    size
}

/// The files that only these recipes use
pub fn only_used_by(files: Vec<SourceFile>, recipes: &[usize]) -> Vec<SourceFile> {
    files.into_iter().filter(|f| !f.used_by.is_empty() && f.used_by.iter().all(|r| recipes.contains(r))).collect()
}

pub fn delete(file: &SourceFile) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", file.path.display());
    let marker = incomplete(&file.path);
    if file.platform.is_some() {
        // what's left if this is stopped isn't taken for the whole game
        fs::write(&marker, "").map_err(fail)?;
    }
    remove(&file.path).map_err(fail)?;
    if file.platform.is_some() {
        fs::remove_file(&marker).map_err(fail)?;
    } else if let Some(dir) = file.path.parent().filter(|_| file.store.as_deref().is_none_or(|s| s == DISC)) {
        // these have directories of their own, which can have another file
        let _ = fs::remove_dir(dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_shared_files() {
        let file = |name: &str, used_by: &[usize]| SourceFile {
            path: name.into(), name: name.into(), size: 1, time: 0, complete: true, store: None, platform: None, url: None, is_icon: false,
            used_by: used_by.to_vec(),
        };
        let files = vec![file("own", &[2]), file("shared", &[1, 2]), file("unused", &[]), file("other", &[1]), file("both", &[2, 3])];
        assert_eq!(only_used_by(files, &[2, 3]).iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["own", "both"]);
    }

    #[test]
    fn lists_and_deletes() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-downloaded", std::process::id()));
        let recipes = crate::recipes::parse("
- {name: A, id: a, provider: steam, platform: linux, sources: [{uri: 'steam://A', branch: old}, {uri: 'https://x.org/a.ico', type: icon, xxh3sum: aa}]}
- {name: B, id: b, provider: gog, platform: linux, sources: [{uri: 'file://b.sh'}, {uri: 'https://x.org/lib.zip', xxh3sum: bb}, {uri: 'https://x.org/none.zip'}]}
- {name: C, id: c, provider: epic, platform: windows, sources: [{uri: 'epic://C'}, {uri: 'https://y.org/lib.zip', xxh3sum: bb}]}
- {name: D, id: d, provider: disc, platform: windows, sources: [{uri: 'disc://INSTALL.EXE'}]}
").unwrap();
        let dirs = SourceDirs { sources: dir.join("sources"), files: vec![dir.join("files")], steam: dir.join("s"), heroic: dir.join("h"), installers: None };
        let unchecked = dirs.web_file(&recipes[1].sources[2]).unwrap();
        let put = |path: &Path, size: usize| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![0; size]).unwrap();
        };
        put(&dir.join("sources/steam/linux/A@old/sub/data"), 100);
        put(&dir.join("sources/steam/windows/Z.part/data"), 90);
        put(&dir.join("sources/epic/windows/C/data"), 80);
        put(&dir.join("sources/epic/windows/C.incomplete"), 0);
        put(&dir.join("sources/gog/b.sh"), 70);
        put(&dir.join("sources/web/bb/lib.zip"), 60);
        put(&dir.join("sources/web/aa/a.ico.kazeta-part"), 50);
        put(&unchecked, 40);
        put(&dir.join("sources/disc/d/INSTALL.EXE"), 30);
        put(&dir.join("sources/disc/e.iso"), 20);
        // not this program's
        put(&dir.join("sources/humble/own.zip"), 10);
        put(&dir.join("sources/steam/note.txt"), 10);
        put(&dir.join("files/h.zip"), 10);

        let found = list(&dirs, &recipes);
        let shown: Vec<_> = found.iter().map(|f| (f.name.as_str(), f.size, f.complete, &f.used_by[..], f.is_icon)).collect();
        assert_eq!(shown, [
            ("A@old", 100, true, &[0][..], false), ("Z", 90, false, &[], false), ("C", 80, false, &[2], false), ("b.sh", 70, true, &[1], false),
            ("lib.zip", 60, true, &[1, 2], false), ("a.ico", 50, false, &[0], true), ("none.zip", 40, true, &[1], false),
            ("INSTALL.EXE", 30, true, &[3], false), ("e.iso", 20, true, &[], false),
        ]);
        assert_eq!(found[4].url.as_deref(), Some("https://x.org/lib.zip"));
        let groups: Vec<_> = by_game(&found, &(0..found.len()).collect::<Vec<_>>(), &recipes).into_iter().map(|g| (g.of, g.files, g.size)).collect();
        let game = |name: &str| For::Game(name.into());
        assert_eq!(groups, [
            (game("A"), vec![0, 5], 150), (game("B"), vec![3, 6], 110), (game("C"), vec![2], 80), (game("D"), vec![7], 30),
            (For::Several, vec![4], 60), (For::Nothing, vec![1, 8], 110),
        ]);
        for f in &found {
            delete(f).unwrap();
        }
        assert!(list(&dirs, &recipes).is_empty());
        assert!(entries(&dir.join("sources/web")).is_empty() && entries(&dir.join("sources/epic/windows")).is_empty());
        assert!(dir.join("sources/humble/own.zip").is_file() && dir.join("files/h.zip").is_file());
        fs::remove_dir_all(dir).unwrap();
    }
}
