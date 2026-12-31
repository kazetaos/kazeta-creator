//! Which DLC the Steam emulators (Goldberg and its fork, gbe_fork) report as owned. They report all of it
//! unless a file next to them lists what's owned, and many games come with the content of DLC sold
//! separately. So carts with an emulator get that file, with only the free DLC in it, and DLC carts replace it.
//! They also get one with the user's name, which some games show: the emulators' own default is a joke.

use std::path::Path;

use crate::recipes::{Pairs, Recipe};

use super::{edit, failed, write};

/// An emulator's file that lists the DLC
#[derive(Debug, PartialEq)]
pub struct DlcList {
    /// Its path in the cart
    pub file: String,
    is_fork: bool,
}

impl DlcList {
    /// The file with the user's name, next to the list, and what's in it
    fn user_name(&self) -> (String, &'static str) {
        let dir = self.file.rsplit_once('/').map_or("", |d| d.0);
        if self.is_fork {
            (format!("{dir}/configs.user.ini"), "[user::general]\naccount_name=Player\n")
        } else {
            (format!("{dir}/force_account_name.txt"), "Player")
        }
    }

    fn empty(&self) -> &'static str {
        if self.is_fork { "[app::dlcs]\nunlock_all=0\n" } else { "" }
    }

    /// The list with this DLC (id, name) added
    fn with(&self, text: &str, dlc: &[(String, String)]) -> String {
        if self.is_fork {
            let mut settings: Pairs<Pairs<String>> = Pairs::default();
            for (id, name) in dlc {
                *settings.entry("app::dlcs").entry(id) = name.clone();
            }
            return edit::set_ini_text(text, &settings);
        }
        let listed = |id: &str| text.lines().any(|l| l.split_once('=').is_some_and(|(i, _)| i.trim() == id));
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        for (id, name) in dlc.iter().filter(|d| !listed(&d.0)) {
            out += &format!("{id}={name}\n");
        }
        out
    }
}

/// A game's free DLC. The names are only shown by a few games, if at all
fn free_dlc(game: &Recipe) -> Vec<(String, String)> {
    game.free_dlc.iter().map(|id| (id.clone(), "DLC".into())).collect()
}

/// The lists of the emulators a recipe adds
pub fn dlc_lists(recipe: &Recipe) -> Vec<DlcList> {
    let mut lists = Vec::new();
    for source in &recipe.sources {
        let uri = source.uri.as_deref().unwrap_or_default();
        let is_fork = uri.contains("/gbe_fork/");
        if !is_fork && !uri.contains("/goldberg_emulator/") {
            continue;
        }
        let to = source.destination.as_deref().unwrap_or_default();
        let dir = to.rsplit_once('/').map_or("", |d| d.0).trim_start_matches("./").trim_matches('/');
        let dir = if dir.is_empty() || dir == "." { String::new() } else { format!("{dir}/") };
        let list = DlcList { file: format!("{dir}steam_settings/{}", if is_fork { "configs.app.ini" } else { "DLC.txt" }), is_fork };
        if !lists.contains(&list) {
            lists.push(list);
        }
    }
    lists
}

/// Adds the lists the recipe has none of its own for, and its free DLC to them
pub fn lock_dlc(recipe: &Recipe, cart: &Path) -> Result<(), String> {
    let (lists, free) = (dlc_lists(recipe), free_dlc(recipe));
    if lists.is_empty() && !free.is_empty() {
        return Err(format!("free_dlc: {} has no Steam emulator", recipe.id));
    }
    for list in lists {
        let path = cart.join(&list.file);
        if !path.exists() {
            put(&path, &list.with(list.empty(), &free))?;
        } else if !free.is_empty() {
            let text = std::fs::read_to_string(&path).map_err(failed(&path))?;
            put(&path, &list.with(&text, &free))?;
        }
    }
    Ok(())
}

/// Names the user "Player" for the emulators the recipe has no name of its own for
pub fn name_user(recipe: &Recipe, cart: &Path) -> Result<(), String> {
    for (file, text) in dlc_lists(recipe).iter().map(DlcList::user_name) {
        let path = cart.join(file);
        if !path.exists() {
            put(&path, text)?;
        }
    }
    Ok(())
}

