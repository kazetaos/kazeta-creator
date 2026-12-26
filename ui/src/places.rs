//! Where carts and runtimes are: in Kazeta's data directory, and in kazeta-creator's, where
//! kazeta-creator makes them when it's run without the UI.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::media;
use crate::recipes::Recipe;

#[derive(Clone, Debug)]
pub struct Places {
    pub creator: PathBuf,
    /// Where carts are kept: ~/.local/share/kazeta/content
    pub content: PathBuf,
    /// Kazeta's runtimes: ~/.local/share/kazeta/runtimes
    pub runtimes: PathBuf,
    /// Where unverified carts are recorded
    pub builds: PathBuf,
}

/// Kazeta's data directory
pub fn kazeta_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let data = if cfg!(windows) { std::env::var_os("LOCALAPPDATA") } else { std::env::var_os("XDG_DATA_HOME") };
    data.map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or_else(|| home.join(".local/share")).join("kazeta")
}

impl Places {
    /// Every copy of a cart, the one to use first
    pub fn carts(&self, name: &str) -> Vec<PathBuf> {
        [&self.content, &self.creator].iter().map(|d| d.join(name)).filter(|p| p.is_file()).collect()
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

    /// Moves a cart just made to where carts are kept
    pub fn keep(&self, cart: &Path) -> Result<PathBuf, String> {
        let to = self.content.join(cart.file_name().unwrap_or_default());
        let fail = |e: io::Error| format!("Can't move the cart to {}: {e}", self.content.display());
        fs::create_dir_all(&self.content).map_err(fail)?;
        if fs::rename(cart, &to).is_ok() {
            return Ok(to);
        }
        // on another file system: it gets its name once complete
        let part = to.with_extension("kzp.part");
        if let Err(e) = fs::copy(cart, &part).and_then(|_| fs::File::open(&part)?.sync_all()).and_then(|_| fs::rename(&part, &to)) {
            let _ = fs::remove_file(&part);
            return Err(fail(e));
        }
        let _ = fs::remove_file(cart);
        Ok(to)
    }

    /// Makes a file available in kazeta-creator's directory, the only place it looks for the base game
    /// of DLC and for runtimes, until the result is dropped
    pub fn lend(&self, file: &Path, name: &str) -> Result<Lent, String> {
        let link = self.creator.join(name);
        if fs::read_link(&link).is_ok() {
            let _ = fs::remove_file(&link); // left by an earlier run that was killed
        }
        if link.exists() {
            return Ok(Lent(None));
        }
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(file, &link);
        #[cfg(not(unix))]
        let made = fs::hard_link(file, &link);
        made.map_err(|e| format!("{}: {e}", link.display()))?;
        Ok(Lent(Some(link)))
    }
}

pub struct Lent(Option<PathBuf>);

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some(link) = &self.0 && (cfg!(not(unix)) || fs::read_link(link).is_ok()) {
            let _ = fs::remove_file(link);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_and_lends() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-places", std::process::id()));
        let p = Places { creator: dir.join("creator"), content: dir.join("kazeta/content"), runtimes: dir.join("kazeta/runtimes"), builds: dir.join("b") };
        fs::create_dir_all(&p.creator).unwrap();
        fs::create_dir_all(&p.runtimes).unwrap();
        fs::write(p.creator.join("a_12345.kzp"), "cart").unwrap();
        let kept = p.keep(&p.creator.join("a_12345.kzp")).unwrap();
        assert_eq!(p.carts("a_12345.kzp"), std::slice::from_ref(&kept));

        let lent = p.lend(&kept, "a_12345.kzp").unwrap();
        assert_eq!(fs::read(p.creator.join("a_12345.kzp")).unwrap(), b"cart");
        drop(lent);
        assert!(!p.creator.join("a_12345.kzp").exists() && kept.is_file());
        // a file of the creator's own is used, and stays
        fs::write(p.creator.join("a_12345.kzp"), "own").unwrap();
        drop(p.lend(&kept, "a_12345.kzp").unwrap());
        assert_eq!(p.carts("a_12345.kzp").len(), 2);

        // Kazeta's runtimes before those made here, even newer ones
        fs::write(p.creator.join("windows-3.1.kzr"), "").unwrap();
        assert_eq!(p.runtime("windows"), Some(p.creator.join("windows-3.1.kzr")));
        fs::write(p.runtimes.join("windows-3.0.kzr"), "").unwrap();
        assert_eq!(p.runtime("windows"), Some(p.runtimes.join("windows-3.0.kzr")));
        fs::remove_dir_all(dir).unwrap();
    }
}
