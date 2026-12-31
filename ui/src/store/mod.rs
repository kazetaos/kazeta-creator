//! The stores: signing in, listing their libraries, and getting the files of recipes.
//!
//! GOG and itch.io are used through their web APIs. Epic, Amazon and Steam games are installed by
//! legendary, nile (both Heroic's) and Valve's steamcmd, which are downloaded when missing. Sign-ins are kept in
//! ~/.config/kazeta-creator; those of Epic and Amazon are Heroic's, when it has them.

mod epic;
mod amazon;
mod gog;
mod itch;
mod steam;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::http::Response;
use xxhash_rust::xxh3::Xxh3Default;

use crate::build::system::make_executable;
use crate::catalog::{LibraryGame, STORES, norm, store_title};
use crate::command::{Task, lock};
use crate::places::{cache_dir, config_dir, data_dir};
use crate::recipes::{Recipe, SourceDirs};
use crate::sources::part_of;

/// Where the stores' data is
#[derive(Clone, Debug)]
pub struct Stores {
    pub config: PathBuf,
    pub cache: PathBuf,
    /// steamcmd, which keeps its sign-in with it. The same one however Kazeta Creator is installed
    pub steamcmd: PathBuf,
}

#[derive(Default, Clone, Debug)]
pub struct Status {
    /// Only tells that a sign-in was kept: it may have expired
    pub signed_in: bool,
    /// Why the store can't be used
    pub error: Option<String>,
}

/// What a recipe needs from its store
struct Wanted<'a> {
    recipe: &'a Recipe,
    /// Game directories to install
    dirs: Vec<PathBuf>,
}

/// A store's tool or sign-in is used by one thread at a time
pub fn store_lock(store: &str) -> MutexGuard<'static, ()> {
    static LOCKS: LazyLock<HashMap<&str, Mutex<()>>> =
        LazyLock::new(|| STORES.iter().map(|s| (s.0, Mutex::new(()))).collect());
    static OTHER: Mutex<()> = Mutex::new(());
    lock(LOCKS.get(store).unwrap_or(&OTHER))
}

impl Stores {
    pub fn new() -> Stores {
        Stores { config: config_dir(), cache: cache_dir(), steamcmd: data_dir().join("steamcmd") }
    }

    /// The Steam account that signed in
    pub fn steam_user(&self) -> Option<String> {
        fs::read_to_string(steam::user_file(self)).ok().map(|u| u.trim().to_string()).filter(|u| !u.is_empty())
    }

    pub fn status(&self) -> HashMap<String, Status> {
        STORES.iter().map(|(store, _)| {
            let signed_in = match *store {
                "gog" => Ok(gog::token_file(self).is_file()),
                "itch" => Ok(itch::key_file(self).is_file()),
                "epic" => epic::signed_in(self),
                "amazon" => amazon::signed_in(self),
                _ => Ok(steam::signed_in(self)),
            };
            let status = match signed_in {
                Ok(signed_in) => Status { signed_in, error: None },
                Err(e) => Status { signed_in: false, error: Some(e) },
            };
            (store.to_string(), status)
        }).collect()
    }

    /// The games of a store's library, with the recipes that use them
    pub fn library(&self, store: &str, recipes: &[Recipe]) -> Result<Vec<LibraryGame>, String> {
        let _store = store_lock(store);
        let recipes: Vec<&Recipe> = recipes.iter()
            .filter(|r| r.provider == store && !r.is_runtime && r.extends.is_none()).collect();
        match store {
            "gog" => gog::Gog::new(self)?.library(&recipes),
            "itch" => itch::Itch::new(self)?.library(&recipes),
            "epic" => epic::library(self, &recipes),
            "amazon" => amazon::library(self, &recipes),
            "steam" => steam::Steam::new(self)?.library(&recipes),
            _ => Err(format!("{store} has no library")),
        }
    }

    /// The names of the files a game is installed from, for a new recipe. `key` is the library's. Only for the
    /// stores with such files (see `SourceDirs::has_files`)
    pub fn installers(&self, store: &str, key: &str, platform: &str) -> Result<Vec<String>, String> {
        let _store = store_lock(store);
        let names = match store {
            "gog" => gog::Gog::new(self)?.installers(key, platform)?,
            "itch" => itch::Itch::new(self)?.upload(key, platform)?.into_iter().collect(),
            _ => return Err(format!("{} has no files to download", store_title(store))),
        };
        if names.is_empty() { Err(format!("it has none for {}", crate::catalog::platform_title(platform))) } else { Ok(names) }
    }

