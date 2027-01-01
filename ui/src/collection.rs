//! What was written to which drive: carts flashed over a whole card, and carts and runtimes copied to a
//! file system. A drive is known by the UUID of what's on it, so nothing extra is written to it: a file
//! system's own, or a flashed cart's, which is its game's (see `build::image_uuid`).

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::build::image_uuid;
use crate::builds::Builds;
use crate::catalog::norm;
use crate::checksums::Checksums;
use crate::command::lock;
use crate::media::Volume;
use crate::recipes::Recipe;
use crate::verify::{Checked, Verdict};

/// The path of a flashed cart, which isn't a file
pub const FLASHED: &str = "";

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Collection {
    /// By UUID
    #[serde(default)]
    pub media: BTreeMap<String, Medium>,
    /// Everything written, the oldest first
    #[serde(default)]
    pub history: Vec<Event>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Medium {
    /// The file system's label, else the drive's name
    pub name: String,
    pub size: u64,
    /// Whether it's a CD, DVD or Blu-ray disc, burned here
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_disc: bool,
    /// By path from the drive's root
    pub files: BTreeMap<String, Entry>,
}

/// A cart or runtime on a drive
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    /// The recipe's full id; only its id if it can't be told which of several with that id it is, and
    /// empty if none is known
    pub recipe: String,
    pub hash: String,
    /// Whether it was the recipe's tested cart when it was written, as far as known
    pub verified: bool,
    /// The file on the drive with the runtime the game needs
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// When it was written (Unix time), if that was done here
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<Check>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Check {
    pub time: u64,
    pub outcome: Outcome,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Intact,
    Unknown,
    Damaged,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Event {
    pub time: u64,
    /// "flashed", "copied", "burned" or "erased"
    pub action: String,
    /// The drive's UUID and name
    pub uuid: String,
    pub medium: String,
    pub name: String,
    pub recipe: String,
    pub hash: String,
}

impl Event {
    /// Whether it's about this game, from any store and on any drive
    pub fn is_about(&self, entry: &Entry) -> bool {
        let id = |recipe: &str| recipe.split(':').next().unwrap_or_default().to_string();
        if entry.recipe.is_empty() { self.recipe.is_empty() && self.name == entry.name } else { id(&self.recipe) == id(&entry.recipe) }
    }
}

/// How a cart on a drive compares with what its recipe makes now
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Standing {
    Current,
    /// Its recipe isn't known
    Unknown,
    Unverified,
    Outdated,
}

impl Medium {
    pub fn is_flashed(&self) -> bool {
        self.files.contains_key(FLASHED)
    }
}

impl Entry {
    pub fn is_of(&self, recipe: &Recipe) -> bool {
        self.recipe == recipe.full_id() || self.recipe == recipe.id
    }

    pub fn standing(&self, recipes: &[Recipe], checksums: &Checksums) -> Standing {
        let of: Vec<&Recipe> = recipes.iter().filter(|r| self.is_of(r)).collect();
        if of.is_empty() {
            Standing::Unknown
        } else if of.iter().any(|r| r.is_own() || r.hash.as_ref() == Some(&self.hash)) || checksums.is_released(&self.hash) {
            Standing::Current
        } else if !(self.verified || checksums.find(&self.hash, recipes).is_some()) || of.iter().all(|r| r.hash.is_none()) {
            Standing::Unverified
        } else {
            Standing::Outdated
        }
    }
}

/// What was written, for `Collection::add`
pub struct Written<'a> {
    pub path: String,
    pub recipe: Option<&'a Recipe>,
    /// Shown when there's no recipe
    pub name: String,
    pub hash: String,
    pub runtime: Option<String>,
}

impl Collection {
    /// Nothing recorded yet is an empty collection; a file that can't be read is an error, so it's never
    /// replaced by an empty one
    pub fn load(store: &Path) -> Result<Collection, String> {
        match fs::read(store) {
            Ok(data) => serde_json::from_slice(&data).map_err(|e| format!("{} is damaged: {e}", store.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Collection::default()),
            Err(e) => Err(format!("{}: {e}", store.display())),
        }
    }

    /// Changes what's kept in `store`
    pub fn update(store: &Path, change: impl FnOnce(&mut Collection)) -> Result<Collection, String> {
        // jobs and the window both do
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _one = lock(&ONE_AT_A_TIME);
        let mut c = Collection::load(store)?;
        change(&mut c);
        let text = serde_json::to_vec_pretty(&c).map_err(|e| e.to_string())?;
        let part = store.with_extension("part");
        fs::create_dir_all(store.parent().unwrap_or(Path::new(".")))
            .and_then(|_| fs::write(&part, text))
            .and_then(|_| fs::rename(&part, store))
            .map_err(|e| format!("{}: {e}", store.display()))?;
        Ok(c)
    }

    fn log(&mut self, action: &str, uuid: &str, medium: &str, entry: &Entry) {
        self.history.push(Event {
            time: now(), action: action.into(), uuid: uuid.into(), medium: medium.into(), name: entry.name.clone(),
            recipe: entry.recipe.clone(), hash: entry.hash.clone(),
        });
    }

    /// The drives with these UUIDs are being written over
    pub fn erase<'a>(&mut self, uuids: impl Iterator<Item = &'a str>) {
        for uuid in uuids {
            if let Some(m) = self.media.remove(uuid) {
                m.files.values().for_each(|e| self.log("erased", uuid, &m.name, e));
            }
        }
    }

    /// Records a disc that was burned
    pub fn add_disc(&mut self, uuid: &str, name: &str, size: u64, files: Vec<Written>, checksums: &Checksums) {
        self.medium(uuid, name, size).is_disc = true;
        self.add(uuid, name, size, files, checksums);
    }

    pub fn add(&mut self, uuid: &str, name: &str, size: u64, files: Vec<Written>, checksums: &Checksums) {
        let is_disc = self.media.get(uuid).is_some_and(|m| m.is_disc);
        for w in files {
            let entry = Entry {
                name: w.recipe.map_or(w.name, |r| r.name.clone()),
                recipe: w.recipe.map(Recipe::full_id).unwrap_or_default(),
                verified: w.recipe.is_some_and(|r| r.hash.as_ref() == Some(&w.hash)) || checksums.find(&w.hash, &[]).is_some(),
                hash: w.hash, runtime: w.runtime, written: Some(now()), checked: None,
            };
            self.log(if is_disc { "burned" } else if w.path == FLASHED { "flashed" } else { "copied" }, uuid, name, &entry);
            let medium = self.medium(uuid, name, size);
            medium.files.insert(w.path, entry);
        }
    }

    fn medium(&mut self, uuid: &str, name: &str, size: u64) -> &mut Medium {
        let medium = self.media.entry(uuid.into()).or_default();
        (medium.name, medium.size) = (name.into(), size);
        medium
    }

    /// Records what a check of the whole drive found, also what wasn't written here
    pub fn check(&mut self, uuid: &str, name: &str, size: u64, found: &[Checked], recipes: &[Recipe], checksums: &Checksums, builds: &Builds,
                 runtime: impl Fn(&Recipe) -> Option<String>) {
        let mut files = BTreeMap::new();
        for c in found {
            let known = self.media.get(uuid).and_then(|m| m.files.get(&c.path)).cloned();
            let outcome = match c.verdict {
                Verdict::Intact(_) | Verdict::Older(_) => Outcome::Intact,
                Verdict::Unknown(_) => Outcome::Unknown,
                Verdict::Damaged(_) => Outcome::Damaged,
            };
            // what a file that isn't as it was made holds tells nothing: what's known of it stays
            let known = known.filter(|k| outcome != Outcome::Intact || (c.hash.as_ref() == Some(&k.hash) && !k.recipe.is_empty()));
            // and what was only guessed from its id makes way for what its checksum tells
            let known = known.filter(|k| k.written.is_some() || checksums.find(&k.hash, recipes).is_none());
            let Some(mut entry) = known.or_else(|| if outcome == Outcome::Damaged { None } else { identify(c, recipes, checksums, builds) }) else { continue };
            let recipe = recipes.iter().find(|r| entry.is_of(r));
            entry.runtime = recipe.and_then(&runtime);
            entry.checked = Some(Check { time: now(), outcome });
            files.insert(c.path.clone(), entry);
        }
        if !files.is_empty() {
            self.medium(uuid, name, size).files = files;
        } else {
            self.media.remove(uuid);
        }
    }

    /// Where a recipe's carts are
    pub fn of(&self, recipe: &Recipe) -> Vec<(&Medium, &Entry)> {
        self.media.values().flat_map(|m| m.files.values().map(move |e| (m, e))).filter(|(_, e)| e.is_of(recipe)).collect()
    }

    /// The carts on each drive, as (UUID, paths): what was written last is first, a drive by the last of its
    /// carts. Those not written here have no date, so they're at the end, by name. `shown` picks the carts;
    /// a drive with only runtimes is listed with those
    pub fn by_medium(&self, shown: impl Fn(&Medium, &Entry) -> bool) -> Vec<(String, Vec<String>)> {
        let mut all: Vec<_> = self.media.iter().filter_map(|(uuid, m)| {
            let only_runtimes = m.files.keys().all(|p| p.ends_with(".kzr"));
            let mut files: Vec<_> = m.files.iter().filter(|(p, e)| (only_runtimes || !p.ends_with(".kzr")) && shown(m, e)).collect();
            // (without a date it's None, which is less than any)
            files.sort_by_cached_key(|(p, e)| (Reverse(e.written), norm(&e.name), p.to_string()));
            let first = files.first()?.1;
            Some(((Reverse(first.written), norm(&first.name)), uuid.clone(), files.into_iter().map(|(p, _)| p.clone()).collect()))
        }).collect();
        all.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        all.into_iter().map(|(_, uuid, files)| (uuid, files)).collect()
    }
}

/// What a file is that was found on a drive
fn identify(c: &Checked, recipes: &[Recipe], checksums: &Checksums, builds: &Builds) -> Option<Entry> {
    let hash = c.hash.clone()?;
    let entry = |name: &str, recipe: String, verified| Entry {
        name: name.into(), recipe, verified, hash: hash.clone(), runtime: None, written: None, checked: None,
    };
    if let Some(r) = recipes.iter().find(|r| r.hash.as_ref() == Some(&hash)) {
        return Some(entry(&r.name, r.full_id(), true));
    }
    if let Some((found, recipe)) = checksums.find(&hash, recipes) {
        let name = recipe.map_or(found.recipe.split(':').next().unwrap_or_default(), |r| &r.name);
        return Some(entry(name, found.recipe.clone(), true));
    }
    if let Some(r) = builds.recipe_of(&hash).and_then(|id| recipes.iter().find(|r| r.full_id() == id)) {
        return Some(entry(&r.name, r.full_id(), false));
    }
    let same_id: Vec<&Recipe> = recipes.iter().filter(|r| c.uuid.as_ref().is_some_and(|u| *u == image_uuid(&r.id))).collect();
    Some(match same_id[..] {
        // without the older checksums, it's most likely the recipe's tested cart from before the recipe changed
        [r] => entry(&r.name, r.full_id(), checksums.is_empty()),
        [r, ..] => entry(&r.name, r.id.clone(), checksums.is_empty()),
        [] => entry(if c.path == FLASHED { "Unknown cart" } else { c.path.rsplit('/').next().unwrap_or(&c.path) }, String::new(), false),
    })
}

/// What a drive with this volume is called
pub fn volume_name(volume: &Volume, drive: &str) -> String {
    if volume.label.is_empty() || volume.is_cart() { drive.into() } else { volume.label.clone() }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The time, where the user is: 2026-12-26 19:31
pub fn date(time: u64) -> String {
    #[cfg(unix)]
    {
        let time = time as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
            return format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min);
        }
    }
    utc_date(time)
}

