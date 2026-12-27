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

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Show {
    All,
    WithRecipe,
    Carts,
    /// Carts written to drives, which the interface lists by drive instead of by game
    OnMedia,
    Runtimes,
}

pub struct Filter {
    pub show: Show,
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
        let recipe_of_store = |r: &&usize| self.store.is_empty() || recipes[**r].provider == self.store;
        let ok = match self.show {
            Show::All => self.store.is_empty() || game.recipes.iter().any(|r| recipe_of_store(&r))
                || game.owned.iter().any(|o| o.store == self.store),
            Show::WithRecipe => game.recipes.iter().any(|r| recipe_of_store(&r)),
            Show::Carts => game.recipes.iter().any(|r| recipe_of_store(&r) && has_cart(*r)),
            Show::OnMedia => false,
            Show::Runtimes => true,
        };
        // of the games with recipes, those owned where the recipe takes the game from
        let owned = match self.show {
            _ if !self.owned_only => true,
            Show::Runtimes => true,
            Show::All => game.owned.iter().any(|o| self.store.is_empty() || o.store == self.store),
            _ => game.recipes.iter().filter(recipe_of_store).any(|r| game.owns(&recipes[*r])),
        };
        let words = self.search.split_whitespace().map(norm);
        ok && owned && words.filter(|w| !w.is_empty()).all(|w| game.norm.contains(&w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe(name: &str, id: &str, provider: &str) -> Recipe {
        Recipe {
            name: name.into(), id: id.into(), hash: None, provider: provider.into(), platform: "linux".into(),
            runtime: None, steam_app_id: None, is_runtime: provider.is_empty(), extends: None, sources: vec![], tricks: None, exec: None, path: None,
            env: Default::default(), gamescope: None, gamescope_replace: false, own_saves: false, timestamp: None, ini: Default::default(),
            patches: Default::default(), post: vec![],
        }
    }

    fn lib(games: &[(&str, &str, &[&str])]) -> Library {
        let games = games.iter().map(|(t, k, r)| LibraryGame {
            title: t.to_string(), key: k.to_string(), platforms: vec![], recipes: r.iter().map(|s| s.to_string()).collect(),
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
    fn filters() {
        let (recipes, games) = setup();
        let count = |show, owned_only, store: &str, search: &str| {
            let f = Filter { show, owned_only, store: store.into(), search: search.into() };
            games.iter().filter(|g| f.matches(g, &recipes, |r| r == 1)).count()
        };
        assert_eq!(count(Show::All, false, "", ""), 7);
        assert_eq!(count(Show::WithRecipe, false, "", ""), 2);
        assert_eq!(count(Show::WithRecipe, true, "", ""), 1);
        assert_eq!(count(Show::WithRecipe, true, "itch", ""), 0);
        assert_eq!(count(Show::All, true, "steam", ""), 3);
        assert_eq!(count(Show::Carts, false, "", ""), 1);
        assert_eq!(count(Show::Runtimes, false, "", ""), 1);
        assert_eq!(count(Show::All, false, "", "the mess"), 0); // "the" isn't in the normalized title
        assert_eq!(count(Show::All, false, "", "MESS"), 1);
    }
}
