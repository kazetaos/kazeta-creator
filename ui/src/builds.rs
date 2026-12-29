//! Carts and runtimes made here that aren't verified: their hash differs from the recipe's, or the
//! recipe has none. A cart's file name only has the start of its hash and not which store's recipe
//! it was made with, so both are kept in a file of the UI's own.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::recipes::Recipe;

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Build {
    recipe: String,
    hash: String,
    /// When the file was modified: another one of the same name isn't this build
    modified: u64,
}

/// By the file's path
#[derive(Serialize, Deserialize, Default)]
pub struct Builds(BTreeMap<PathBuf, Build>);

#[derive(Clone, Debug, PartialEq)]
pub struct Unverified {
    pub file: PathBuf,
    /// Unknown for carts made without the UI
    pub hash: Option<String>,
}

impl Unverified {
    /// The hash as far as it's known
    pub fn hash_text(&self) -> String {
        self.hash.clone().unwrap_or_else(|| {
            let stem = self.file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            format!("{}…", stem.rsplit('_').next().unwrap_or_default())
        })
    }
}

fn modified(path: &Path) -> Option<u64> {
    let time = fs::metadata(path).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    path.is_file().then(|| time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64))
}

/// Records what was made. `hash` is None for a verified file, which needs no record
pub fn record(store: &Path, recipe: &Recipe, file: &Path, hash: Option<&str>) -> Result<(), String> {
    let mut builds = Builds::load(store);
    builds.0.retain(|p, b| modified(p) == Some(b.modified));
    builds.0.remove(file);
    if let (Some(hash), Some(modified)) = (hash, modified(file)) {
        builds.0.insert(file.into(), Build { recipe: recipe.full_id(), hash: hash.into(), modified });
    }
    let text = serde_json::to_vec_pretty(&builds).map_err(|e| e.to_string())?;
    let part = store.with_extension("part");
    fs::create_dir_all(store.parent().unwrap_or(Path::new(".")))
        .and_then(|_| fs::write(&part, text))
        .and_then(|_| fs::rename(&part, store))
        .map_err(|e| format!("{}: {e}", store.display()))
}

impl Builds {
    pub fn load(store: &Path) -> Builds {
        fs::read(store).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// The recipe an unverified file with this hash was made with
    pub fn recipe_of(&self, hash: &str) -> Option<&str> {
        self.0.values().find(|b| b.hash == hash).map(|b| b.recipe.as_str())
    }

    /// The newest unverified file of each recipe, in the recipes' order
    pub fn unverified(&self, dirs: &[&Path], recipes: &[Recipe]) -> Vec<Option<Unverified>> {
        let mut found: Vec<Option<(u64, Unverified)>> = vec![None; recipes.len()];
        for (r, time, file) in self.all_unverified(dirs, recipes) {
            if found[r].as_ref().is_none_or(|(t, _)| *t < time) {
                found[r] = Some((time, file));
            }
        }
        found.into_iter().map(|f| f.map(|(_, u)| u)).collect()
    }

    /// Each recipe's unverified carts besides those shown, the newest first. A cart in two directories is
    /// listed once
    pub fn others(&self, dirs: &[&Path], recipes: &[Recipe], shown: &[Vec<&Path>]) -> Vec<Vec<PathBuf>> {
        let mut found: Vec<Vec<PathBuf>> = vec![Vec::new(); recipes.len()];
        let mut all = self.all_unverified(dirs, recipes);
        all.sort_by_key(|(_, time, _)| std::cmp::Reverse(*time));
        for (r, _, cart) in all.into_iter().filter(|(r, ..)| !recipes[*r].is_runtime) {
            let name = cart.file.file_name();
            if !shown[r].iter().any(|s| s.file_name() == name) && !found[r].iter().any(|f| f.file_name() == name) {
                found[r].push(cart.file);
            }
        }
        found
    }

    /// Every cart made with these recipes (their indexes), older ones too
    pub fn carts_of(&self, dirs: &[&Path], recipes: &[Recipe], of: &[usize]) -> Vec<PathBuf> {
        let mut carts: Vec<PathBuf> = self.all_unverified(dirs, recipes).into_iter()
            .filter(|(r, ..)| of.contains(r) && !recipes[*r].is_runtime).map(|(_, _, u)| u.file).collect();
        // the tested ones, unless another recipe makes the same
        for r in of.iter().map(|r| &recipes[*r]).filter(|r| !r.is_runtime) {
            let Some(name) = r.output_name() else { continue };
            if (0..recipes.len()).any(|o| !of.contains(&o) && recipes[o].output_name().as_ref() == Some(&name)) {
                continue;
            }
            carts.extend(dirs.iter().map(|d| d.join(&name)).filter(|p| p.is_file()));
        }
        carts.sort();
        carts.dedup();
        carts
    }

    /// The unverified files with the recipe each was made with and when
    fn all_unverified(&self, dirs: &[&Path], recipes: &[Recipe]) -> Vec<(usize, u64, Unverified)> {
        let mut by_id: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, r) in recipes.iter().enumerate() {
            by_id.entry(&r.id).or_default().push(i);
        }
        let mut found = Vec::new();
        for path in dirs.iter().flat_map(fs::read_dir).flatten().flatten().map(|e| e.path()) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let id = name.strip_suffix(".kzr")
                .or_else(|| name.strip_suffix(".kzp").and_then(|s| s.rsplit_once('_')).filter(|(_, h)| is_hash_start(h)).map(|(id, _)| id));
            let Some(same_id) = id.and_then(|id| by_id.get(id)) else { continue };
            let Some(time) = modified(&path) else { continue };
            let build = self.0.get(&path).filter(|b| b.modified == time);
            let recipe = match build {
                Some(b) => same_id.iter().copied().find(|r| recipes[*r].full_id() == b.recipe && recipes[*r].hash.as_ref() != Some(&b.hash)),
                // the name tells enough if it's no recipe's tested cart and there's only one recipe it can be of
                None if name.ends_with(".kzp") && same_id.len() == 1 && recipes[same_id[0]].output_name().as_deref() != Some(name) => Some(same_id[0]),
                None => None,
            };
            if let Some(r) = recipe {
                let hash = build.map(|b| b.hash.clone());
                found.push((r, time, Unverified { file: path, hash }));
            }
        }
        found
    }
}