    /// Which of this DLC the Steam account owns, with its names
    pub fn owned_dlc(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        let _store = store_lock("steam");
        steam::Steam::new(self)?.owned(ids)
    }

    /// Signs in, asking for what's needed through the task. `answer` is Steam's user name, or what the
    /// other stores' sign-ins end on, if it's known already. `open` opens a page in the browser
    pub fn login(&self, store: &str, answer: &str, task: &Arc<Task>, open: &dyn Fn(&str)) -> Result<(), String> {
        let _store = store_lock(store);
        match store {
            "gog" => gog::login(self, answer, task, open),
            "itch" => itch::login(self, answer, task, open),
            "epic" => epic::login(self, answer, task),
            "amazon" => amazon::login(self, answer, task),
            _ => steam::login(self, answer, task),
        }
    }

    /// Gets the files and game directories a recipe needs that aren't there yet
    pub fn download(&self, recipe: &Recipe, dirs: &SourceDirs, task: &Arc<Task>) -> Result<(), String> {
        let _store = store_lock(&recipe.provider);
        let missing = dirs.missing(recipe);
        let (files, game_dirs): (Vec<PathBuf>, Vec<PathBuf>) = missing.into_iter().partition(|p| dirs.file_source(recipe, p).is_some());
        if !game_dirs.is_empty() {
            let wanted = Wanted { recipe, dirs: game_dirs };
            match recipe.provider.as_str() {
                "epic" => epic::install(self, &wanted, task)?,
                "amazon" => amazon::install(self, &wanted, task)?,
                "steam" => steam::Steam::new(self)?.install(&wanted, task)?,
                _ => return Err(format!("{} isn't a store games are installed from", store_title(&recipe.provider))),
            }
        }
        if files.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = files.iter().filter_map(|f| Some(f.file_name()?.to_str()?.to_string())).collect();
        task.say(&format!("Looking for the files in your {} library", store_title(&recipe.provider)));
        let gog = if recipe.provider == "gog" { Some(gog::Gog::new(self)?) } else { None };
        let itch = if recipe.provider == "itch" { Some(itch::Itch::new(self)?) } else { None };
        let offered = match (&gog, &itch) {
            (Some(g), _) => g.files(recipe, &names, task)?,
            (_, Some(i)) => i.files(recipe, &names, task)?,
            _ => HashMap::new(),
        };
        // all of them first: a large download is of no use if another file can't be had
        if let Some(name) = names.iter().find(|n| !offered.contains_key(*n)) {
            let mut has: Vec<&str> = offered.keys().map(String::as_str).collect();
            has.sort();
            let has = if has.is_empty() { "nothing (the game isn't in the library)".into() } else { has.join(", ") };
            return Err(format!("{} doesn't offer {name}; it has: {has}", store_title(&recipe.provider)));
        }
        for (file, name) in files.iter().zip(&names) {
            let url = match (&gog, &itch) {
                (Some(g), _) => g.link(&offered[name])?,
                (_, Some(i)) => i.link(&offered[name])?,
                _ => unreachable!("files are only offered by GOG and itch.io"),
            };
            task.say(&format!("Downloading {name}"));
            fetch(&url, file, dirs.file_source(recipe, file).and_then(|s| s.xxh3sum.as_deref()), task)?;
        }
        Ok(())
    }
}

/// The recipes' ids by the key of the game they use, among the library's (key, title)
fn recipes_by_title(recipes: &[&Recipe], games: &[(String, String)]) -> HashMap<String, Vec<String>> {
    let titles: Vec<String> = games.iter().map(|g| norm(&g.1)).collect();
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for r in recipes {
        for i in match_titles(&r.name, &titles) {
            out.entry(games[i].0.clone()).or_default().push(r.id.clone());
        }
    }
    out
}

