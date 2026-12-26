//! The recipes of contentdb.yaml, as far as the UI needs them, and where kazeta-creator looks for
//! their files. Building is left to kazeta-creator itself, since cart hashes depend on it.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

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
    tricks: Option<String>,
    #[serde(default)]
    sources: Vec<Source>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Source {
    pub uri: Option<String>,
    pub xxh3sum: Option<String>,
    pub destination: Option<String>,
}

#[derive(Clone, Debug)]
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
    /// Whether making the cart runs winetricks, which needs the runtime
    pub needs_runtime: bool,
    pub sources: Vec<Source>,
}

impl Recipe {
    /// The id as kazeta-creator takes it, unambiguous between stores and platforms
    pub fn full_id(&self) -> String {
        if self.is_runtime { self.id.clone() } else { format!("{}:{}:{}", self.id, self.provider, self.platform) }
    }

    /// The file kazeta-creator makes, when the recipe says what its hash is
    pub fn output_name(&self) -> Option<String> {
        if self.is_runtime {
            return Some(format!("{}.kzr", self.id));
        }
        self.hash.as_ref().and_then(|h| h.get(..5)).map(|h| format!("{}_{}.kzp", self.id, h))
    }

    /// The image the cart's icon is made from, when it is one that can be downloaded
    pub fn icon_url(&self) -> Option<&str> {
        self.sources.iter()
            .filter(|s| s.destination.as_deref() == Some(ICON))
            .filter_map(|s| s.uri.as_deref())
            .find(|uri| {
                let path = uri.split('?').next().unwrap_or(uri).to_lowercase();
                uri.starts_with("https://") && [".ico", ".png", ".jpg", ".webp"].iter().any(|e| path.ends_with(e))
            })
    }
}

pub fn load(creator: &Path) -> Result<Vec<Recipe>, String> {
    let path = creator.join("contentdb.yaml");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {}", path.display(), e))?;
    parse(&text).map_err(|e| format!("{}: {}", path.display(), e))
}

pub fn parse(text: &str) -> Result<Vec<Recipe>, String> {
    let raw: Vec<RawRecipe> = serde_yaml_ng::from_str(text).map_err(|e| e.to_string())?;
    Ok(raw.iter().map(|r| with_base(r, &raw, 0)).collect())
}

/// Applies `base`, as kazeta-creator does: the recipe's own keys replace the base's, its sources
/// come after the base's
fn with_base(r: &RawRecipe, all: &[RawRecipe], depth: usize) -> Recipe {
    let base = r.base.as_ref().filter(|_| depth < 8)
        .and_then(|id| all.iter().find(|b| b.id == *id))
        .map(|b| with_base(b, all, depth + 1));
    let b = base.as_ref();
    let mut sources = b.map(|b| b.sources.clone()).unwrap_or_default();
    sources.extend(r.sources.iter().cloned());
    let is_runtime = r.kind.as_deref().map_or(b.is_some_and(|b| b.is_runtime), |k| k == "runtime");
    Recipe {
        name: r.name.clone(),
        id: r.id.clone(),
        hash: r.xxh3sum.clone(),
        provider: r.provider.clone().or_else(|| b.map(|b| b.provider.clone())).unwrap_or_default(),
        platform: r.platform.clone().or_else(|| b.map(|b| b.platform.clone())).unwrap_or_default(),
        runtime: r.runtime.clone().or_else(|| b.and_then(|b| b.runtime.clone())).filter(|r| r != "none"),
        steam_app_id: r.steam_app_id.clone().or_else(|| b.and_then(|b| b.steam_app_id.clone())),
        is_runtime,
        extends: r.extends.clone().or_else(|| b.and_then(|b| b.extends.clone())),
        needs_runtime: r.tricks.is_some() || b.is_some_and(|b| b.needs_runtime),
        sources,
    }
}

/// The game a DLC recipe extends, matched like kazeta-creator does (`id[:provider[:platform]]`)
pub fn base_game<'a>(dlc: &Recipe, all: &'a [Recipe]) -> Option<&'a Recipe> {
    let mut parts = dlc.extends.as_deref()?.split(':');
    let (id, provider, platform) = (parts.next()?, parts.next(), parts.next());
    let mut found: Vec<&Recipe> = all.iter()
        .filter(|r| r.id == id && !r.is_runtime && r.extends.is_none())
        .filter(|r| provider.is_none_or(|p| r.provider == p) && platform.is_none_or(|p| r.platform == p))
        .collect();
    if found.len() > 1 {
        found.retain(|r| r.provider == dlc.provider && r.platform == dlc.platform);
    }
    if found.len() == 1 { found.pop() } else { None }
}

