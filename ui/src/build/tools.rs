//! The programs recipes need, so a missing one is found before a build starts instead of in the middle.

use crate::recipes::{Recipe, Source};

/// (program, the package that usually has it)
const TOOLS: [(&str, &str); 14] = [
    ("mkfs.erofs", "erofs-utils"),
    ("magick", "ImageMagick 7"),
    ("innoextract", "innoextract"),
    ("7z", "7zip"),
    ("unzip", "unzip"),
    ("cabextract", "cabextract"),
    ("tar", "tar"),
    ("xz", "xz"),
    ("zstd", "zstd"),
    ("bzip2", "bzip2"),
    ("gzip", "gzip"),
    ("python3", "python3"),
    ("bash", "bash"),
    ("pkexec", "polkit"),
];

/// How a source is unpacked: as its `type` says, else by its path or address
pub fn kind<'a>(source: &'a Source, path: &str, is_dir: bool) -> &'a str {
    let ends = |e: &str| path.ends_with(e);
    match source.kind.as_deref() {
        Some(kind) => kind,
        None if ends(".tar") || path.contains(".tar.") => "tar",
        None if ends(".zip") || ends(".sh") || ends("-bin") => "zip",
        None if ends(".7z") => "7z",
        None if ends(".msi") => "msi",
        None if ends(".exe") => "inno",
        None if ends(".ico") => "icon",
        None if is_dir => "dir",
        None => "plain",
    }
}

/// The programs making a recipe takes, of those in `TOOLS`
fn needed(recipe: &Recipe) -> Vec<&'static str> {
    let mut names = vec!["mkfs.erofs"];
    if recipe.extends.is_some() && !recipe.personal {
        names.push("pkexec");
    }
    for source in recipe.sources.iter().filter(|s| s.process != Some(false)) {
        let uri = source.uri.as_deref().unwrap_or_default();
        match kind(source, uri, false) {
            "tar" => {
                names.push("tar");
                let packers = [(".gz", "gzip"), (".xz", "xz"), (".bz2", "bzip2"), (".zst", "zstd")];
                names.extend(packers.iter().filter(|p| uri.ends_with(p.0)).map(|p| p.1));
            }
            "zip" => names.push("unzip"),
            "7z" | "msi" => names.push("7z"),
            "inno" => names.push("innoextract"),
            "icon" => names.push("magick"),
            "blizzard-install" | "bnupdate" => names.push("python3"),
            _ => {}
        }
    }
    if !recipe.post.is_empty() {
        names.push("bash");
    }
    for line in recipe.post.iter().flat_map(|p| p.lines()).filter(|l| !l.trim_start().starts_with('#')) {
        let words: Vec<&str> = line.split(|c: char| !(c.is_alphanumeric() || "._-/".contains(c))).collect();
        names.extend(TOOLS.iter().map(|t| t.0).filter(|t| words.contains(t)));
    }
    names
}

pub fn is_installed(program: &str) -> bool {
    if program == "pkexec" && crate::host::in_flatpak() {
        return true; // the system's, which tells itself if it's missing
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|d| d.join(format!("{program}{}", std::env::consts::EXE_SUFFIX)).is_file())
}

/// Those of all recipes that aren't installed
pub fn missing() -> Vec<&'static str> {
    TOOLS.iter().map(|t| t.0).filter(|t| !is_installed(t)).collect()
}

pub fn check(recipe: &Recipe) -> Result<(), String> {
    let needed = needed(recipe);
    let missing: Vec<String> = TOOLS.iter().filter(|(t, _)| needed.contains(t) && !is_installed(t))
        .map(|(t, package)| if t == package { t.to_string() } else { format!("{t} (package {package})") }).collect();
    if missing.is_empty() { Ok(()) } else {
        Err(format!("building this needs programs that aren't installed: {}", missing.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_recipes_need() {
        let db = crate::recipes::parse("
- name: A
  id: a
  sources:
   - {uri: 'https://x/a.ico', include: 1, destination: i.png}
   - {uri: 'https://x/a.tar.zst'}
   - {uri: 'file://setup.exe'}
   - {uri: 'file://setup-1.bin', process: false}
   - {uri: 'steam://A.zip Game'}
- name: B
  id: b
  extends: a
  post: |
    # not magick
    for f in *.cab; do cabextract $f; done
  sources: [{uri: 'https://x/a', type: 7z}, {type: inline, content: unzip, destination: x}]
").unwrap();
        assert_eq!(needed(&db[0]), ["mkfs.erofs", "magick", "tar", "zstd", "innoextract"]);
        assert_eq!(needed(&db[1]), ["mkfs.erofs", "pkexec", "7z", "bash", "cabextract"]);
    }
}
