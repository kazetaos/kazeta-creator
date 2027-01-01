//! The recipes of contentdb.yaml and the user's own, and where the games' files they need are.

use std::fmt;
use std::fs;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde::de::{Deserializer, Error, MapAccess, SeqAccess, Visitor};

use crate::build::is_safe_id;
use crate::checksums::{self, Checksums};
use crate::host::{VERSION, packaged_recipes};
use crate::local;
use crate::places::cache_dir;
use crate::sources::WEB;
use crate::store::incomplete;

pub const ICON: &str = "org.kazeta.icon.png";

/// Strings are read as written in the file: a hash made only of digits stays the same text
#[derive(Deserialize)]
struct RawRecipe {
    name: String,
    id: String,
    xxh3sum: Option<String>,
    provider: Option<String>,
    platform: Option<String>,
    runtime: Option<String>,
    steam_app_id: Option<String>,
    kind: Option<String>,
    base: Option<String>,
    extends: Option<String>,
    exec: Option<String>,
    path: Option<String>,
    env: Option<Pairs<String>>,
    gamescope: Option<String>,
    gamescope_replace: Option<bool>,
    own_saves: Option<bool>,
    steam_dlc: Option<List>,
    free_dlc: Option<List>,
    timestamp: Option<String>,
    ini: Option<Pairs<Pairs<Pairs<String>>>>,
    patches: Option<Pairs<Vec<String>>>,
    ask: Option<Pairs<Question>>,
    post: Option<String>,
    #[serde(default)]
    sources: Vec<Source>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Source {
    pub uri: Option<String>,
    pub xxh3sum: Option<String>,
    pub destination: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub include: Option<List>,
    pub exclude: List,
    /// A file's text, for `type: inline`
    pub content: Option<String>,
    pub executable: bool,
    pub process: Option<bool>,
    pub skip: List,
    pub features: Option<List>,
    pub gac: Option<String>,
    /// The Steam branch (beta) to install instead of the current version
    pub branch: Option<String>,
    /// The name of the disc to read, to tell it from others
    pub label: Option<String>,
}

impl Source {
    /// The name of the file or directory a URI ends with
    pub fn name(&self) -> Option<&str> {
        let (_, path) = self.uri.as_deref()?.split_once("://")?;
        path.trim_end_matches('/').rsplit('/').next()
    }

    /// The name it's kept under: a Steam branch is apart from the game's other versions
    pub fn local_name(&self) -> Option<String> {
        let name = self.name()?;
        Some(self.branch.as_ref().map_or(name.into(), |b| format!("{name}@{b}")))
    }
}

/// What only the user can tell, such as a CD key
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Question {
    pub question: String,
    /// How many letters and digits the answer has; spaces and dashes between them don't count
    pub length: Option<usize>,
}

impl Question {
    /// The answer without spaces and dashes in capitals if it has a length to check, else as it is
    pub fn check(&self, answer: &str) -> Result<String, String> {
        let Some(length) = self.length else { return Ok(answer.trim().into()) };
        let answer: String = answer.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let count = answer.chars().count();
        if let Some(c) = answer.chars().find(|c| !c.is_ascii_alphanumeric()) {
            return Err(format!("It has only letters and digits, not “{c}”"));
        }
        if count == length { Ok(answer.to_uppercase()) } else { Err(format!("It has {length} letters and digits without the dashes, not {count}")) }
    }
}

/// A map in the order it's written, without the duplicates
#[derive(Clone, Debug, PartialEq)]
pub struct Pairs<T>(Vec<(String, T)>);

impl<T> Default for Pairs<T> {
    fn default() -> Self {
        Pairs(Vec::new())
    }
}

impl<T> Pairs<T> {
    pub fn iter(&self) -> impl Iterator<Item = (&String, &T)> {
        self.0.iter().map(|(k, v)| (k, v))
    }

    /// The value of a key, added at the end if there's none
    pub fn entry(&mut self, key: &str) -> &mut T where T: Default {
        let at = self.0.iter().position(|p| p.0 == key).unwrap_or_else(|| {
            self.0.push((key.into(), T::default()));
            self.0.len() - 1
        });
        &mut self.0[at].1
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Pairs<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Map<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Map<T> {
            type Value = Pairs<T>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Pairs<T>, A::Error> {
                let mut out: Vec<(String, T)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, T>()? {
                    if out.iter().any(|p| p.0 == key) {
                        return Err(A::Error::custom(format!("{key} is there twice")));
                    }
                    out.push((key, value));
                }
                Ok(Pairs(out))
            }
        }
        d.deserialize_map(Map(PhantomData))
    }
}

/// One value or a list of them
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List(Vec<String>);

impl std::ops::Deref for List {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.0
    }
}

impl List {
    /// The values, where a single one can also be several separated by spaces
    pub fn words(&self) -> Vec<String> {
        match &self.0[..] {
            [one] => one.split_whitespace().map(str::to_string).collect(),
            all => all.to_vec(),
        }
    }
}