/// Adds DLC to the lists of the game `base`. They are read from `cart` if they're there (DLC is built
/// on top of its base game), else they're the ones the game's cart gets
pub fn unlock_dlc(base: &Recipe, cart: &Path, dlc: &[(String, String)]) -> Result<(), String> {
    let lists = dlc_lists(base);
    if lists.is_empty() {
        return Err(format!("steam_dlc: {} has no Steam emulator", base.id));
    }
    for list in lists {
        let path = cart.join(&list.file);
        let text = if path.exists() { std::fs::read_to_string(&path).map_err(failed(&path))? } else {
            let own = base.sources.iter().rev().find(|s| s.destination.as_deref() == Some(&list.file)).and_then(|s| s.content.clone());
            list.with(&own.unwrap_or_else(|| list.empty().into()), &free_dlc(base))
        };
        put(&path, &list.with(&text, dlc))?;
    }
    Ok(())
}

fn put(path: &Path, text: &str) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().unwrap_or(path)).map_err(failed(path))?;
    write(path, text)?;
    // like a file from the recipe
    super::set_mode(path, 0o644).map_err(failed(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn locks_and_unlocks_dlc() {
        let db = crate::recipes::parse("
- name: G
  id: g
  sources:
    - {uri: 'https://gitlab.com/Mr_Goldberg/goldberg_emulator/-/jobs/1/artifacts/download', include: steam_api.dll, destination: a/b/}
    - {uri: 'https://github.com/Detanup01/gbe_fork/releases/download/r/e.7z', include: x/steam_api.dll}
    - {uri: 'https://github.com/Detanup01/gbe_fork/releases/download/r/e.7z', include: x/other.dll, destination: ./other.dll}
- name: Own
  id: own
  sources:
    - {uri: 'https://gitlab.com/Mr_Goldberg/goldberg_emulator/-/jobs/1/artifacts/download', destination: lib/libsteam_api.so}
    - {type: inline, destination: lib/steam_settings/DLC.txt, content: '1=Main'}
- name: Free
  id: free
  free_dlc: [7, 8]
  sources: [{uri: 'https://gitlab.com/Mr_Goldberg/goldberg_emulator/-/jobs/1/artifacts/download', destination: f/}]
- {name: None, id: none, free_dlc: 7, sources: [{uri: 'steam://x'}]}
").unwrap();
        let files: Vec<String> = dlc_lists(&db[0]).into_iter().map(|l| l.file).collect();
        assert_eq!(files, ["a/b/steam_settings/DLC.txt", "steam_settings/configs.app.ini"]);

        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-emulator", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
        lock_dlc(&db[0], &dir).unwrap();
        assert_eq!((read(&files[0]), read(&files[1])), (String::new(), "[app::dlcs]\nunlock_all=0\n".into()));
        name_user(&db[0], &dir).unwrap();
        assert_eq!((read("a/b/steam_settings/force_account_name.txt"), read("steam_settings/configs.user.ini")), ("Player".into(), "[user::general]\naccount_name=Player\n".into()));
        fs::write(dir.join("a/b/steam_settings/force_account_name.txt"), "Own").unwrap();
        name_user(&db[0], &dir).unwrap();
        assert_eq!(read("a/b/steam_settings/force_account_name.txt"), "Own");
        // a list that's there stays
        let dlc = [("5".to_string(), "Five".to_string()), ("6".into(), "Six".into())];
        unlock_dlc(&db[0], &dir, &dlc).unwrap();
        lock_dlc(&db[0], &dir).unwrap();
        assert_eq!((read(&files[0]), read(&files[1])), ("5=Five\n6=Six\n".into(), "[app::dlcs]\nunlock_all=0\n5=Five\n6=Six\n".into()));
        // the game's own list is kept, also when its cart isn't there
        unlock_dlc(&db[1], &dir, &dlc[..1]).unwrap();
        assert_eq!(read("lib/steam_settings/DLC.txt"), "1=Main\n5=Five\n");
        // free DLC is in the game's own list, and stays in that of its DLC
        unlock_dlc(&db[2], &dir, &dlc[..1]).unwrap();
        assert_eq!(read("f/steam_settings/DLC.txt"), "7=DLC\n8=DLC\n5=Five\n");
        fs::remove_dir_all(dir.join("f")).unwrap();
        lock_dlc(&db[2], &dir).unwrap();
        assert_eq!(read("f/steam_settings/DLC.txt"), "7=DLC\n8=DLC\n");
        assert!(unlock_dlc(&db[3], &dir, &dlc).is_err() && lock_dlc(&db[3], &dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
