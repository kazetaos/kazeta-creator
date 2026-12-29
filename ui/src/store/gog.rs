//! GOG, through the API of its Galaxy client, whose public client id other downloaders use as well
//! (lgogdownloader, Heroic).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{Stores, WebError, decode, encode, get_json, id_text, match_titles, recipes_by_title, text, write_private};
use crate::catalog::{LibraryGame, norm};
use crate::command::Task;
use crate::recipes::Recipe;

const CLIENT_ID: &str = "46899977096215655";
const CLIENT_SECRET: &str = "9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9";
const REDIRECT: &str = "https://embed.gog.com/on_login_success?origin=client";

pub fn token_file(stores: &Stores) -> PathBuf {
    stores.config.join("gog-token.json")
}

pub fn login(stores: &Stores, answer: &str, task: &Arc<Task>, open: &dyn Fn(&str)) -> Result<(), String> {
    let url = format!("https://auth.gog.com/auth?client_id={CLIENT_ID}&redirect_uri={}&response_type=code&layout=client2", encode(REDIRECT));
    let answer = if answer.is_empty() {
        task.say(&url);
        open(&url);
        task.ask("Address:")?
    } else {
        answer.to_string()
    };
    authenticate(stores, &format!("grant_type=authorization_code&code={}&redirect_uri={}", encode(&code(&answer)), encode(REDIRECT)))
        .map_err(|e| if e.status.is_some() { "GOG refused the address: sign in and copy it again".into() } else { e.text })?;
    Ok(())
}

/// The code in the address the sign-in ends on, or the code itself
fn code(answer: &str) -> String {
    let query = answer.split_once('?').map_or("", |q| q.1).split('#').next().unwrap_or_default();
    query.split('&').find_map(|p| p.strip_prefix("code=")).map_or(answer.trim().to_string(), decode)
}