impl<'de> Deserialize<'de> for List {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OneOrMany;
        impl<'de> Visitor<'de> for OneOrMany {
            type Value = List;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("text or a list")
            }
            fn visit_str<E: Error>(self, v: &str) -> Result<List, E> {
                Ok(List(vec![v.into()]))
            }
            fn visit_u64<E: Error>(self, v: u64) -> Result<List, E> {
                Ok(List(vec![v.to_string()]))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<List, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = seq.next_element::<String>()? {
                    out.push(v);
                }
                Ok(List(out))
            }
        }
        d.deserialize_any(OneOrMany)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Recipe {
    pub name: String,
    pub id: String,
    pub hash: Option<String>,
    pub provider: String,
    pub platform: String,
    /// The runtime the cart needs, None for native Linux games
    pub runtime: Option<String>,
    pub steam_app_id: Option<String>,
    pub is_runtime: bool,
    pub extends: Option<String>,
    pub exec: Option<String>,
    pub path: Option<String>,
    pub env: Pairs<String>,
    pub gamescope: Option<String>,
    pub gamescope_replace: bool,
    /// Whether DLC has save data of its own
    pub own_saves: bool,
    /// The Steam app ids of the DLC whose content is in the files: a game's own cart keeps it locked, a
    /// DLC's cart unlocks it. For `personal` DLC, all that can be unlocked
    pub steam_dlc: Vec<String>,
    /// The Steam app ids of free DLC whose content is in the game's files, unlocked in its own cart
    pub free_dlc: Vec<String>,
    /// DLC made for each game with DLC to unlock (see `personal_dlc`), not a recipe of contentdb.yaml
    pub personal: bool,
    /// The file of one of the user's own recipes, None for those of contentdb.yaml
    pub local: Option<PathBuf>,
    pub timestamp: Option<String>,
    pub ini: Pairs<Pairs<Pairs<String>>>,
    pub patches: Pairs<Vec<String>>,
    /// What to ask the user before making the cart, by the name of the variable `post` has the answer in
    pub ask: Pairs<Question>,
    /// Shell scripts, those of the bases first
    pub post: Vec<String>,
    pub sources: Vec<Source>,
}

impl Recipe {
    /// The id as the command line takes it, unambiguous between stores and platforms, and between the user's
    /// own recipes and the others
    pub fn full_id(&self) -> String {
        if self.is_runtime {
            return self.id.clone();
        }
        format!("{}:{}:{}{}", self.id, self.provider, self.platform, if self.local.is_some() { ":local" } else { "" })
    }

    /// Whether what starts the game is still to be written
    pub fn lacks_exec(&self) -> bool {
        self.exec.is_none() && self.extends.is_none() && !self.is_runtime
    }

    /// Whether each user makes a different cart, so there's no hash to verify it with
    pub fn is_own(&self) -> bool {
        self.personal || self.ask.iter().next().is_some()
    }

    /// Whether the cart only has what the user was asked for, such as a CD key: it's no game to play, but its
    /// base game and that one's DLC are played with it
    pub fn is_answer(&self) -> bool {
        self.ask.iter().next().is_some() && self.extends.is_some() && self.exec.is_none()
    }

    /// The file that's made, when the recipe says what its hash is
    pub fn output_name(&self) -> Option<String> {
        if self.is_runtime {
            return Some(format!("{}.kzr", self.id));
        }
        self.hash.as_ref().and_then(|h| h.get(..5)).map(|h| format!("{}_{}.kzp", self.id, h))
    }

    /// The image the cart's icon is made from, when it is one that can be downloaded. An image in a
    /// zip file is given as `<url>#<path in the zip>`, a layer of an .ico as `<url>#<number>`
    pub fn icon_url(&self) -> Option<String> {
        self.sources.iter()
            .filter(|s| s.destination.as_deref() == Some(ICON))
            .find_map(|s| {
                let uri = s.uri.as_deref().filter(|u| u.starts_with("https://"))?;
                let path = uri.split('?').next().unwrap_or(uri).to_lowercase();
                if path.ends_with(".zip") {
                    return Some(format!("{uri}#{}", s.include.as_ref()?.first()?));
                }
                if let Some(layer) = s.include.as_ref().and_then(|i| i.first()).filter(|_| path.ends_with(".ico")) {
                    return Some(format!("{uri}#{layer}"));
                }
                [".ico", ".png", ".jpg", ".webp"].iter().any(|e| path.ends_with(e)).then(|| uri.to_string())
            })
    }
}

/// The latest recipes
const URL: &str = "https://raw.githubusercontent.com/kazetaos/kazeta-creator/main";

/// The package's recipes, if that's what is used: not in a copy of the repository, or with a file in the
/// directory where a package's carts are made
fn packaged(creator: &Path) -> Option<PathBuf> {
    packaged_recipes().filter(|_| !creator.join("contentdb.yaml").is_file()).map(|d| d.join("contentdb.yaml"))
}

/// The recipes a package downloaded. Each version has its own, so a new one doesn't start with older
/// recipes than it comes with
fn downloaded() -> PathBuf {
    cache_dir().join("recipes").join(format!("{VERSION}.yaml"))
}