/// The normalized titles matching a recipe's name: the same title, else titles containing the name
/// (an edition: "Sea of Stars: Sunset Edition"), else titles the name contains ("Fallout" only for a
/// "Fallout 3" with no title of its own)
fn match_titles(name: &str, titles: &[String]) -> Vec<usize> {
    let name = norm(name);
    if name.is_empty() {
        return Vec::new();
    }
    let find = |f: &dyn Fn(&str) -> bool| -> Vec<usize> {
        titles.iter().enumerate().filter(|(_, t)| !t.is_empty() && f(t)).map(|(i, _)| i).collect()
    };
    [find(&|t| t == name), find(&|t| t.contains(&name)), find(&|t| name.contains(t))]
        .into_iter().find(|f| !f.is_empty()).unwrap_or_default()
}

// ---- web

#[derive(Debug)]
struct WebError {
    /// The HTTP status, if the server answered
    status: Option<u16>,
    text: String,
}

impl From<WebError> for String {
    fn from(e: WebError) -> String {
        e.text
    }
}

fn agent() -> &'static ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
        ureq::Agent::new_with_config(ureq::Agent::config_builder()
            .user_agent("kazeta-creator")
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .build())
    });
    &AGENT
}

/// `redirects`: whether to follow them. The authorization isn't sent on
fn request(url: &str, auth: Option<&str>, redirects: bool) -> Result<Response<ureq::Body>, WebError> {
    // without the query, which can hold keys and codes
    let place = url.split('?').next().unwrap_or(url);
    let mut r = agent().get(url).config();
    if !redirects {
        r = r.max_redirects(0).max_redirects_will_error(false);
    }
    let mut r = r.build();
    if let Some(auth) = auth {
        r = r.header("Authorization", format!("Bearer {auth}"));
    }
    let response = r.call().map_err(|e| WebError { status: None, text: format!("{place}: {e}") })?;
    let status = response.status().as_u16();
    if status >= 400 {
        return Err(WebError { status: Some(status), text: format!("{place} answered {}", response.status()) });
    }
    Ok(response)
}

fn get_json(url: &str, auth: Option<&str>) -> Result<Value, WebError> {
    // store APIs sometimes answer 5xx for a while
    let mut waits = [2, 10, 30].iter();
    let response = loop {
        match request(url, auth, true) {
            Err(WebError { status: Some(500..), text }) => match waits.next() {
                Some(s) => thread::sleep(Duration::from_secs(*s)),
                None => return Err(WebError { status: Some(500), text }),
            },
            other => break other?,
        }
    };
    let place = url.split('?').next().unwrap_or(url);
    let bad = |e: &dyn std::fmt::Display| WebError { status: None, text: format!("{place}: {e}") };
    let mut text = String::new();
    response.into_body().into_reader().take(256 << 20).read_to_string(&mut text).map_err(|e| bad(&e))?;
    serde_json::from_str(&text).map_err(|e| bad(&e))
}

/// A small file's text. `timeout` is for all of it
pub fn get_text(url: &str, timeout: Duration) -> Result<String, String> {
    let fail = |e: ureq::Error| format!("{url}: {e}");
    let mut response = agent().get(url).config().timeout_global(Some(timeout)).http_status_as_error(true).build().call().map_err(fail)?;
    response.body_mut().with_config().limit(64 << 20).read_to_string().map_err(fail)
}

/// Downloads a file, which gets its name once complete and checked
fn fetch(url: &str, file: &Path, hash: Option<&str>, task: &Task) -> Result<(), String> {
    let part = part_of(file);
    fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let result = fetch_to(url, &part, task).and_then(|actual| match hash {
        Some(h) if h != actual => Err(format!(
            "The store's {} isn't the version the recipe was made with (its checksum is {actual} instead of {h})",
            file.file_name().unwrap_or_default().to_string_lossy())),
        _ => fs::rename(&part, file).map_err(|e| format!("{}: {e}", file.display())),
    });
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    *lock(&task.progress) = None;
    result
}

fn fetch_to(url: &str, part: &Path, task: &Task) -> Result<String, String> {
    download(url, part, &|| task.is_cancelled(), &mut |p| *lock(&task.progress) = Some(p))
}

