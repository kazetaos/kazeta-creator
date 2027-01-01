//! The checksums recipes have had (`checksums.txt`, kept by packaging/update-checksums.py), which tell that
//! an older cart is still as it was made.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::recipes::{Recipe, checksum_files};

pub const FILE: &str = "checksums.txt";

#[derive(Clone, Debug, PartialEq)]
pub struct Published {
    /// The recipe's full id, which there may be no recipe with anymore
    pub recipe: String,
    /// The day the recipe got it
    pub since: String,
    pub mark: Mark,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    None,
    /// A released runtime that differs from what its recipe makes, and isn't outdated
    Released,
    /// It has a known problem
    Withdrawn(String),
}

/// By checksum: recipes can share one
#[derive(Clone, Debug, Default)]
pub struct Checksums(BTreeMap<String, Vec<Published>>);

impl Checksums {
    /// Without the file there are none: older carts then can't be told from unknown ones
    pub fn load(creator: &Path) -> Checksums {
        checksum_files(creator).iter().filter_map(|f| fs::read_to_string(f).ok())
            .map(|t| Checksums::parse(&t)).find(|c| !c.is_empty()).unwrap_or_default()
    }

    /// Lines and marks this version doesn't know are ignored
    pub fn parse(text: &str) -> Checksums {
        let mut all: BTreeMap<String, Vec<Published>> = BTreeMap::new();
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let mut words = line.split_whitespace();
            let (Some(hash), Some(recipe), Some(since)) = (words.next(), words.next(), words.next()) else { continue };
            if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let mark = match words.next() {
                Some("released") => Mark::Released,
                Some("withdrawn") => Mark::Withdrawn(words.collect::<Vec<_>>().join(" ")),
                _ => Mark::None,
            };
            all.entry(hash.into()).or_default().push(Published { recipe: recipe.into(), since: since.into(), mark });
        }
        Checksums(all)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What had this hash, and its recipe if there still is one
    pub fn find<'a>(&self, hash: &str, recipes: &'a [Recipe]) -> Option<(&Published, Option<&'a Recipe>)> {
        let all = self.0.get(hash)?;
        all.iter().find_map(|p| Some((p, Some(recipes.iter().find(|r| r.full_id() == p.recipe)?))))
            .or_else(|| Some((all.first()?, None)))
    }

    pub fn is_released(&self, hash: &str) -> bool {
        self.0.get(hash).is_some_and(|all| all.iter().any(|p| p.mark == Mark::Released))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_checksums() {
        let c = Checksums::parse("# a comment\n\nnot a line\naaaaa00000000000  gone:gog:linux  2026-06-10\n\
            aaaaa00000000000  a:gog:linux  2026-06-11  withdrawn no  sound\nbbbbb00000000000 w-1.0 2026-06-12 released\n\
            ccccc00000000000 a:gog:linux 2026-06-13 later-mark\n");
        let recipes = crate::recipes::parse("- {name: A, id: a, provider: gog, platform: linux}").unwrap();
        let (found, recipe) = c.find("aaaaa00000000000", &recipes).unwrap();
        assert_eq!((found.recipe.as_str(), &found.mark), ("a:gog:linux", &Mark::Withdrawn("no sound".into())));
        assert_eq!(recipe.unwrap().id, "a");
        assert!(matches!(c.find("aaaaa00000000000", &[]), Some((p, None)) if p.recipe == "gone:gog:linux"));
        assert!(c.is_released("bbbbb00000000000") && !c.is_released("aaaaa00000000000"));
        assert_eq!(c.find("ccccc00000000000", &recipes).unwrap().0.mark, Mark::None);
        assert!(c.find("ddddd00000000000", &recipes).is_none());
        assert!(Checksums::parse("<html>\n<p>not found here</p>\n").is_empty());
    }

    #[test]
    fn knows_the_released_runtime() {
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(FILE)).unwrap();
        assert!(Checksums::parse(&text).is_released("0019c1c9a7a7cb10"));
    }
}