/// Gets the latest recipes from GitHub, for a package. A copy of the repository keeps its own. Without
/// them, the ones from before are used
pub fn update(creator: &Path) -> Result<(), String> {
    if packaged(creator).is_none() {
        return Ok(());
    }
    update_from(&format!("{URL}/contentdb.yaml"), &downloaded()).map_err(|e| format!("Couldn't get the latest recipes, using those from before: {e}"))?;
    update_checksums(&format!("{URL}/{}", checksums::FILE), &downloaded_checksums())
        .map_err(|e| format!("Couldn't get the latest list of older checksums, using the one from before: {e}"))
}

fn downloaded_checksums() -> PathBuf {
    downloaded().with_extension(checksums::FILE)
}

/// Where the checksums are that go with the recipes, the best file first
pub fn checksum_files(creator: &Path) -> Vec<PathBuf> {
    match packaged(creator) {
        Some(packaged) => vec![downloaded_checksums(), packaged.with_file_name(checksums::FILE)],
        None => vec![creator.join(checksums::FILE)],
    }
}

fn update_checksums(url: &str, file: &Path) -> Result<(), String> {
    let text = crate::store::get_text(url, Duration::from_secs(10))?;
    if Checksums::parse(&text).is_empty() {
        return Err("there are none".into());
    }
    replace(file, &text)
}

fn update_from(url: &str, file: &Path) -> Result<(), String> {
    let text = crate::store::get_text(url, Duration::from_secs(10))?;
    // a file this version can't read doesn't replace one it can
    if parse(&text).map_err(|e| format!("they may need a newer Kazeta Creator ({e})"))?.is_empty() {
        return Err("there are none".into());
    }
    replace(file, &text)
}

fn replace(file: &Path, text: &str) -> Result<(), String> {
    let dir = file.parent().unwrap_or(Path::new("."));
    let part = file.with_extension(format!("part{}", std::process::id()));
    let result = fs::create_dir_all(dir).and_then(|_| fs::write(&part, text)).and_then(|_| fs::rename(&part, file));
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result.map_err(|e| format!("{}: {e}", file.display()))
}

pub struct Loaded {
    pub recipes: Vec<Recipe>,
    /// Why files of the user's own recipes can't be used
    pub problems: Vec<String>,
}

/// The recipes, and the user's own in the directory `own`. A mistake in one of those files only leaves that
/// file out
pub fn load(creator: &Path, own: &Path) -> Result<Loaded, String> {
    let read = |path: &Path| {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {}", path.display(), e))?;
        parse_raw(&text).map_err(|e| format!("{}: {}", path.display(), e))
    };
    let raw = match packaged(creator) {
        Some(packaged) => read(&downloaded()).or_else(|_| read(&packaged)),
        None => read(&creator.join("contentdb.yaml")),
    }?;
    let mut recipes = with_bases(&raw, &[]);
    let mut problems = Vec::new();
    for file in local::files(own) {
        match read(&file).and_then(|own| own_recipes(&file, &own, &raw, &recipes).map_err(|e| format!("{}: {e}", file.display()))) {
            Ok(own) => recipes.extend(own),
            Err(e) => problems.push(e),
        }
    }
    Ok(Loaded { recipes: with_personal_dlc(recipes), problems })
}

/// The recipes of one of the user's files. `known`: those there are already
fn own_recipes(file: &Path, own: &[RawRecipe], others: &[RawRecipe], known: &[Recipe]) -> Result<Vec<Recipe>, String> {
    let mut out: Vec<Recipe> = Vec::new();
    for (raw, mut recipe) in own.iter().zip(with_bases(own, others)) {
        recipe.local = Some(file.into());
        let (id, name) = (&recipe.id, &recipe.name);
        // ids name files and directories
        if !is_safe_id(id, if recipe.is_runtime { "._" } else { "" }) {
            return Err(format!("the id of {name} may only have lower case letters, digits and -"));
        }
        if let Some(base) = raw.base.as_ref().filter(|b| !own.iter().chain(others).any(|o| o.id == **b && !std::ptr::eq(o, raw))) {
            return Err(format!("the base of {name}, {base}, isn't the id of another recipe"));
        }
        if !recipe.is_runtime {
            if !is_safe_id(&recipe.provider, "") {
                return Err(format!("{name} needs a provider, such as steam, gog, epic, amazon or itch"));
            }
            if !["windows", "linux", "classic-mac"].contains(&recipe.platform.as_str()) {
                return Err(format!("{name} needs a platform: windows, linux or classic-mac"));
            }
        }
        if known.iter().chain(&out).any(|r| r.full_id() == recipe.full_id()) {
            return Err(format!("there's already a recipe {}", recipe.full_id()));
        }
        out.push(recipe);
    }
    Ok(out)
}

pub fn parse(text: &str) -> Result<Vec<Recipe>, String> {
    Ok(with_personal_dlc(with_bases(&parse_raw(text)?, &[])))
}

fn parse_raw(text: &str) -> Result<Vec<RawRecipe>, String> {
    // (a file with only comments has none)
    Ok(serde_yaml_ng::from_str::<Option<_>>(text).map_err(|e| e.to_string())?.unwrap_or_default())
}

