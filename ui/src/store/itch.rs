//! itch.io, with an API key the user makes on its website. Only games in the library (bought or
//! claimed) are found.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::{Stores, get_json, id_text, match_titles, recipes_by_title, request, text, write_private};
use crate::catalog::{LibraryGame, norm};
use crate::command::Task;
use crate::recipes::Recipe;

const API: &str = "https://api.itch.io";
const KEYS_PAGE: &str = "https://itch.io/user/settings/api-keys";

pub fn key_file(stores: &Stores) -> PathBuf {
    stores.config.join("itch-api-key")
}

pub fn login(stores: &Stores, answer: &str, task: &Arc<Task>, open: &dyn Fn(&str)) -> Result<(), String> {
    let key = if answer.is_empty() {
        task.say(KEYS_PAGE);
        open(KEYS_PAGE);
        task.ask("API key:")?
    } else {
        answer.to_string()
    };
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err("That isn't an API key".into());
    }
    get_json(&format!("{API}/profile"), Some(&key))
        .map_err(|e| if e.status.is_some_and(|s| s < 500) { "itch.io refused the API key".into() } else { e.text })?;
    write_private(&key_file(stores), &key)
}

pub struct Itch {
    key: String,
}

impl Itch {
    pub fn new(stores: &Stores) -> Result<Itch, String> {
        let key = fs::read_to_string(key_file(stores)).map_err(|_| "Not signed in to itch.io")?;
        Ok(Itch { key: key.trim().to_string() })
    }

    /// The download keys of the owned games
    fn owned(&self) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        for page in 1.. {
            let mut answer = get_json(&format!("{API}/profile/owned-keys?page={page}"), Some(&self.key))
                .map_err(|e| if matches!(e.status, Some(401 | 403)) { "The itch.io API key was revoked: sign in again".into() } else { e.text })?;
            // (an empty list comes as an object)
            let Value::Array(keys) = answer["owned_keys"].take() else { break };
            let n = keys.len() as u64;
            out.extend(keys);
            if n < answer["per_page"].as_u64().unwrap_or(50).max(1) {
                break;
            }
        }
        Ok(out)
    }

    pub fn library(&self, recipes: &[&Recipe]) -> Result<Vec<LibraryGame>, String> {
        let keys = self.owned()?;
        let titles: Vec<(String, String)> = keys.iter().map(|k| (id_text(&k["game"]["id"]), text(&k["game"], "title").to_string())).collect();
        // (a game can be owned through several keys)
        let mut seen = HashSet::new();
        let titles: Vec<(String, String)> = titles.into_iter().filter(|t| seen.insert(t.0.clone())).collect();
        let used = recipes_by_title(recipes, &titles);
        let mut games: HashMap<String, &Value> = keys.iter().map(|k| (id_text(&k["game"]["id"]), &k["game"])).collect();
        Ok(titles.into_iter().map(|(key, title)| LibraryGame {
            title,
            platforms: games.remove(&key).map(platforms).unwrap_or_default(),
            recipes: used.get(&key).cloned().unwrap_or_default(),
            folder: None,
            key,
        }).collect())
    }

    /// {file name: API address of its download} the store has for a recipe
    pub fn files(&self, recipe: &Recipe, names: &[String], task: &Task) -> Result<HashMap<String, String>, String> {
        let keys = self.owned()?;
        let titles: Vec<String> = keys.iter().map(|k| norm(text(&k["game"], "title"))).collect();
        let titled = match_titles(&recipe.name, &titles);
        let mut found = HashMap::new();
        // the recipe's game first, then the other owned games: a file can come with another title
        let others = (0..keys.len()).filter(|i| !titled.contains(i));
        for (i, is_titled) in titled.iter().map(|i| (*i, true)).chain(others.map(|i| (i, false))) {
            if !is_titled && names.iter().all(|n| found.contains_key(n)) {
                break;
            }
            if task.is_cancelled() {
                return Err("Cancelled".into());
            }
            let key = id_text(&keys[i]["id"]);
            let answer = get_json(&format!("{API}/games/{}/uploads?download_key_id={key}", id_text(&keys[i]["game"]["id"])), Some(&self.key))?;
            for upload in answer["uploads"].as_array().into_iter().flatten() {
                let name = text(upload, "filename").to_string();
                if is_titled || names.contains(&name) {
                    found.insert(name, format!("{API}/uploads/{}/download?download_key_id={key}", id_text(&upload["id"])));
                }
            }
        }
        Ok(found)
    }

    /// The name of the file to download for a game
    pub fn upload(&self, id: &str, platform: &str) -> Result<Option<String>, String> {
        let mut uploads = Vec::new();
        // (a game can be owned through several keys)
        for key in self.owned()?.iter().filter(|k| id_text(&k["game"]["id"]) == id) {
            let url = format!("{API}/games/{id}/uploads?download_key_id={}", id_text(&key["id"]));
            uploads.extend(get_json(&url, Some(&self.key))?["uploads"].as_array().into_iter().flatten().cloned());
        }
        Ok(choose(&uploads, platform))
    }

    /// The address to download an upload from: the API answers with a redirect to it, to be followed
    /// without the API key
    pub fn link(&self, url: &str) -> Result<String, String> {
        let response = request(url, Some(&self.key), false)?;
        if let Some(to) = response.headers().get("location").and_then(|l| l.to_str().ok()) {
            return Ok(to.to_string());
        }
        let text = response.into_body().read_to_string().map_err(|e| e.to_string())?;
        serde_json::from_str::<Value>(&text).ok().and_then(|v| Some(v["url"].as_str()?.to_string()))
            .ok_or("itch.io's answer has no download address".into())
    }
}

/// The upload for a platform: the full game, for 64 bits if there are several
fn choose(uploads: &[Value], platform: &str) -> Option<String> {
    let is_demo = |u: &Value| u["demo"].as_bool() == Some(true) || u["traits"].as_array().into_iter().flatten().any(|t| t == "demo");
    let names: Vec<&str> = uploads.iter().filter(|u| platforms(u).iter().any(|p| p == platform) && !is_demo(u))
        .map(|u| text(u, "filename")).filter(|n| !n.is_empty()).collect();
    names.iter().find(|n| n.contains("64")).or(names.first()).map(|n| n.to_string())
}

/// Given as traits (p_windows) in newer answers, as booleans in older ones
fn platforms(game: &Value) -> Vec<String> {
    let traits: Vec<String> = game["traits"].as_array().into_iter().flatten()
        .filter_map(|t| Some(t.as_str()?.strip_prefix("p_")?.to_string())).collect();
    if !traits.is_empty() {
        return traits;
    }
    ["windows", "linux", "osx", "android"].iter()
        .filter(|o| game[format!("p_{o}")].as_bool() == Some(true)).map(|o| o.to_string()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn chooses_an_upload() {
        let uploads = [
            serde_json::json!({"filename": "demo-x64.zip", "traits": ["p_windows", "demo"]}),
            serde_json::json!({"filename": "game-win32.zip", "traits": ["p_windows"]}),
            serde_json::json!({"filename": "game-win64.zip", "p_windows": true}),
            serde_json::json!({"filename": "game.tar.gz", "traits": ["p_linux"]}),
            serde_json::json!({"filename": "soundtrack64.zip", "traits": []}),
        ];
        let name = |platform| super::choose(&uploads, platform);
        assert_eq!((name("windows").as_deref(), name("linux").as_deref(), name("osx")), (Some("game-win64.zip"), Some("game.tar.gz"), None));
    }
}