/// Downloads a file and returns its hash. `progress`: 0 to 1, if the server tells the size
pub fn download(url: &str, to: &Path, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(f32)) -> Result<String, String> {
    let response = request(url, None, true)?;
    let size = response.body().content_length();
    let mut body = response.into_body().into_reader();
    let mut out = File::create(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut hash = Xxh3Default::new();
    let mut buf = vec![0; 1 << 20];
    let mut done = 0u64;
    let mut shown = Instant::now();
    loop {
        if cancelled() {
            return Err("Cancelled".into());
        }
        let n = body.read(&mut buf).map_err(|e| format!("The download failed: {e}"))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", to.display()))?;
        done += n as u64;
        if let Some(size) = size.filter(|s| *s > 0 && shown.elapsed() > Duration::from_millis(100)) {
            progress(done as f32 / size as f32);
            shown = Instant::now();
        }
    }
    if size.is_some_and(|s| s != done) {
        return Err("The download ended too early".into());
    }
    out.sync_all().map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(format!("{:016x}", hash.digest()))
}

fn encode(text: &str) -> String {
    text.bytes().map(|b| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).filter(|_| bytes[i] == b'%')
            .and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---- files

/// Writes a file only the user can read
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let part = path.with_extension("part");
    let result = (|| {
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let _ = fs::remove_file(&part);
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&part)?.write_all(text.as_bytes())?;
        fs::rename(&part, path)
    })();
    result.map_err(|e: std::io::Error| format!("{}: {e}", path.display()))
}

/// The file marking a game directory whose installation hasn't finished: Epic's and Amazon's tools
/// install in place, and continue when run again
pub fn incomplete(dir: &Path) -> PathBuf {
    let mut name = OsString::from(dir);
    name.push(".incomplete");
    name.into()
}

/// Installs a game in place with `run`, marking it incomplete meanwhile
fn install_in_place(dir: &Path, title: &str, run: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let marker = incomplete(dir);
    fs::create_dir_all(dir.parent().unwrap_or(Path::new("."))).and_then(|_| fs::write(&marker, ""))
        .map_err(|e| format!("{}: {e}", marker.display()))?;
    run()?;
    if !dir.is_dir() {
        return Err(format!("{title} wasn't installed in {}", dir.display()));
    }
    fs::remove_file(&marker).map_err(|e| format!("{}: {e}", marker.display()))
}

/// Heroic's store tools: legendary (Epic) and nile (Amazon). Heroic's copy or an installed one is used,
/// else a release downloaded from its project
struct HeroicTool {
    name: &'static str,
    /// Where Heroic keeps the tool's configuration, relative to its own
    shared: &'static str,
    version: &'static str,
    /// The release's files for Linux and Windows (x86-64), and their hashes
    linux: (&'static str, &'static str),
    windows: (&'static str, &'static str),
    /// Whether the Linux one is a Python program
    needs_python: bool,
}

impl HeroicTool {
    /// Heroic's configuration of the tool, if it has one
    fn heroic_config(&self) -> Option<PathBuf> {
        let home = std::env::home_dir().unwrap_or_default();
        let configs = if cfg!(windows) {
            vec![std::env::var_os("APPDATA").map(PathBuf::from)]
        } else {
            vec![Some(home.join(".var/app/com.heroicgameslauncher.hgl/config")), Some(home.join(".config"))]
        };
        configs.into_iter().flatten().map(|c| c.join("heroic").join(self.shared)).find(|c| c.is_dir())
    }

    /// Prepares the directory of the tool's configuration, `own`. It's Kazeta Creator's own, so the tool
    /// keeps the games it installs here apart from Heroic's (it would update a game Heroic installed there
    /// instead of installing it here). Only the sign-in is shared with Heroic, when that has one
    fn configure(&self, own: &Path) -> Result<(), String> {
        fs::create_dir_all(own).map_err(|e| format!("{}: {e}", own.display()))?;
        share_sign_in(self.heroic_config().as_deref(), own)
    }

    fn find(&self) -> Option<PathBuf> {
        let home = std::env::home_dir().unwrap_or_default();
        let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let (installs, bin) = if cfg!(windows) {
            (vec![env("LOCALAPPDATA").map(|d| d.join("Programs/heroic"))], format!("win32/{}.exe", self.name))
        } else {
            let flatpak = "app/com.heroicgameslauncher.hgl/current/active/files/bin/heroic";
            (vec![Some(Path::new("/var/lib/flatpak").join(flatpak)), Some(home.join(".local/share/flatpak").join(flatpak)), Some("/opt/Heroic".into())],
             format!("linux/{}", self.name))
        };
        let bundled = installs.into_iter().flatten()
            .map(|d| d.join("resources/app.asar.unpacked/build/bin/x64").join(&bin)).find(|b| b.is_file());
        let path = on_path(self.name);
        // Heroic's copy may be newer than the one on PATH, and wrote its sign-in
        if self.heroic_config().is_some() { bundled.or(path) } else { path.or(bundled) }
    }