/// The recipes with their `base`, which can also be one of `others`
fn with_bases(raw: &[RawRecipe], others: &[RawRecipe]) -> Vec<Recipe> {
    let all: Vec<&RawRecipe> = raw.iter().chain(others).collect();
    raw.iter().map(|r| with_base(r, &all, 0)).collect()
}

fn with_personal_dlc(mut all: Vec<Recipe>) -> Vec<Recipe> {
    let personal: Vec<Recipe> = all.iter().filter_map(|r| personal_dlc(r, &all)).collect();
    all.extend(personal);
    all
}

/// The DLC that unlocks what the user owns of a game's DLC. It isn't in the game's own cart, which is the
/// same for everyone, and differs between users, so it has no hash.
/// The list of the DLC on top counts, and Kazeta stacks DLC by file name: this one has all of the game's
/// DLC and a name that comes last
fn personal_dlc(game: &Recipe, all: &[Recipe]) -> Option<Recipe> {
    if game.steam_dlc.is_empty() || game.extends.is_some() || game.is_runtime {
        return None;
    }
    let others = all.iter().filter(|r| base_game(r, all).is_some_and(|b| b.full_id() == game.full_id()));
    let mut steam_dlc = game.steam_dlc.clone();
    for id in others.flat_map(|r| &r.steam_dlc) {
        if !steam_dlc.contains(id) {
            steam_dlc.push(id.clone());
        }
    }
    Some(Recipe {
        name: format!("{}: My DLC", game.name),
        id: format!("zz-{}-dlc", game.id),
        provider: game.provider.clone(),
        platform: game.platform.clone(),
        steam_app_id: None,
        extends: Some(game.full_id()),
        steam_dlc,
        personal: true,
        local: game.local.clone(),
        ..Recipe::default()
    })
}

/// Applies `base`: the recipe's own keys replace the base's, its sources
/// come after the base's
fn with_base(r: &RawRecipe, all: &[&RawRecipe], depth: usize) -> Recipe {
    let base = r.base.as_ref().filter(|_| depth < 8)
        .and_then(|id| all.iter().find(|b| b.id == *id && !std::ptr::eq(**b, r)))
        .map(|b| with_base(b, all, depth + 1));
    let b = base.as_ref();
    let mut sources = b.map(|b| b.sources.clone()).unwrap_or_default();
    sources.extend(r.sources.iter().cloned());
    let mut post = b.map(|b| b.post.clone()).unwrap_or_default();
    post.extend(r.post.clone());
    // the recipe's own key, else the base's
    macro_rules! key {
        ($name:ident) => { r.$name.clone().or_else(|| b.and_then(|b| b.$name.clone())) };
        ($name:ident or default) => { r.$name.clone().or_else(|| b.map(|b| b.$name.clone())).unwrap_or_default() };
    }
    let is_runtime = r.kind.as_deref().map_or(b.is_some_and(|b| b.is_runtime), |k| k == "runtime");
    Recipe {
        name: r.name.clone(),
        id: r.id.clone(),
        hash: r.xxh3sum.clone(),
        provider: key!(provider or default),
        platform: key!(platform or default),
        runtime: key!(runtime).filter(|r| r != "none"),
        steam_app_id: key!(steam_app_id),
        is_runtime,
        extends: key!(extends),
        exec: key!(exec),
        path: key!(path),
        env: key!(env or default),
        gamescope: key!(gamescope),
        gamescope_replace: key!(gamescope_replace or default),
        own_saves: key!(own_saves or default),
        steam_dlc: r.steam_dlc.as_ref().map(|l| l.to_vec()).or_else(|| b.map(|b| b.steam_dlc.clone())).unwrap_or_default(),
        free_dlc: r.free_dlc.as_ref().map(|l| l.to_vec()).or_else(|| b.map(|b| b.free_dlc.clone())).unwrap_or_default(),
        personal: false,
        local: None,
        timestamp: key!(timestamp),
        ini: key!(ini or default),
        patches: key!(patches or default),
        ask: key!(ask or default),
        post,
        sources,
    }
}

/// The game a DLC recipe extends (`id[:provider[:platform[:local]]]`). Only the user's own DLC can extend a
/// game of the user's own, which it prefers: such a game doesn't get in the way of other DLC
pub fn base_game<'a>(dlc: &Recipe, all: &'a [Recipe]) -> Option<&'a Recipe> {
    let mut parts = dlc.extends.as_deref()?.split(':');
    let (id, provider, platform, local) = (parts.next()?, parts.next(), parts.next(), parts.next());
    let mut found: Vec<&Recipe> = all.iter()
        .filter(|r| r.id == id && !r.is_runtime && r.extends.is_none())
        .filter(|r| provider.is_none_or(|p| r.provider == p) && platform.is_none_or(|p| r.platform == p))
        .filter(|r| if r.local.is_some() { dlc.local.is_some() } else { local.is_none() })
        .collect();
    if found.len() > 1 {
        found.retain(|r| r.provider == dlc.provider && r.platform == dlc.platform);
    }
    if found.len() > 1 && found.iter().any(|r| r.local.is_some()) {
        found.retain(|r| r.local.is_some());
    }
    if found.len() == 1 { found.pop() } else { None }
}