/// Returns the access token, after keeping the sign-in
fn authenticate(stores: &Stores, params: &str) -> Result<String, WebError> {
    let mut token = get_json(&format!("https://auth.gog.com/token?client_id={CLIENT_ID}&client_secret={CLIENT_SECRET}&{params}"), None)?;
    let bad = |text: String| WebError { status: None, text };
    let access = token["access_token"].as_str().ok_or_else(|| bad("GOG's answer has no token".into()))?.to_string();
    let seconds = token["expires_in"].as_f64().or_else(|| token["expires_in"].as_str()?.parse().ok()).unwrap_or(3600.0);
    token["expires_at"] = Value::from(now() + seconds - 60.0);
    write_private(&token_file(stores), &token.to_string()).map_err(bad)?;
    Ok(access)
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

pub struct Gog {
    token: String,
    /// {download link: file name}, kept as each takes a request
    names_file: PathBuf,
    names: RefCell<BTreeMap<String, String>>,
}

impl Gog {
    pub fn new(stores: &Stores) -> Result<Gog, String> {
        let kept = fs::read(token_file(stores)).map_err(|_| "Not signed in to GOG")?;
        let kept: Value = serde_json::from_slice(&kept).map_err(|_| "The GOG sign-in is damaged: sign in again")?;
        let token = if now() < kept["expires_at"].as_f64().unwrap_or(0.0) {
            text(&kept, "access_token").to_string()
        } else {
            authenticate(stores, &format!("grant_type=refresh_token&refresh_token={}", encode(text(&kept, "refresh_token"))))
                .map_err(|e| if e.status.is_some_and(|s| s < 500) { "The GOG sign-in expired: sign in again".into() } else { e.text })?
        };
        let names_file = stores.cache.join("gog-files.json");
        let names = fs::read(&names_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Ok(Gog { token, names_file, names: RefCell::new(names) })
    }

    fn get(&self, url: &str) -> Result<Value, String> {
        Ok(get_json(url, Some(&self.token))?)
    }

    fn products(&self) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let mut page = 1;
        loop {
            let mut answer = self.get(&format!("https://embed.gog.com/account/getFilteredProducts?mediaType=1&page={page}"))?;
            let pages = answer["totalPages"].as_u64().ok_or("GOG's answer isn't a list of games: sign in again")?;
            if let Value::Array(products) = answer["products"].take() {
                out.extend(products);
            }
            if page >= pages {
                return Ok(out);
            }
            page += 1;
        }
    }

    pub fn library(&self, recipes: &[&Recipe]) -> Result<Vec<LibraryGame>, String> {
        let products = self.products()?;
        let titles: Vec<(String, String)> = products.iter().map(|p| (id_text(&p["id"]), text(p, "title").to_string())).collect();
        let mut used = recipes_by_title(recipes, &titles);
        Ok(products.iter().zip(titles).map(|(p, (key, title))| LibraryGame {
            title,
            platforms: p["worksOn"].as_object().into_iter().flatten()
                .filter(|(_, on)| on.as_bool() == Some(true)).map(|(os, _)| os.to_lowercase()).collect(),
            recipes: used.remove(&key).unwrap_or_default(),
            folder: None,
            key,
        }).collect())
    }

    /// {file name: link} of the installers the store has for a recipe
    pub fn files(&self, recipe: &Recipe, names: &[String], task: &Task) -> Result<HashMap<String, String>, String> {
        let products = self.products()?;
        let titles: Vec<String> = products.iter().map(|p| norm(text(p, "title"))).collect();
        let mut found = HashMap::new();
        for i in match_titles(&recipe.name, &titles) {
            let product = self.get(&format!("https://api.gog.com/products/{}?expand=downloads,expanded_dlcs", id_text(&products[i]["id"])))?;
            self.add_installers(&product, recipe, task, &mut found)?;
            if names.iter().all(|n| found.contains_key(n)) {
                break;
            }
            // DLC has installers of its own, and isn't among the library's products
            let dlcs = product["expanded_dlcs"].as_array().map_or(&[][..], Vec::as_slice);
            if dlcs.is_empty() {
                continue;
            }
            let owned = self.get("https://embed.gog.com/user/data/games")?;
            let owned: Vec<String> = owned["owned"].as_array().into_iter().flatten().map(id_text).collect();
            for dlc in dlcs.iter().filter(|d| owned.contains(&id_text(&d["id"]))) {
                self.add_installers(dlc, recipe, task, &mut found)?;
            }
            if names.iter().all(|n| found.contains_key(n)) {
                break;
            }
        }
        Ok(found)
    }

    /// The names of the files of a game's installer
    pub fn installers(&self, id: &str, platform: &str) -> Result<Vec<String>, String> {
        let product = self.get(&format!("https://api.gog.com/products/{id}?expand=downloads"))?;
        let names = installer(&product, platform).into_iter().map(|link| self.name(link)).collect();
        self.keep_names();
        names
    }

    fn keep_names(&self) {
        let _ = write_private(&self.names_file, &serde_json::to_string_pretty(&*self.names.borrow()).unwrap_or_default());
    }

    /// Adds the installers of a product for the recipe's platform to `found`
    fn add_installers(&self, product: &Value, recipe: &Recipe, task: &Task, found: &mut HashMap<String, String>) -> Result<(), String> {
        let installers = product["downloads"]["installers"].as_array().into_iter().flatten()
            .filter(|inst| text(inst, "os") == recipe.platform);
        for file in installers.flat_map(|inst| inst["files"].as_array().into_iter().flatten()) {
            if task.is_cancelled() {
                return Err("Cancelled".into());
            }
            let link = text(file, "downlink");
            found.entry(self.name(link)?).or_insert(link.to_string());
        }
        self.keep_names();
        Ok(())
    }

    fn name(&self, link: &str) -> Result<String, String> {
        if let Some(name) = self.names.borrow().get(link) {
            return Ok(name.clone());
        }
        let url = self.link(link)?;
        let path = url.split(['?', '#']).next().unwrap_or_default();
        let name = decode(path.rsplit('/').next().unwrap_or_default());
        self.names.borrow_mut().insert(link.to_string(), name.clone());
        Ok(name)
    }

    /// The address to download a link from, valid for a while
    pub fn link(&self, link: &str) -> Result<String, String> {
        Ok(self.get(link)?["downlink"].as_str().ok_or("GOG's answer has no download address")?.to_string())
    }
}

/// The links of the files of a product's installer, the English one if there are several
fn installer<'a>(product: &'a Value, platform: &str) -> Vec<&'a str> {
    let all: Vec<&Value> = product["downloads"]["installers"].as_array().into_iter().flatten().filter(|i| text(i, "os") == platform).collect();
    let chosen = all.iter().find(|i| text(i, "language") == "en").or(all.first());
    chosen.and_then(|i| i["files"].as_array()).into_iter().flatten().map(|f| text(f, "downlink")).filter(|l| !l.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn chooses_an_installer() {
        let product = serde_json::json!({"downloads": {"installers": [
            {"os": "windows", "language": "de", "files": [{"downlink": "de"}]},
            {"os": "windows", "language": "en", "files": [{"downlink": "en0"}, {"downlink": "en1"}]},
            {"os": "linux", "language": "fr", "files": [{"downlink": "fr"}]},
        ]}});
        assert_eq!(super::installer(&product, "windows"), ["en0", "en1"]);
        assert_eq!(super::installer(&product, "linux"), ["fr"]);
        assert!(super::installer(&product, "mac").is_empty() && super::installer(&serde_json::json!({}), "linux").is_empty());
    }

    #[test]
    fn finds_the_code() {
        assert_eq!(super::code("https://embed.gog.com/on_login_success?origin=client&code=aB%2D1"), "aB-1");
        assert_eq!(super::code(" aB-1 "), "aB-1");
    }
}