    /// The tool, downloaded when missing
    fn get(&self, stores: &Stores, task: &Task) -> Result<PathBuf, String> {
        if let Some(found) = self.find() {
            return Ok(found);
        }
        let name = self.name;
        if cfg!(not(target_arch = "x86_64")) {
            return Err(format!("{name} not found: install Heroic or {name}"));
        }
        if self.needs_python && cfg!(unix) && on_path("python3").is_none() {
            return Err(format!("{name} needs python3, which isn't installed"));
        }
        let (url, hash) = if cfg!(windows) { self.windows } else { self.linux };
        let file = stores.cache.join("tools").join(format!("{name}-{}{}", self.version, std::env::consts::EXE_SUFFIX));
        if file.is_file() {
            return Ok(file);
        }
        task.say(&format!("Downloading {name} {}", self.version));
        let fail = |e: std::io::Error| format!("{}: {e}", file.display());
        fs::create_dir_all(stores.cache.join("tools")).map_err(fail)?;
        let part = file.with_extension("part");
        let result = fetch_to(url, &part, task).map_err(|e| format!("Can't download {name}: {e}")).and_then(|actual| {
            if actual != hash {
                return Err(format!("Can't download {name}: {url} has the checksum {actual} instead of {hash}"));
            }
            make_executable(&part).and_then(|_| fs::rename(&part, &file)).map_err(fail)
        });
        *lock(&task.progress) = None;
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result.map(|_| file)
    }
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join(format!("{program}{}", std::env::consts::EXE_SUFFIX))).find(|b| b.is_file())
}

/// Links Heroic's sign-in into our own configuration of a tool, unless that has one itself. The tools
/// write to these files in place, so a renewed sign-in reaches Heroic too: with a copy, renewing one
/// would end the other
fn share_sign_in(heroic: Option<&Path>, own: &Path) -> Result<(), String> {
    // legendary's, and nile's: the account and its encrypted tokens
    let is_sign_in = |name: &str| name == "user.json" || name == "current_user.json" || name.ends_with(".enc");
    let files = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(is_sign_in)).collect()
    };
    let ours = files(own);
    if ours.iter().any(|f| !f.is_symlink()) {
        return Ok(());
    }
    let theirs = heroic.map(files).unwrap_or_default();
    let is_linked = |f: &PathBuf| fs::read_link(own.join(f.file_name().unwrap_or_default())).is_ok_and(|l| l == *f);
    if ours.len() == theirs.len() && theirs.iter().all(is_linked) {
        return Ok(());
    }
    for link in ours {
        fs::remove_file(&link).map_err(|e| format!("{}: {e}", link.display()))?;
    }
    #[cfg(unix)]
    for file in theirs {
        let link = own.join(file.file_name().unwrap_or_default());
        std::os::unix::fs::symlink(&file, &link).map_err(|e| format!("{}: {e}", link.display()))?;
    }
    Ok(())
}

/// Makes a tool forget a game whose directory was deleted, which it would otherwise take for installed.
/// `remove` takes the game out of the tool's list, and tells whether it was there
fn forget_deleted(dir: &Path, installed: &Path, remove: impl FnOnce(&mut Value) -> bool) -> Result<(), String> {
    if dir.exists() {
        return Ok(());
    }
    let Some(mut list) = fs::read(installed).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return Ok(()) };
    if remove(&mut list) { write_private(installed, &list.to_string()) } else { Ok(()) }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// An id, which the APIs give as a number or as text
fn id_text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_string)
}

fn unique<T: Clone + Eq + std::hash::Hash>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    items.into_iter().filter(|i| seen.insert(i.clone())).collect()
}

