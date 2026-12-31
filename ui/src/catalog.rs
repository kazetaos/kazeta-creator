//! The list of games: the stores' libraries and the recipes, with
//! a game owned in several stores, or with several recipes, shown once.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::recipes::Recipe;

/// Stores that can be signed in to: (name, title)
pub const STORES: [(&str, &str); 5] =
    [("steam", "Steam"), ("gog", "GOG"), ("epic", "Epic"), ("amazon", "Amazon"), ("itch", "itch.io")];

pub fn store_title(name: &str) -> &str {
    match name {
        "humble" => "Humble",
        "github" => "GitHub",
        "disc" => "Disc",
        "" => "Runtime",
        _ => STORES.iter().find(|s| s.0 == name).map_or(name, |s| s.1),
    }
}

/// Whether games can be listed and downloaded from the store
pub fn has_library(name: &str) -> bool {
    STORES.iter().any(|s| s.0 == name)
}

pub fn platform_title(name: &str) -> &str {
    match name {
        "windows" => "Windows",
        "linux" => "Linux",
        // Macs before Mac OS X; the stores' names below are for the current system
        "classic-mac" => "Classic Mac",
        "osx" | "mac" | "macos" => "macOS",
        "android" => "Android",
        _ => name,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LibraryGame {
    pub title: String,
    pub key: String,
    pub platforms: Vec<String>,
    /// ids of the store's recipes using it
    pub recipes: Vec<String>,
    /// The directory the store installs it in, which recipes name, if the store tells
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Library {
    #[serde(default)]
    pub games: Vec<LibraryGame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When it was listed (Unix time)
    #[serde(default)]
    pub fetched: u64,
}

/// {store: library}
pub type Libraries = BTreeMap<String, Library>;

#[derive(Clone, Debug)]
pub struct Owned {
    pub store: String,
    pub game: LibraryGame,
}

#[derive(Clone, Debug)]
pub struct Game {
    pub title: String,
    /// Stays the same when the list is rebuilt, for the selection
    pub key: String,
    /// The title as searched and sorted
    pub norm: String,
    /// Indexes into the recipes
    pub recipes: Vec<usize>,
    pub owned: Vec<Owned>,
    pub is_runtime: bool,
}

impl Game {
    /// Whether the store's copy this recipe is made from is in the library. The library's own
    /// matching to recipes is used as it's what the download will go by
    pub fn owns(&self, recipe: &Recipe) -> bool {
        self.owned.iter().any(|o| o.store == recipe.provider && o.game.recipes.contains(&recipe.id))
    }
}

/// A title without case, punctuation or a leading "The", to compare them. Letters of
/// other scripts are kept, so those titles don't all look the same
pub fn norm(title: &str) -> String {
    let lower = title.to_lowercase();
    let lower = lower.strip_prefix("the ").unwrap_or(&lower).replace("goty", "game of the year");
    lower.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Adds the user's own recipes to the library games they use, as they can be newer than the library's list
pub fn link_own_recipes(recipes: &[Recipe], libraries: &mut Libraries) {
    for r in recipes.iter().filter(|r| r.local.is_some() && r.extends.is_none() && !r.is_runtime) {
        let Some(library) = libraries.get_mut(&r.provider) else { continue };
        let name = norm(&r.name);
        let uses = |g: &LibraryGame| (!name.is_empty() && norm(&g.title) == name)
            || g.folder.as_ref().is_some_and(|f| r.sources.iter().any(|s| s.uri.as_ref().is_some_and(|u| *u == format!("{}://{f}", r.provider))));
        for game in library.games.iter_mut().filter(|g| uses(g)) {
            if !game.recipes.contains(&r.id) {
                game.recipes.push(r.id.clone());
            }
        }
    }
}

pub fn build(recipes: &[Recipe], libraries: &Libraries) -> Vec<Game> {
    let mut games: Vec<Game> = Vec::new();
    let mut by_id: HashMap<&str, usize> = HashMap::new();
    let mut by_title: HashMap<String, usize> = HashMap::new();
    for (i, r) in recipes.iter().enumerate() {
        let g = *by_id.entry(&r.id).or_insert_with(|| {
            games.push(Game {
                title: r.name.clone(),
                key: format!("recipe:{}", r.id),
                norm: norm(&r.name),
                recipes: Vec::new(),
                owned: Vec::new(),
                is_runtime: r.is_runtime,
            });
            games.len() - 1
        });
        games[g].recipes.push(i);
        if !r.is_runtime {
            by_title.entry(norm(&r.name)).or_insert(g);
        }
    }
    for (store, library) in libraries {
        for game in &library.games {
            let owned = Owned { store: store.clone(), game: game.clone() };
            let used: Vec<usize> = game.recipes.iter().filter_map(|id| by_id.get(id.as_str()).copied()).collect();
            if !used.is_empty() {
                for g in used {
                    games[g].owned.push(owned.clone());
                }
                continue;
            }
            let n = norm(&game.title);
            let g = by_title.get(&n).copied().filter(|_| !n.is_empty()).unwrap_or_else(|| {
                games.push(Game {
                    title: game.title.clone(),
                    key: format!("{}:{}", store, game.key),
                    norm: n.clone(),
                    recipes: Vec::new(),
                    owned: Vec::new(),
                    is_runtime: false,
                });
                by_title.insert(n, games.len() - 1);
                games.len() - 1
            });
            games[g].owned.push(owned);
        }
    }
    games.sort_by(|a, b| (&a.norm, &a.key).cmp(&(&b.norm, &b.key)));
    games
}

/// The tabs, in the order carts are made and used
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Show {
    Games,
    /// Games whose cart has been made
    Carts,
    /// Carts written to drives, which the interface lists by drive instead of by game
    Drives,
    Runtimes,
    /// What was downloaded to make carts, which the interface lists by file
    GameFiles,
}

pub struct Filter {
    pub show: Show,
    /// These three are only for `Show::Games`
    pub with_recipe: bool,
    /// Only games with a recipe of the user's own
    pub own_recipe: bool,
    pub owned_only: bool,
    /// Store name, or empty for every store
    pub store: String,
    pub search: String,
}

impl Filter {
    /// `has_cart`: whether a cart of the recipe has been made
    pub fn matches(&self, game: &Game, recipes: &[Recipe], has_cart: impl Fn(usize) -> bool) -> bool {
        if game.is_runtime != (self.show == Show::Runtimes) {
            return false;
        }
        let of_store = |store: &String| self.store.is_empty() || *store == self.store;
        let recipe_of_store = |r: usize| of_store(&recipes[r].provider);
        let mut game_recipes = game.recipes.iter().copied();
        let ok = match self.show {
            // owned where the recipe takes the game from
            Show::Games if self.with_recipe || self.own_recipe => game_recipes.any(|r| recipe_of_store(r)
                && (!self.own_recipe || recipes[r].local.is_some()) && (!self.owned_only || game.owns(&recipes[r]))),
            Show::Games => game.owned.iter().any(|o| of_store(&o.store)) || (!self.owned_only && game_recipes.any(recipe_of_store)),
            Show::Carts => game_recipes.any(|r| recipe_of_store(r) && has_cart(r)),
            Show::Drives | Show::GameFiles => false,
            Show::Runtimes => true,
        };
        let words = self.search.split_whitespace().map(norm);
        ok && words.filter(|w| !w.is_empty()).all(|w| game.norm.contains(&w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(name: &str, id: &str, provider: &str) -> Recipe {
        Recipe {
            name: name.into(), id: id.into(), provider: provider.into(), platform: "linux".into(), is_runtime: provider.is_empty(),
            ..Default::default()
        }
    }

    fn lib(games: &[(&str, &str, &[&str])]) -> Library {
        let games = games.iter().map(|(t, k, r)| LibraryGame {
            title: t.to_string(), key: k.to_string(), platforms: vec![], recipes: r.iter().map(|s| s.to_string()).collect(), folder: None,
        }).collect();
        Library { games, ..Default::default() }
    }

    fn setup() -> (Vec<Recipe>, Vec<Game>) {
        let recipes = vec![
            recipe("The Messenger", "messenger", "gog"),
            recipe("Celeste", "celeste", "itch"),
            recipe("Celeste", "celeste", "steam"),
            recipe("Windows 3", "windows-3.0", ""),
        ];
        let libraries = Libraries::from([
            ("steam".into(), lib(&[("Messenger", "1", &[]), ("Celeste™", "2", &["celeste"]), ("Other", "3", &[])])),
            ("epic".into(), lib(&[("OTHER", "x", &[]), ("ゲーム", "j", &[]), ("別", "k", &[]), ("!!!", "l", &[]), ("???", "m", &[])])),
        ]);
        let games = build(&recipes, &libraries);
        (recipes, games)
    }

    #[test]
    fn merges_games() {
        let (recipes, games) = setup();
        let get = |t: &str| games.iter().find(|g| g.title == t).unwrap();
        assert_eq!(get("Celeste").recipes, [1, 2]);
        assert!(get("Celeste").owns(&recipes[2]) && !get("Celeste").owns(&recipes[1]));
        // owned in a store without a recipe: shown with the game, but the recipe can't use it
        assert_eq!(get("The Messenger").owned.len(), 1);
        assert!(!get("The Messenger").owns(&recipes[0]));
        assert_eq!(games.iter().filter(|g| g.norm == "other").count(), 1);
        // messenger, celeste, runtime, other, 2 Japanese titles and 2 without letters
        assert_eq!(games.len(), 8);
    }

    #[test]
    fn links_own_recipes() {
        let (mut recipes, _) = setup();
        let mut libraries = Libraries::from([("steam".into(), lib(&[("Other", "3", &[]), ("Renamed", "4", &[])]))]);
        libraries.get_mut("steam").unwrap().games[1].folder = Some("Dir".into());
        for (name, id, uri) in [("other", "other", "steam://x"), ("Mine", "mine", "steam://Dir")] {
            let source = crate::recipes::Source { uri: Some(uri.into()), ..Default::default() };
            recipes.push(Recipe { local: Some("x.yaml".into()), sources: vec![source], ..recipe(name, id, "steam") });
        }
        link_own_recipes(&recipes, &mut libraries);
        link_own_recipes(&recipes, &mut libraries);
        let games = &libraries["steam"].games;
        assert_eq!((&games[0].recipes[..], &games[1].recipes[..]), (&["other".to_string()][..], &["mine".to_string()][..]));
        assert!(build(&recipes, &libraries).iter().any(|g| g.title == "Mine" && g.owns(&recipes[5])));
    }

    #[test]
    fn filters() {
        let (recipes, games) = setup();
        let count = |show, with_recipe, owned_only, store: &str, search: &str| {
            let f = Filter { show, with_recipe, own_recipe: false, owned_only, store: store.into(), search: search.into() };
            games.iter().filter(|g| f.matches(g, &recipes, |r| r == 1)).count()
        };
        assert_eq!(count(Show::Games, false, false, "", ""), 7);
        assert_eq!(count(Show::Games, true, false, "", ""), 2);
        assert_eq!(count(Show::Games, true, true, "", ""), 1);
        assert_eq!(count(Show::Games, true, true, "itch", ""), 0);
        assert_eq!(count(Show::Games, false, true, "steam", ""), 3);
        assert_eq!(count(Show::Carts, false, false, "", ""), 1);
        assert_eq!(count(Show::Carts, true, true, "", ""), 1); // the filters of another tab
        assert_eq!(count(Show::Runtimes, false, false, "", ""), 1);
        assert_eq!(count(Show::Games, false, false, "", "the mess"), 0); // "the" isn't in the normalized title
        assert_eq!(count(Show::Games, false, false, "", "MESS"), 1);

        // the user's own for a game that has another one, from the store it isn't owned in
        let mut recipes = recipes;
        recipes[1].local = Some("celeste.yaml".into());
        let own = |show, owned_only, store: &str| {
            let f = Filter { show, with_recipe: false, own_recipe: true, owned_only, store: store.into(), search: String::new() };
            games.iter().filter(|g| f.matches(g, &recipes, |r| r == 1)).count()
        };
        assert_eq!((own(Show::Games, false, ""), own(Show::Games, true, ""), own(Show::Games, false, "steam"), own(Show::Runtimes, false, "")), (1, 0, 0, 1));
    }
}