/// The recipes of the carts with the user's answers (see `is_answer`) that a game, or DLC, is played with
pub fn answers<'a>(recipe: &Recipe, all: &'a [Recipe]) -> Vec<&'a Recipe> {
    let Some(game) = base_game(recipe, all).or_else(|| all.iter().find(|r| r.full_id() == recipe.full_id())) else { return Vec::new() };
    all.iter().filter(|r| r.is_answer() && base_game(r, all).is_some_and(|b| b.full_id() == game.full_id())).collect()
}

/// Where files are looked for. What's downloaded goes in `games`, a directory of Kazeta Creator's
/// own; the others are only read
#[derive(Clone, Debug)]
pub struct SourceDirs {
    /// Everything carts are made from that Kazeta Creator downloaded or read from discs: `web/<hash>/<file>`,
    /// `<store>/<file>` for installers, `<store>/<platform>/<game>` for installed games
    /// (a store can have one directory name for a game's versions for both platforms)
    pub sources: PathBuf,
    /// Where files to get by hand are looked for
    pub files: Vec<PathBuf>,
    /// Games installed by the Steam client
    pub steam: PathBuf,
    /// Games installed by Heroic
    pub heroic: PathBuf,
    /// Where to download installers to instead, if asked for
    pub installers: Option<PathBuf>,
}

/// ~/.config/kazeta-creator/settings.yaml, which can change these directories
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    sources_dir: Option<PathBuf>,
    /// Besides ~/Downloads
    files_dirs: List,
    steam_dir: Option<PathBuf>,
    heroic_dir: Option<PathBuf>,
}

impl SourceDirs {
    pub fn load(config: &Path, data: &Path) -> Result<SourceDirs, String> {
        let path = config.join("settings.yaml");
        let settings: Settings = match fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => Settings::default(),
            Ok(text) => serde_yaml_ng::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let home = std::env::home_dir().unwrap_or_default();
        // relative ones, and those starting with ~, are in the home directory
        let at_home = |d: &Path| home.join(d.strip_prefix("~").unwrap_or(d));
        let dir = |set: Option<PathBuf>, default: PathBuf| set.map_or(default, |d| at_home(&d));
        Ok(SourceDirs {
            sources: dir(settings.sources_dir, data.join("sources")),
            files: std::iter::once(home.join("Downloads")).chain(settings.files_dirs.iter().map(|d| at_home(Path::new(d)))).collect(),
            steam: dir(settings.steam_dir, home.join(".steam/steam/steamapps/common")),
            heroic: dir(settings.heroic_dir, home.join("Games/Heroic")),
            installers: None,
        })
    }

    /// The recipe's local files and game directories that aren't there
    pub fn missing(&self, recipe: &Recipe) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for path in recipe.sources.iter().filter_map(|s| self.path(recipe, s)) {
            if !is_complete(&path) && !out.contains(&path) {
                out.push(path);
            }
        }
        out
    }

    /// The local file or game directory of a source: Kazeta Creator's own copy, else one that's
    /// elsewhere, else where it's to be put. None for sources that are downloaded while making the cart
    /// or are already in it
    pub fn path(&self, recipe: &Recipe, source: &Source) -> Option<PathBuf> {
        let (scheme, _) = source.uri.as_deref()?.split_once("://")?;
        let name = source.local_name()?;
        if let Some(dir) = self.installers.as_ref().filter(|_| scheme == "file") {
            return Some(dir.join(&name));
        }
        let own = self.own(recipe, source)?;
        let elsewhere = match scheme {
            // (an image can have been made earlier)
            "file" | "disc-image" => {
                let mut places = self.files.iter().map(|d| d.join(&name));
                let first = places.next()?;
                if is_complete(&first) { first } else { places.find(|p| is_complete(p)).unwrap_or(first) }
            }
            "steam" => self.steam.join(&name),
            "disc" => return Some(own),
            _ => self.heroic.join(&name),
        };
        let downloadable = scheme != "file" || SourceDirs::has_files(&recipe.provider);
        Some(if is_complete(&own) || (downloadable && !is_complete(&elsewhere)) { own } else { elsewhere })
    }

    /// Whether files are downloaded from the store, rather than games installed
    pub fn has_files(store: &str) -> bool {
        ["gog", "itch"].contains(&store)
    }

    /// Where Kazeta Creator's own copy of a source is, or would be
    pub fn own(&self, recipe: &Recipe, source: &Source) -> Option<PathBuf> {
        let (scheme, _) = source.uri.as_deref()?.split_once("://")?;
        let dir = match scheme {
            "file" => self.sources.join(&recipe.provider),
            // discs have files with the same names
            "disc" => self.sources.join("disc").join(&recipe.id),
            "disc-image" => self.sources.join("disc"),
            "steam" | "epic" | "amazon" => self.sources.join(scheme).join(&recipe.platform),
            _ => return None,
        };
        Some(dir.join(source.local_name()?))
    }

    /// Where the file of a source from the web is kept, by its hash: recipes share it, and a changed one is
    /// another file. Without a hash in the recipe, by its address
    pub fn web_file(&self, source: &Source) -> Option<PathBuf> {
        let uri = source.uri.as_deref().filter(|u| u.starts_with("https://") || u.starts_with("http://"))?;
        let key = source.xxh3sum.clone().unwrap_or_else(|| format!("url-{:016x}", xxhash_rust::xxh3::xxh3_64(uri.as_bytes())));
        Some(self.sources.join(WEB).join(key).join(source.name()?))
    }

    /// The source of a file that's read from a disc, None for others
    pub fn disc_source<'a>(&self, recipe: &'a Recipe, path: &Path) -> Option<&'a Source> {
        recipe.sources.iter().find(|s| s.uri.as_deref().is_some_and(|u| u.starts_with("disc://") || u.starts_with("disc-image://"))
            && self.path(recipe, s).as_deref() == Some(path))
    }

    /// The source of a file the recipe needs, None for a game's directory
    pub fn file_source<'a>(&self, recipe: &'a Recipe, path: &Path) -> Option<&'a Source> {
        recipe.sources.iter().find(|s| s.uri.as_deref().is_some_and(|u| u.starts_with("file://")) && self.path(recipe, s).as_deref() == Some(path))
    }
}