/// What to do in the browser, or for Steam in steamcmd, to sign in
pub fn sign_in_help(store: &str) -> &'static str {
    match store {
        "gog" => "Sign in with your browser. You end up on a blank page: copy its address and paste it here.",
        "itch" => "Sign in with your browser, click “Generate new API key”, copy the key and paste it here.",
        "epic" => "Sign in with your browser. It then shows a short text: copy the “authorizationCode” in it and paste it here.",
        "amazon" => "Sign in with your browser. Then copy the address of the page you end up on and paste it here.",
        _ => "Answer what Steam asks for. If your account uses the Steam mobile app, it may ask you to confirm there.",
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn matches_titles() {
        let titles: Vec<String> = ["Fallout", "Sea of Stars: Sunset Edition", "Celeste™", "Celeste 64", "!!!"].map(norm).into();
        assert_eq!(match_titles("Celeste", &titles), [2]);
        assert_eq!(match_titles("Sea of Stars", &titles), [1]);
        assert_eq!(match_titles("Fallout 3", &titles), [0]);
        assert!(match_titles("Doom", &titles).is_empty() && match_titles("?", &titles).is_empty());
    }

    #[test]
    fn encodes() {
        assert_eq!(encode("https://a.b/c?d=é"), "https%3A%2F%2Fa.b%2Fc%3Fd%3D%C3%A9");
        assert_eq!(decode("setup%20a%C3%A9%.exe"), "setup aé%.exe");
    }

    /// A web server for one answer
    pub fn serve(answer: &'static str) -> String {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", server.local_addr().unwrap());
        thread::spawn(move || {
            let (mut c, _) = server.accept().unwrap();
            let _ = c.read(&mut [0; 4096]);
            c.write_all(answer.as_bytes()).unwrap();
        });
        url
    }

    #[test]
    fn downloads_whole_checked_files_only() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-fetch", std::process::id()));
        let file = dir.join("game.zip");
        let task = Task::default();
        let whole = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
        let hash = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(b"hello"));
        assert!(fetch(&serve(whole), &file, Some("0123"), &task).unwrap_err().contains("version"));
        assert!(fetch(&serve("HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nhello"), &file, None, &task).is_err());
        assert!(fetch(&serve("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"), &file, None, &task).unwrap_err().contains("404"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fetch(&serve(whole), &file, Some(&hash), &task).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"hello");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn shares_heroics_sign_in() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-share", std::process::id()));
        let (heroic, own) = (dir.join("heroic"), dir.join("own"));
        fs::create_dir_all(&heroic).unwrap();
        fs::create_dir_all(&own).unwrap();
        for f in ["user.json", "installed.json", "a.enc"] {
            fs::write(heroic.join(f), "heroic").unwrap();
        }
        for _ in 0..2 {
            share_sign_in(Some(&heroic), &own).unwrap();
            assert_eq!(fs::read_dir(&own).unwrap().count(), 2);
        }
        fs::write(own.join("user.json"), "renewed").unwrap();
        assert_eq!(fs::read_to_string(heroic.join("user.json")).unwrap(), "renewed");
        // signed out of Heroic, then signed in here
        fs::remove_file(heroic.join("user.json")).unwrap();
        fs::remove_file(heroic.join("a.enc")).unwrap();
        share_sign_in(Some(&heroic), &own).unwrap();
        assert_eq!(fs::read_dir(&own).unwrap().count(), 0);
        fs::write(own.join("user.json"), "own").unwrap();
        fs::write(heroic.join("user.json"), "heroic").unwrap();
        share_sign_in(Some(&heroic), &own).unwrap();
        assert_eq!(fs::read_to_string(own.join("user.json")).unwrap(), "own");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forgets_deleted_games() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-forget", std::process::id()));
        fs::create_dir_all(dir.join("there")).unwrap();
        let list = dir.join("installed.json");
        fs::write(&list, r#"{"a": 1, "b": 2}"#).unwrap();
        let forget = |game: &str| forget_deleted(&dir.join(game), &list, |l| l.as_object_mut().is_some_and(|l| l.remove("a").is_some()));
        forget("there").unwrap();
        assert!(fs::read_to_string(&list).unwrap().contains("\"a\""));
        forget("gone").unwrap();
        assert_eq!(fs::read_to_string(&list).unwrap(), r#"{"b":2}"#);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-private", std::process::id()));
        let file = dir.join("key");
        write_private(&file, "a").unwrap();
        write_private(&file, "b").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "b");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }
}