/// Where kazeta-creator looks for game files
#[derive(Clone, Debug)]
pub struct SourceDirs {
    pub files: PathBuf,
    pub steam: PathBuf,
    pub heroic: PathBuf,
}

impl SourceDirs {
    /// As set at the top of kazeta-creator, so local changes there apply here too
    pub fn load(creator: &Path) -> SourceDirs {
        let script = fs::read_to_string(creator.join("kazeta-creator")).unwrap_or_default();
        let home = std::env::home_dir().unwrap_or_default();
        let dir = |name: &str, default: &str| home.join(script_dir(&script, name).unwrap_or(default));
        SourceDirs {
            files: dir("FILE_DIR", "Downloads"),
            steam: dir("STEAM_DIR", ".steam/steam/steamapps/common"),
            heroic: dir("HEROIC_DIR", "Games/Heroic"),
        }
    }

    /// The recipe's local files and game directories that aren't there
    pub fn missing(&self, recipe: &Recipe) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for path in recipe.sources.iter().filter_map(|s| self.path(s)) {
            if (!path.exists() || incomplete(&path).exists()) && !out.contains(&path) {
                out.push(path);
            }
        }
        out
    }

    /// The local file or game directory of a source, None for those kazeta-creator downloads itself or
    /// that are already in the cart
    fn path(&self, source: &Source) -> Option<PathBuf> {
        let (scheme, path) = source.uri.as_deref()?.split_once("://")?;
        let dir = match scheme {
            "file" => &self.files,
            "steam" => &self.steam,
            "epic" | "amazon" => &self.heroic,
            _ => return None,
        };
        Some(dir.join(path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)))
    }

    fn file_source<'a>(&self, recipe: &'a Recipe, path: &Path) -> Option<&'a Source> {
        recipe.sources.iter().find(|s| s.uri.as_deref().is_some_and(|u| u.starts_with("file://")) && self.path(s).as_deref() == Some(path))
    }

    /// Whether a path is of a file the recipe needs, rather than of a game's directory
    pub fn is_file_source(&self, recipe: &Recipe, path: &Path) -> bool {
        self.file_source(recipe, path).is_some()
    }

    /// The hash a recipe gives for one of its files
    pub fn hash_of<'a>(&self, recipe: &'a Recipe, name: &str) -> Option<&'a str> {
        self.file_source(recipe, &self.files.join(name))?.xxh3sum.as_deref()
    }
}

fn script_dir<'a>(script: &'a str, name: &str) -> Option<&'a str> {
    let start = format!("{name}=os.path.join(Path.home(), '");
    script.lines().find_map(|l| l.strip_prefix(start.as_str())?.split('\'').next())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(db[0].icon_url(), Some("https://example.com/a.ico"));
        assert_eq!(db[0].steam_app_id.as_deref(), Some("242820"));
        assert_eq!(base_game(&db[1], &db).unwrap().id, "140");
        assert!(db[3].is_runtime && db[3].sources.len() == 1);
        assert_eq!(db[3].output_name().as_deref(), Some("windows-9.1.kzr"));
    }

    #[test]
    fn finds_script_dirs() {
        let script = "x=1\nFILE_DIR=os.path.join(Path.home(), 'big/games')\n";
        assert_eq!(script_dir(script, "FILE_DIR"), Some("big/games"));
        assert_eq!(script_dir(script, "STEAM_DIR"), None);
    }

    #[test]
    fn missing_files() {
        let db = parse(DB).unwrap();
        let dirs = SourceDirs { files: "/nope/f".into(), steam: "/nope/s".into(), heroic: "/nope/h".into() };
        assert_eq!(dirs.missing(&db[0]), [PathBuf::from("/nope/s/140")]);

        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-incomplete", std::process::id()));
        fs::create_dir_all(dir.join("140")).unwrap();
        let dirs = SourceDirs { steam: dir.clone(), ..dirs };
        assert!(dirs.missing(&db[0]).is_empty());
        fs::write(dir.join("140.incomplete"), "").unwrap();
        assert_eq!(dirs.missing(&db[0]), [dir.join("140")]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_the_real_database() {
        let db = load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))).unwrap();
        assert!(db.len() > 500);
        assert!(db.iter().all(|r| r.is_runtime || (!r.provider.is_empty() && !r.platform.is_empty())));
        assert!(db.iter().filter(|r| r.extends.is_some()).all(|r| base_game(r, &db).is_some()));
    }
}
