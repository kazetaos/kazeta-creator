//! Where carts and runtimes are: in Kazeta's data directory, and in kazeta-creator's, where they're
//! made. And where Kazeta Creator keeps its own files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::host::in_flatpak;
use crate::media;
use crate::recipes::Recipe;

#[derive(Clone, Debug)]
pub struct Places {
    /// Where carts are made: the copy of the repository, or for a package its own data directory
    pub creator: PathBuf,
    /// Where carts are kept: ~/.local/share/kazeta/content
    pub content: PathBuf,
    /// Kazeta's runtimes: ~/.local/share/kazeta/runtimes
    pub runtimes: PathBuf,
    /// Where unverified carts are recorded
    pub builds: PathBuf,
    /// Where what was written to drives is recorded
    pub collection: PathBuf,
    /// Where to put what's made instead, if asked for
    pub output: Option<PathBuf>,
}

fn user_data_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let data = if cfg!(windows) { std::env::var_os("LOCALAPPDATA") } else { std::env::var_os(if in_flatpak() { "HOST_XDG_DATA_HOME" } else { "XDG_DATA_HOME" }) };
    data.map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_else(|| home.join(".local/share"))
}

/// Where Kazeta Creator keeps the files it downloads, steamcmd and its records
pub fn data_dir() -> PathBuf {
    user_data_dir().join("kazeta-creator")
}

pub fn config_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    std::env::var_os("APPDATA").filter(|_| cfg!(windows)).map_or(home.join(".config"), PathBuf::from).join("kazeta-creator")
}

pub fn cache_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows)).map_or(home.join(".cache"), PathBuf::from).join("kazeta-creator")
}

impl Places {
    pub fn new(creator: PathBuf) -> Places {
        let kazeta = user_data_dir().join("kazeta");
        Places { content: kazeta.join("content"), runtimes: kazeta.join("runtimes"), builds: cache_dir().join("ui-builds.json"), collection: data_dir().join("media.json"), output: None, creator }
    }

    /// Every copy of a cart or runtime, the one to use first
    pub fn carts(&self, name: &str) -> Vec<PathBuf> {
        self.output.iter().map(PathBuf::as_path).chain(self.all()).map(|d| d.join(name)).filter(|p| p.is_file()).collect()
    }

    /// A recipe's tested cart, or the runtime it makes, by name
    pub fn made(&self, recipe: &Recipe) -> Option<PathBuf> {
        let name = recipe.output_name()?;
        if recipe.is_runtime {
            return [&self.runtimes, &self.creator].iter().map(|d| d.join(&name)).find(|p| p.is_file());
        }
        self.carts(&name).into_iter().next()
    }

    /// The file of the runtime a recipe names: Kazeta's own, else one made here. The newest version if
    /// there are several
    pub fn runtime(&self, name: &str) -> Option<PathBuf> {
        [&self.runtimes, &self.creator].iter().find_map(|d| media::runtimes_in(d, name).pop())
    }

    /// The directories with what was made, the one to use first
    pub fn all(&self) -> [&Path; 3] {
        [&self.content, &self.runtimes, &self.creator]
    }

    /// Moves a cart or runtime just made to where Kazeta looks for them
    pub fn keep(&self, cart: &Path) -> Result<PathBuf, String> {
        let kept = if cart.extension().is_some_and(|e| e == "kzr") { &self.runtimes } else { &self.content };
        let dir = self.output.as_ref().unwrap_or(kept);
        let to = dir.join(cart.file_name().unwrap_or_default());
        let fail = |e: io::Error| format!("Can't move it to {}: {e}", dir.display());
        fs::create_dir_all(dir).map_err(fail)?;
        if fs::rename(cart, &to).is_ok() {
            return Ok(to);
        }
        // on another file system: it gets its name once complete
        let part = to.with_extension("part");
        if let Err(e) = fs::copy(cart, &part).and_then(|_| fs::File::open(&part)?.sync_all()).and_then(|_| fs::rename(&part, &to)) {
            let _ = fs::remove_file(&part);
            return Err(fail(e));
        }
        let _ = fs::remove_file(cart);
        Ok(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_carts() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-places", std::process::id()));
        let p = Places { creator: dir.join("creator"), content: dir.join("kazeta/content"), runtimes: dir.join("kazeta/runtimes"), builds: dir.join("b"), collection: dir.join("m"), output: None };
        fs::create_dir_all(&p.creator).unwrap();
        fs::create_dir_all(&p.runtimes).unwrap();
        fs::write(p.creator.join("a_12345.kzp"), "cart").unwrap();
        let kept = p.keep(&p.creator.join("a_12345.kzp")).unwrap();
        assert_eq!(p.carts("a_12345.kzp"), std::slice::from_ref(&kept));

        fs::write(p.creator.join("a_12345.kzp"), "own").unwrap();
        assert_eq!(p.carts("a_12345.kzp").len(), 2);
        let there = Places { output: Some(p.creator.clone()), ..p.clone() };
        assert_eq!(there.keep(&p.creator.join("a_12345.kzp")).unwrap(), p.creator.join("a_12345.kzp"));
        assert_eq!(there.carts("a_12345.kzp")[0], p.creator.join("a_12345.kzp"));

        // Kazeta's runtimes before those made here, even newer ones
        fs::write(p.creator.join("windows-3.1.kzr"), "").unwrap();
        assert_eq!(p.runtime("windows"), Some(p.creator.join("windows-3.1.kzr")));
        fs::write(p.creator.join("windows-3.0.kzr"), "").unwrap();
        assert_eq!(p.keep(&p.creator.join("windows-3.0.kzr")).unwrap(), p.runtimes.join("windows-3.0.kzr"));
        assert!(!p.creator.join("windows-3.0.kzr").exists());
        assert_eq!(p.carts("windows-3.0.kzr"), [p.runtimes.join("windows-3.0.kzr")]);
        assert_eq!(p.runtime("windows"), Some(p.runtimes.join("windows-3.0.kzr")));
        fs::remove_dir_all(dir).unwrap();
    }
}