/// The start of the hash that a cart's file name (`<id>_<hash>.kzp`) has
pub fn hash_in_name(name: &str) -> Option<&str> {
    name.strip_suffix(".kzp")?.rsplit_once('_').map(|(_, h)| h).filter(|h| is_hash_start(h))
}

fn is_hash_start(text: &str) -> bool {
    text.len() == 5 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_all_carts_of_a_recipe() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-carts-of", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let store = dir.join("state/builds.json");
        let recipes = crate::recipes::parse("
- {name: A, id: a, provider: gog, platform: linux, xxh3sum: aaaaa00000000000}
- {name: A, id: a, provider: itch, platform: linux, xxh3sum: aaaaa00000000000}
- {name: B, id: b, provider: gog, platform: linux, xxh3sum: bbbbb00000000000}
").unwrap();
        for f in ["a_aaaaa.kzp", "a_11111.kzp", "a_22222.kzp", "a_33333.kzp", "b_bbbbb.kzp", "b_12345.kzp", "b_54321.kzp"] {
            fs::write(dir.join(f), "x").unwrap();
        }
        record(&store, &recipes[0], &dir.join("a_11111.kzp"), Some("1111100000000000")).unwrap();
        record(&store, &recipes[1], &dir.join("a_22222.kzp"), Some("2222200000000000")).unwrap();
        let of = |of: &[usize]| -> Vec<String> {
            Builds::load(&store).carts_of(&[&dir], &recipes, of).iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_string()).collect()
        };
        // not the tested cart of both recipes, nor one either could have made
        assert_eq!(of(&[1]), ["a_22222.kzp"]);
        assert_eq!(of(&[0, 1]), ["a_11111.kzp", "a_22222.kzp", "a_aaaaa.kzp"]);
        assert_eq!(of(&[2]), ["b_12345.kzp", "b_54321.kzp", "b_bbbbb.kzp"]);
        // the ones that aren't shown: older than the tested cart or than another one
        let others = |shown: &[&str]| -> Vec<String> {
            let shown: Vec<PathBuf> = shown.iter().map(|f| dir.join(f)).collect();
            let shown = [vec![], vec![], shown.iter().map(PathBuf::as_path).collect()];
            let copies = dir.join("copies");
            fs::create_dir_all(&copies).unwrap();
            fs::write(copies.join("b_12345.kzp"), "x").unwrap();
            Builds::load(&store).others(&[&dir, &copies], &recipes, &shown)[2].iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_string()).collect()
        };
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000);
        fs::File::options().write(true).open(dir.join("b_54321.kzp")).unwrap().set_modified(old).unwrap();
        assert_eq!(others(&["b_bbbbb.kzp"]), ["b_12345.kzp", "b_54321.kzp"]);
        assert_eq!(others(&["b_bbbbb.kzp", "b_12345.kzp"]), ["b_54321.kzp"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_unverified_carts() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-builds", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let store = dir.join("state/builds.json");
        let recipes = crate::recipes::parse("
- {name: A, id: a, provider: gog, platform: linux, xxh3sum: aaaaa00000000000}
- {name: B, id: b, provider: gog, platform: linux}
- {name: C, id: c, provider: gog, platform: linux, xxh3sum: ccccc00000000000}
- {name: C, id: c, provider: itch, platform: linux, xxh3sum: ddddd00000000000}
- {name: R, id: r, kind: runtime, xxh3sum: eeeee00000000000}
").unwrap();
        for f in ["a_aaaaa.kzp", "b_12345.kzp", "c_fffff.kzp", "a_notes.kzp", "r.kzr"] {
            fs::write(dir.join(f), "x").unwrap();
        }
        let files = || -> Vec<Option<(String, String)>> {
            Builds::load(&store).unverified(&[&dir], &recipes).into_iter()
                .map(|u| u.map(|u| (u.file.file_name().unwrap().to_str().unwrap().to_string(), u.hash_text()))).collect()
        };
        let some = |f: &str, h: &str| Some((f.to_string(), h.to_string()));
        // without a record: only what the name tells, and nothing when two recipes could have made it
        assert_eq!(files(), [None, some("b_12345.kzp", "12345…"), None, None, None]);

        record(&store, &recipes[3], &dir.join("c_fffff.kzp"), Some("fffff11111111111")).unwrap();
        record(&store, &recipes[4], &dir.join("r.kzr"), Some("9999911111111111")).unwrap();
        assert_eq!(files(), [None, some("b_12345.kzp", "12345…"), None, some("c_fffff.kzp", "fffff11111111111"), some("r.kzr", "9999911111111111")]);

        // made again, and verified this time
        record(&store, &recipes[4], &dir.join("r.kzr"), None).unwrap();
        assert_eq!(files()[4], None);
        fs::remove_file(dir.join("c_fffff.kzp")).unwrap();
        assert_eq!(files()[3], None);
        fs::remove_dir_all(dir).unwrap();
    }
}
