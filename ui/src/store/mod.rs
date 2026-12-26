//! The stores: signing in, listing their libraries, and getting the files of recipes.
//!
//! GOG and itch.io are used through their web APIs. Epic, Amazon and Steam games are installed by
//! legendary, nile (both Heroic's) and Valve's steamcmd. Sign-ins are kept in
//! ~/.config/kazeta-creator, or Heroic's configuration for its tools.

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

use crate::catalog::{LibraryGame, STORES, norm, store_title};
use crate::command::{Task, lock};
use crate::recipes::{Recipe, SourceDirs};

/// Where the stores' data is
#[derive(Clone, Debug)]
pub struct Stores {
    pub config: PathBuf,
    pub cache: PathBuf,
    /// steamcmd, which keeps its sign-in with it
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
    pub fn status(&self) -> HashMap<String, Status> {
        STORES.iter().map(|(store, _)| {
            let signed_in = match *store {
                "gog" => Ok(gog::token_file(self).is_file()),
                "itch" => Ok(itch::key_file(self).is_file()),
                "epic" => epic::signed_in(self),
                "amazon" => amazon::signed_in(self),
                _ => Ok(steam::user_file(self).is_file()),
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

    /// Signs in, asking for what's needed through the task. `user` is only for Steam. `open` opens a
    /// page in the browser
    pub fn login(&self, store: &str, user: &str, task: &Arc<Task>, open: &dyn Fn(&str)) -> Result<(), String> {
        let _store = store_lock(store);
        match store {
            "gog" => gog::login(self, task, open),
            "itch" => itch::login(self, task, open),
            "epic" => epic::login(self, task),
            "amazon" => amazon::login(self, task),
            _ => steam::login(self, user, task),
        }
    }

    /// Gets the files and game directories a recipe needs that aren't there yet
    pub fn download(&self, recipe: &Recipe, dirs: &SourceDirs, task: &Arc<Task>) -> Result<(), String> {
        let _store = store_lock(&recipe.provider);
        let missing = dirs.missing(recipe);
        let (files, game_dirs): (Vec<PathBuf>, Vec<PathBuf>) = missing.into_iter().partition(|p| dirs.is_file_source(recipe, p));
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
            fetch(&url, file, dirs.hash_of(recipe, name), task)?;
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

/// Downloads a file, which gets its name once complete and checked
fn fetch(url: &str, file: &Path, hash: Option<&str>, task: &Task) -> Result<(), String> {
    let mut part = OsString::from(file);
    part.push(".kazeta-part");
    let part = PathBuf::from(part);
    fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let result = fetch_to(url, &part, task).and_then(|actual| match hash {
        Some(h) if h != actual => Err(format!(
            "The store's {} isn't the version the recipe was made with (its hash is {actual} instead of {h})",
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
    let response = request(url, None, true)?;
    let size = response.body().content_length();
    let mut body = response.into_body().into_reader();
    let mut out = File::create(part).map_err(|e| format!("{}: {e}", part.display()))?;
    let mut hash = Xxh3Default::new();
    let mut buf = vec![0; 1 << 20];
    let mut done = 0u64;
    let mut shown = Instant::now();
    loop {
        if task.is_cancelled() {
            return Err("Cancelled".into());
        }
        let n = body.read(&mut buf).map_err(|e| format!("The download failed: {e}"))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", part.display()))?;
        done += n as u64;
        if let Some(size) = size.filter(|s| *s > 0 && shown.elapsed() > Duration::from_millis(100)) {
            *lock(&task.progress) = Some(done as f32 / size as f32);
            shown = Instant::now();
        }
    }
    if size.is_some_and(|s| s != done) {
        return Err("The download ended too early".into());
    }
    out.sync_all().map_err(|e| format!("{}: {e}", part.display()))?;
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
        return Err(format!("{title} wasn't installed in {} (if Heroic has it installed elsewhere, move or uninstall it there)", dir.display()));
    }
    fs::remove_file(&marker).map_err(|e| format!("{}: {e}", marker.display()))
}

/// One of Heroic's store tools and its configuration: Heroic's configuration (`config`, relative to
/// Heroic's, if it exists) with Heroic's own copy of the tool, which may be newer than the one on
/// PATH; otherwise `own_config` with the tool on PATH, or Heroic's
fn heroic_tool(tool: &str, config: &str, own_config: PathBuf) -> Result<(PathBuf, PathBuf), String> {
    let home = std::env::home_dir().unwrap_or_default();
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let (configs, installs, bin) = if cfg!(windows) {
        (vec![env("APPDATA")], vec![env("LOCALAPPDATA").map(|d| d.join("Programs/heroic"))], format!("win32/{tool}.exe"))
    } else {
        let flatpak = "app/com.heroicgameslauncher.hgl/current/active/files/bin/heroic";
        (vec![Some(home.join(".var/app/com.heroicgameslauncher.hgl/config")), Some(home.join(".config"))],
         vec![Some(Path::new("/var/lib/flatpak").join(flatpak)), Some(home.join(".local/share/flatpak").join(flatpak)), Some("/opt/Heroic".into())],
         format!("linux/{tool}"))
    };
    let heroic = configs.into_iter().flatten().map(|c| c.join("heroic").join(config)).find(|c| c.is_dir());
    let own = installs.into_iter().flatten()
        .map(|d| d.join("resources/app.asar.unpacked/build/bin/x64").join(&bin)).find(|b| b.is_file());
    let path = std::env::split_paths(&env("PATH").unwrap_or_default())
        .map(|d| d.join(format!("{tool}{}", std::env::consts::EXE_SUFFIX))).find(|b| b.is_file());
    let found = if heroic.is_some() { own.or(path) } else { path.or(own) };
    Ok((found.ok_or_else(|| format!("{tool} not found: install Heroic or {tool}"))?, heroic.unwrap_or(own_config)))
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

#[cfg(test)]
mod tests {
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
    fn serve(answer: &'static str) -> String {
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