fn is_complete(path: &Path) -> bool {
    path.exists() && !incomplete(path).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_only_to_readable_recipes() {
        use crate::store::tests::serve;
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-update", std::process::id()));
        let file = dir.join("1.yaml");
        update_from(&serve("HTTP/1.1 200 OK\r\nContent-Length: 19\r\nConnection: close\r\n\r\n- {name: A, id: a}\n"), &file).unwrap();
        for bad in ["HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\n<html></html",
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
                    "HTTP/1.1 200 OK\r\nContent-Length: 99\r\nConnection: close\r\n\r\n- {name: A, id: a}\n",
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"] {
            assert!(update_from(&serve(bad), &file).is_err(), "{bad}");
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "- {name: A, id: a}\n");
        assert!(update_checksums(&serve("HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n<html></html>"), &file).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    const DB: &str = r#"
 - name: "140"
   id: "140"
   xxh3sum: 5e12345678901234
   provider: steam
   platform: linux
   runtime: none
   steam_app_id: 242820
   sources:
     - uri: "https://example.com/a.ico"
       include: 1
       destination: org.kazeta.icon.png
     - uri: "steam://140"
     - type: inline
       destination: a.txt
       content: hi
 - name: More
   id: more
   provider: steam
   platform: linux
   extends: "140"
   exec: x
 - name: Windows 9
   id: windows-9.0
   kind: runtime
   sources:
     - uri: "https://example.com/proton.tar.gz"
 - name: Windows 9.1
   id: windows-9.1
   base: windows-9.0
"#;

    #[test]
    fn reads_recipes() {
        let db = parse(DB).unwrap();
        // a hash that YAML could take for a number stays as written
        assert_eq!(db[0].hash.as_deref(), Some("5e12345678901234"));
        assert_eq!(db[0].output_name().as_deref(), Some("140_5e123.kzp"));
        assert_eq!(db[0].runtime, None);
        assert_eq!(db[0].icon_url().as_deref(), Some("https://example.com/a.ico#1"));
        let zipped = parse(&DB.replace("/a.ico", "/a.zip").replace("include: 1", "include: b/32.png")).unwrap();
        assert_eq!(zipped[0].icon_url().as_deref(), Some("https://example.com/a.zip#b/32.png"));
        assert_eq!(db[0].steam_app_id.as_deref(), Some("242820"));
        assert_eq!(base_game(&db[1], &db).unwrap().id, "140");
        assert!(db[3].is_runtime && db[3].sources.len() == 1);
        assert_eq!(db[3].output_name().as_deref(), Some("windows-9.1.kzr"));
    }

    #[test]
    fn reads_what_the_builder_needs() {
        let db = parse(r#"
- name: B
  id: b
  provider: gog
  platform: linux
  exec: a
  env: {Z: "1", A: x}
  post: one
  sources: [{uri: "https://a/b", include: 3, exclude: [x, "*.y"]}]
- name: C
  id: c
  base: b
  exec: d
  timestamp: 315532800
  post: two
  ini: {f.ini: {S: {k: 1.10, l: "True"}}}
  patches: {f: ["0x10 00 01"]}
  sources: [{type: msi, uri: "https://a/c.msi", features: A B, process: false}]
"#).unwrap();
        let c = &db[1];
        assert_eq!((c.exec.as_deref(), c.timestamp.as_deref()), (Some("d"), Some("315532800")));
        assert_eq!(c.env.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["Z", "A"]);
        assert_eq!(c.post, ["one", "two"]);
        assert_eq!(c.ini.iter().next().unwrap().1.iter().next().unwrap().1.iter().next().unwrap().1, "1.10");
        assert_eq!(c.sources[0].include.as_deref().unwrap(), ["3"]);
        assert_eq!(c.sources[0].exclude[..], ["x", "*.y"]);
        assert_eq!(c.sources[1].features.as_ref().unwrap().words(), ["A", "B"]);
        assert_eq!(c.sources[1].process, Some(false));
        assert!(parse("- {name: A, id: a, env: {B: x, B: y}}").is_err());
    }

    #[test]
    fn finds_and_misses_files() {
        let db = parse(&(DB.to_string() + "
 - {name: G, id: g, provider: gog, platform: linux, sources: [{uri: 'file://g.sh', xxh3sum: ab}]}
 - {name: H, id: h, provider: humble, platform: linux, sources: [{uri: 'file://h.zip'}]}
")).unwrap();
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-sources", std::process::id()));
        let dirs = SourceDirs { sources: dir.join("sources"), files: vec![dir.join("files")], steam: dir.join("steam"), heroic: dir.join("heroic"), installers: None };
        let own = dir.join("sources/steam/linux/140");
        // downloads go in the directory of their own; other files are for the user to get
        assert_eq!(dirs.missing(&db[0]), std::slice::from_ref(&own));
        assert_eq!(dirs.missing(&db[4]), [dir.join("sources/gog/g.sh")]);
        assert_eq!(dirs.file_source(&db[4], &dir.join("sources/gog/g.sh")).unwrap().xxh3sum.as_deref(), Some("ab"));
        assert_eq!(dirs.missing(&db[5]), [dir.join("files/h.zip")]);

        // what the Steam client installed is used, until there's a copy of our own
        fs::create_dir_all(dir.join("steam/140")).unwrap();
        assert!(dirs.missing(&db[0]).is_empty());
        assert_eq!(dirs.path(&db[0], &db[0].sources[1]), Some(dir.join("steam/140")));
        fs::create_dir_all(&own).unwrap();
        fs::write(dir.join("sources/steam/linux/140.incomplete"), "").unwrap();
        assert_eq!(dirs.path(&db[0], &db[0].sources[1]), Some(dir.join("steam/140")));
        fs::remove_dir_all(dir.join("steam/140")).unwrap();
        assert_eq!(dirs.missing(&db[0]), std::slice::from_ref(&own));
        fs::remove_file(dir.join("sources/steam/linux/140.incomplete")).unwrap();
        assert_eq!(dirs.path(&db[0], &db[0].sources[1]), Some(own));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_what_is_read_from_discs() {
        let db = parse("
- {name: S, id: s, provider: disc, platform: windows, sources: [{uri: 'disc://DATA/INSTALL.EXE'}, {uri: 'disc-image://s.iso'}, {uri: 'file://key.txt'}]}
").unwrap();
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-on-disc", std::process::id()));
        let dirs = SourceDirs { sources: dir.join("sources"), files: vec![dir.join("files")], steam: dir.join("steam"), heroic: dir.join("heroic"), installers: None };
        let missing = dirs.missing(&db[0]);
        assert_eq!(missing, [dir.join("sources/disc/s/INSTALL.EXE"), dir.join("sources/disc/s.iso"), dir.join("files/key.txt")]);
        assert_eq!(missing.iter().map(|m| dirs.disc_source(&db[0], m).is_some()).collect::<Vec<_>>(), [true, true, false]);
        // an image the user made is used
        fs::create_dir_all(dir.join("files")).unwrap();
        fs::write(dir.join("files/s.iso"), "").unwrap();
        assert_eq!(dirs.path(&db[0], &db[0].sources[1]), Some(dir.join("files/s.iso")));
        // the first directory that has a file, else the first one
        let more = SourceDirs { files: vec![dir.join("downloads"), dir.join("files")], ..dirs };
        assert_eq!(more.path(&db[0], &db[0].sources[1]), Some(dir.join("files/s.iso")));
        assert_eq!(more.path(&db[0], &db[0].sources[2]), Some(dir.join("downloads/key.txt")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_steam_branches_apart() {
        let db = parse(&DB.replace("uri: \"steam://140\"", "uri: \"steam://140\"\n       branch: 1.10")).unwrap();
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-branches", std::process::id()));
        let dirs = SourceDirs { sources: dir.join("sources"), files: vec![dir.join("files")], steam: dir.join("steam"), heroic: dir.join("heroic"), installers: None };
        // neither the Steam client's copy nor our own of the current version is the branch
        fs::create_dir_all(dir.join("steam/140")).unwrap();
        fs::create_dir_all(dir.join("sources/steam/linux/140")).unwrap();
        assert_eq!(dirs.missing(&db[0]), [dir.join("sources/steam/linux/140@1.10")]);
        assert_eq!(db[0].sources[1].name(), Some("140"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn makes_personal_dlc() {
        let db = parse("
- {name: G, id: g, provider: steam, platform: linux, xxh3sum: a, steam_dlc: [11, 12]}
- {name: G, id: g, provider: steam, platform: windows}
- {name: More, id: more, extends: 'g:steam:linux', steam_dlc: 13}
").unwrap();
        // only for the game that has some, with that of its DLC recipes too
        assert_eq!(db.len(), 4);
        let mine = &db[3];
        assert!(mine.personal && mine.hash.is_none() && mine.sources.is_empty());
        assert_eq!((mine.full_id().as_str(), mine.name.as_str(), &mine.steam_dlc[..]), ("zz-g-dlc:steam:linux", "G: My DLC", &["11", "12", "13"].map(String::from)[..]));
        assert_eq!(base_game(mine, &db).unwrap().full_id(), "g:steam:linux");
    }

    #[test]
    fn checks_answers() {
        let db = parse("
- name: Key
  id: key
  extends: g
  ask:
    CD_KEY: {question: 'Your key?', length: 6}
    NAME: {question: 'Your name?'}
- {name: G, id: g}
").unwrap();
        assert!(db[0].is_own() && !db[1].is_own());
        let asked: Vec<_> = db[0].ask.iter().collect();
        assert_eq!((asked[0].0.as_str(), asked[1].0.as_str()), ("CD_KEY", "NAME"));
        let key = asked[0].1;
        assert_eq!(key.check(" ab1-2c d ").unwrap(), "AB12CD");
        assert!(key.check("ab12c").unwrap_err().contains("not 5") && key.check("ab12c$").unwrap_err().contains("“$”"));
        assert_eq!(asked[1].1.check(" A-b c ").unwrap(), "A-b c");
    }

    #[test]
    fn reads_the_settings() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-settings", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let home = std::env::home_dir().unwrap();
        assert_eq!(SourceDirs::load(&dir, Path::new("/data")).unwrap().sources, Path::new("/data/sources"));
        fs::write(dir.join("settings.yaml"), "sources_dir: /big/sources\nfiles_dirs: [~/files, /big/files]\n").unwrap();
        let dirs = SourceDirs::load(&dir, Path::new("/data")).unwrap();
        assert_eq!((dirs.sources, dirs.files, dirs.heroic),
            ("/big/sources".into(), vec![home.join("Downloads"), home.join("files"), "/big/files".into()], home.join("Games/Heroic")));
        fs::write(dir.join("settings.yaml"), "game_dir: /x").unwrap();
        assert!(SourceDirs::load(&dir, Path::new("/data")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn adds_the_users_recipes() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-own", std::process::id()));
        let own = dir.join("recipes");
        fs::create_dir_all(&own).unwrap();
        fs::write(dir.join("contentdb.yaml"), "
- {name: G, id: g, provider: gog, platform: linux, exec: a, steam_dlc: [1]}
- {name: D, id: d, provider: gog, platform: linux, extends: g}
- {name: R, id: r-1.0, kind: runtime}
").unwrap();
        for (file, text) in [
            // the same game, based on the other recipe
            ("a.yaml", "- {name: G, id: g, base: g, provider: gog, platform: linux, exec: b}\n- {name: E, id: e, provider: gog, platform: linux, extends: g}"),
            ("b.yaml", "# nothing yet\n"),
            ("c.yaml", "- {name: C"),
            ("d.yaml", "- {name: X, id: ../x, provider: gog, platform: linux}"),
            ("e.yaml", "- {name: N, id: n, provider: gog}"),
            ("f.yaml", "- {name: E, id: e, provider: gog, platform: linux}"),
            ("g.yaml", "- {name: R, id: r-1.0, kind: runtime}"),
            ("h.yaml", "- {name: B, id: b, base: b}"),
            ("m.yaml", "- {name: M, id: m, provider: disc, platform: classic-mac}"),
            ("notes.txt", "x"),
        ] {
            fs::write(own.join(file), text).unwrap();
        }
        let Loaded { recipes: db, problems } = load(&dir, &own).unwrap();
        let ids: Vec<String> = db.iter().map(Recipe::full_id).collect();
        assert_eq!(ids, ["g:gog:linux", "d:gog:linux", "r-1.0", "g:gog:linux:local", "e:gog:linux:local", "m:disc:classic-mac:local", "zz-g-dlc:gog:linux", "zz-g-dlc:gog:linux:local"]);
        assert_eq!((db[3].exec.as_deref(), db[3].steam_dlc.len(), db[3].local.clone()), (Some("b"), 1, Some(own.join("a.yaml"))));
        let base = |i: usize| base_game(&db[i], &db).unwrap().full_id();
        assert_eq!((base(1), base(4), base(6), base(7)), (ids[0].clone(), ids[3].clone(), ids[0].clone(), ids[3].clone()));
        assert_eq!(problems.len(), 6);
        for (problem, (file, why)) in problems.iter().zip([("c", ""), ("d", "may only have"), ("e", "a platform"), ("f", "already"), ("g", "already"), ("h", "another recipe")]) {
            assert!(problem.contains(&format!("{file}.yaml: ")) && problem.contains(why), "{problem}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_the_real_database() {
        let db = load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")), Path::new("/nonexistent")).unwrap().recipes;
        assert!(db.len() > 500);
        assert!(db.iter().all(|r| r.is_runtime || (!r.provider.is_empty() && !r.platform.is_empty())));
        assert!(db.iter().filter(|r| r.extends.is_some()).all(|r| base_game(r, &db).is_some()));
        // there's nothing to unlock without an emulator
        let emulated = |r: &Recipe| !crate::build::emulator::dlc_lists(r).is_empty();
        assert!(db.iter().filter(|r| !r.steam_dlc.is_empty() || !r.free_dlc.is_empty()).all(|r| emulated(base_game(r, &db).unwrap_or(r))));
    }
}