pub fn utc_date(time: u64) -> String {
    // days since 0000-03-01, in eras of 400 years: February's last day is then the year's
    let days = time / 86400 + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    format!("{:04}-{m:02}-{d:02} {:02}:{:02}", era * 400 + year + u64::from(m <= 2), time / 3600 % 24, time / 60 % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipes(hash: &str) -> Vec<Recipe> {
        crate::recipes::parse(&format!("
- {{name: A, id: a, provider: gog, platform: windows, runtime: windows, xxh3sum: {hash}}}
- {{name: B, id: b, provider: gog, platform: linux, xxh3sum: bbbbb00000000000}}
- {{name: B, id: b, provider: itch, platform: linux, xxh3sum: ccccc00000000000}}
- {{name: N, id: n, provider: gog, platform: linux}}
")).unwrap()
    }

    fn none() -> Checksums {
        Checksums::default()
    }

    fn written<'a>(path: &str, recipe: &'a Recipe, hash: &str) -> Written<'a> {
        Written { path: path.into(), recipe: Some(recipe), name: String::new(), hash: hash.into(), runtime: None }
    }

    fn found(path: &str, id: &str, hash: &str, verdict: Verdict) -> Checked {
        Checked { path: path.into(), uuid: Some(image_uuid(id)), hash: Some(hash.into()), verdict }
    }

    #[test]
    fn tells_outdated_carts() {
        let old = recipes("aaaaa00000000000");
        let mut c = Collection::default();
        c.add("1", "Card", 1, vec![written(FLASHED, &old[0], "aaaaa00000000000")], &none());
        c.add("2", "Card", 1, vec![written(FLASHED, &old[3], "ddddd00000000000")], &none());
        let standing = |r: &[Recipe], uuid: &str| c.media[uuid].files[FLASHED].standing(r, &none());
        assert_eq!((standing(&old, "1"), standing(&old, "2")), (Standing::Current, Standing::Unverified));
        assert_eq!(standing(&recipes("aaaaa11111111111"), "1"), Standing::Outdated);
        assert_eq!(standing(&[], "1"), Standing::Unknown);
        assert_eq!((c.of(&old[0]).len(), c.of(&old[1]).len()), (1, 0));
        assert!(c.media["1"].is_flashed());

        let about = |uuid: &str| c.history.iter().filter(|e| e.is_about(&c.media[uuid].files[FLASHED])).map(|e| e.uuid.as_str()).collect::<Vec<_>>();
        assert_eq!((about("1"), about("2")), (vec!["1"], vec!["2"]));

        // another game over the same card
        c.erase(["1", "other"].into_iter());
        assert!(!c.media.contains_key("1"));
        c.add_disc("3", "DVD-R", 1, vec![written("a.kzp", &old[0], "aaaaa00000000000")], &none());
        assert!(c.media["3"].is_disc && !c.media["2"].is_disc);
        assert_eq!(c.history.iter().map(|e| e.action.as_str()).collect::<Vec<_>>(), ["flashed", "flashed", "erased", "burned"]);
    }

    #[test]
    fn groups_by_drive() {
        let r = recipes("aaaaa00000000000");
        let mut c = Collection::default();
        c.add("1", "One", 1, vec![written("n.kzp", &r[3], "x"), written("b.kzp", &r[1], "x"), written("w.kzr", &r[0], "x")], &none());
        c.add("2", "Two", 1, vec![written(FLASHED, &r[0], "x")], &none());
        c.add("3", "Three", 1, vec![written("w.kzr", &r[3], "x")], &none());
        // written at the same time: by name
        c.media.values_mut().flat_map(|m| m.files.values_mut()).for_each(|e| e.written = Some(1));
        let list = |c: &Collection, shown: fn(&Medium, &Entry) -> bool| {
            c.by_medium(shown).into_iter().map(|(u, f)| format!("{u}:{}", f.join(","))).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(list(&c, |_, _| true), "2: 1:b.kzp,n.kzp 3:w.kzr");
        assert_eq!(list(&c, |m, e| m.name == "One" && e.name == "N"), "1:n.kzp");

        // the last written first, and what wasn't written here at the end. (the runtime's date doesn't count)
        let mut set = |uuid: &str, path: &str, time| c.media.get_mut(uuid).unwrap().files.get_mut(path).unwrap().written = time;
        set("1", "b.kzp", Some(10));
        set("1", "n.kzp", Some(30));
        set("1", "w.kzr", Some(90));
        set("2", FLASHED, None);
        set("3", "w.kzr", Some(40));
        assert_eq!(list(&c, |_, _| true), "3:w.kzr 1:n.kzp,b.kzp 2:");
        assert_eq!(list(&c, |_, e| e.name != "N"), "1:b.kzp 2:");
    }

    #[test]
    fn records_checks() {
        let r = recipes("aaaaa00000000000");
        let ok = || Verdict::Intact(String::new());
        let mut c = Collection::default();
        let check = |c: &mut Collection, found: &[Checked]| {
            c.check("1", "Card", 1, found, &r, &none(), &Builds::default(), |r| r.runtime.as_ref().map(|n| format!("{n}-3.0.kzr")));
        };
        check(&mut c, &[
            found("a.kzp", "a", "aaaaa00000000000", ok()), found("b.kzp", "b", "ccccc00000000000", ok()),
            found("old.kzp", "b", "fffff00000000000", ok()), found("x.kzp", "x", "eeeee00000000000", ok()),
            found("bad.kzp", "a", "0000000000000000", Verdict::Damaged(String::new())),
        ]);
        let files = &c.media["1"].files;
        assert_eq!(files.iter().map(|(p, e)| (p.as_str(), e.recipe.as_str(), e.standing(&r, &none()))).collect::<Vec<_>>(), [
            ("a.kzp", "a:gog:windows", Standing::Current), ("b.kzp", "b:itch:linux", Standing::Current),
            ("old.kzp", "b", Standing::Outdated), ("x.kzp", "", Standing::Unknown),
        ]);
        assert_eq!(files["a.kzp"].runtime.as_deref(), Some("windows-3.0.kzr"));
        assert_eq!(files["x.kzp"].name, "x.kzp");
        assert_eq!((c.of(&r[1]).len(), c.of(&r[2]).len()), (1, 2));

        // files that are gone are forgotten, and damaged ones keep what's known of them
        check(&mut c, &[found("a.kzp", "a", "0000000000000000", Verdict::Damaged(String::new()))]);
        let m = &c.media["1"];
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.files["a.kzp"].hash, "aaaaa00000000000");
        assert_eq!(m.files["a.kzp"].checked.as_ref().unwrap().outcome, Outcome::Damaged);
    }

    #[test]
    fn knows_older_checksums() {
        let r = recipes("aaaaa00000000000");
        let all = Checksums::parse("a0000000000000aa a:gog:windows 2026-06-10\nc0000000000000cc b:itch:linux 2026-06-11\n\
            d0000000000000dd gone:gog:linux 2026-06-12\ne0000000000000ee a:gog:windows 2026-06-13 released\n");
        let found = [("a.kzp", "a", "a0000000000000aa"), ("b.kzp", "b", "c0000000000000cc"), ("gone.kzp", "gone", "d0000000000000dd"),
            ("other.kzp", "b", "fffff00000000000"), ("rel.kzp", "a", "e0000000000000ee")].map(|(p, id, h)| found(p, id, h, Verdict::Intact(String::new())));
        let mut c = Collection::default();
        // recorded before the older checksums were known: the store was a guess
        c.check("1", "Card", 1, &found, &r, &none(), &Builds::default(), |_| None);
        assert_eq!(c.media["1"].files["b.kzp"].recipe, "b");
        c.check("1", "Card", 1, &found, &r, &all, &Builds::default(), |_| None);
        // what isn't in the list is no older version
        c.media.get_mut("1").unwrap().files.remove("other.kzp");
        c.check("1", "Card", 1, &found, &r, &all, &Builds::default(), |_| None);
        assert_eq!(c.media["1"].files.iter().map(|(p, e)| (p.as_str(), e.recipe.as_str(), e.standing(&r, &all))).collect::<Vec<_>>(), [
            ("a.kzp", "a:gog:windows", Standing::Outdated), ("b.kzp", "b:itch:linux", Standing::Outdated),
            ("gone.kzp", "gone:gog:linux", Standing::Unknown), ("other.kzp", "b", Standing::Unverified),
            ("rel.kzp", "a:gog:windows", Standing::Current),
        ]);

        // an older package that was copied here
        c.add("2", "Card", 1, vec![written("a.kzp", &r[0], "a0000000000000aa")], &all);
        assert!(c.media["2"].files["a.kzp"].verified);
    }

    #[test]
    fn never_replaces_a_damaged_record() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-collection", std::process::id()));
        let store = dir.join("state/media.json");
        assert_eq!(Collection::load(&store), Ok(Collection::default()));
        let r = recipes("aaaaa00000000000");
        let saved = Collection::update(&store, |c| c.add("1", "Card", 1, vec![written("a.kzp", &r[0], "x")], &none())).unwrap();
        assert_eq!(Collection::load(&store), Ok(saved));
        fs::write(&store, "{").unwrap();
        assert!(Collection::update(&store, |_| {}).is_err());
        assert_eq!(fs::read_to_string(&store).unwrap(), "{");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dates() {
        assert_eq!((utc_date(0), utc_date(951_782_400), utc_date(1_798_331_909)), ("1970-01-01 00:00".into(), "2000-02-29 00:00".into(), "2026-12-27 00:38".into()));
    }
}
