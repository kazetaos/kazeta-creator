//! The files in installers and archives, without unpacking them, to see what a recipe can use. Paths are those
//! a build unpacks them to.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;

use crate::build::tools;
use crate::command::run_quietly;
use crate::contents::{Entry, Kind, tree};
use crate::recipes::Source;

/// Paths with their sizes; a directory's isn't used
type Listed = Vec<(String, u64, Kind)>;

/// How a build unpacks a file, going by its name, if what's in it can be listed
fn kind(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    let source = Source::default();
    let kind = tools::kind(&source, name, false);
    ["inno", "zip", "tar", "7z"].into_iter().find(|k| *k == kind)
}

pub fn can_list(path: &Path) -> bool {
    kind(path).is_some()
}

/// Whether a file is an installer rather than an archive. GOG's for Linux are both
pub fn is_installer(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "exe" || e == "sh")
}

pub fn read(path: &Path) -> Result<Vec<Entry>, String> {
    let listed = match kind(path) {
        Some("inno") => {
            let mut command = Command::new("innoextract");
            command.args(["--list", "--list-sizes", "--silent", "--color=0", "--progress=0", "--"]).arg(path);
            run(command).map(|out| inno(&out))
        }
        Some("zip") => zip(path),
        Some("tar") => {
            let mut command = Command::new("tar");
            command.args(["--numeric-owner", "--quoting-style=literal", "--full-time", "-tvf"]).arg(path);
            run(command).map(|out| tar(&out))
        }
        Some("7z") => {
            let mut command = Command::new("7z");
            command.args(["l", "-slt", "-ba", "--"]).arg(path);
            run(command).map(|out| seven_zip(&out))
        }
        _ => Err("not an installer or archive that can be listed".into()),
    };
    listed.map(tree).map_err(|e| format!("{}: {e}", path.display()))
}

fn run(command: Command) -> Result<String, String> {
    let (ok, out, messages) = run_quietly(command)?;
    if ok { Ok(out) } else { Err(messages.lines().chain(out.lines()).find(|l| !l.trim().is_empty()).unwrap_or("it can't be read").trim().into()) }
}

/// Lines such as `1540 app/license.txt`
fn inno(out: &str) -> Listed {
    out.lines().filter_map(|l| {
        let (size, path) = l.split_once(' ')?;
        Some((path.into(), size.parse().ok()?, Kind::File))
    }).collect()
}

/// Lines such as `-rwxr-xr-x 0/0  1364 2022-08-20 01:05:59 game/start`, links with ` -> target`
fn tar(out: &str) -> Listed {
    out.lines().filter_map(|l| {
        let mut rest = l;
        let mut fields = [""; 5];
        for field in &mut fields {
            (*field, rest) = rest.trim_start().split_once(' ')?;
        }
        let size = fields[2].parse().unwrap_or(0);
        Some(match l.as_bytes()[0] {
            b'd' => (rest.into(), 0, Kind::Directory(0)),
            b'l' => rest.split_once(" -> ").map(|(path, to)| (path.into(), 0, Kind::Link(to.into())))?,
            b'h' => rest.split_once(" link to ").map(|(path, to)| (path.into(), 0, Kind::Link(to.into())))?,
            b'-' => (rest.into(), size, Kind::File),
            _ => (rest.into(), 0, Kind::Other),
        })
    }).collect()
}

/// A block of `Name = value` lines for each file
fn seven_zip(out: &str) -> Listed {
    let out = out.replace('\r', "");
    out.split("\n\n").filter_map(|block| {
        let value = |name: &str| block.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(" = "));
        let is_directory = value("Folder") == Some("+") || value("Attributes").is_some_and(|a| a.starts_with('D'));
        let size = value("Size").and_then(|s| s.parse().ok()).unwrap_or(0);
        Some((value("Path")?.into(), size, if is_directory { Kind::Directory(0) } else { Kind::File }))
    }).collect()
}

/// Also GOG's installers for Linux, which are a script with a zip file after it
fn zip(path: &Path) -> Result<Listed, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    (0..zip.len()).map(|i| {
        let (name, size, is_directory, is_link) = {
            let f = zip.by_index_raw(i).map_err(|e| e.to_string())?;
            (String::from_utf8_lossy(f.name_raw()).replace('\\', "/"), f.size(), f.is_dir(), f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000))
        };
        let kind = if is_directory || name.ends_with('/') {
            Kind::Directory(0)
        } else if is_link {
            let mut target = Vec::new();
            let _ = zip.by_index(i).map(|f| f.take(4096).read_to_end(&mut target));
            Kind::Link(String::from_utf8_lossy(&target).into())
        } else {
            Kind::File
        };
        Ok((name, if kind == Kind::File { size } else { 0 }, kind))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn lines(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| format!("{} {}", e.path, e.size)).collect()
    }

    #[test]
    fn reads_listings() {
        assert_eq!(lines(&tree(inno("4286 tmp/a.ico\n1540 app/My Game.exe\n7 app/My Game.exe\nWarning: x\n"))),
            ["app 7", "app/My Game.exe 7", "tmp 4286", "tmp/a.ico 4286"]);
        let listed = tree(tar("drwxr-xr-x 0/0               0 2025-09-02 11:13:55 ./a/\n-rwxr-xr-x 0/0      1364 2022-08-20 01:05:59 ./a/ b c\n\
            lrwxrwxrwx 0/0 0 2022-08-20 01:05:59 a/l -> x y\n"));
        assert_eq!(lines(&listed), ["a 1364", "a/ b c 1364", "a/l 0"]);
        assert_eq!(listed[2].kind, Kind::Link("x y".into()));
        assert_eq!(lines(&tree(seven_zip("Path = d\nSize = 0\nAttributes = D\n\nPath = d/f\nSize = 5\nPacked Size = 3\nAttributes = A\n\nPath = e\nFolder = +\n"))),
            ["d 5", "d/f 5", "e 0"]);
    }

    #[test]
    fn lists_zip_files() {
        let dir = std::env::temp_dir().join(format!("kazeta-creator-ui-{}-archives", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("game.sh");
        let mut zip = ::zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = ::zip::write::SimpleFileOptions::default();
        zip.add_directory("data/empty", options).unwrap();
        zip.start_file("data/start.sh", options).unwrap();
        zip.write_all(b"hello").unwrap();
        zip.add_symlink("data/link", "start.sh", options).unwrap();
        fs::write(&path, [&b"#!/bin/sh\nexit\n"[..], &zip.finish().unwrap().into_inner()].concat()).unwrap();
        let entries = read(&path).unwrap();
        assert_eq!(lines(&entries), ["data 5", "data/empty 0", "data/link 0", "data/start.sh 5"]);
        assert_eq!(entries[2].kind, Kind::Link("start.sh".into()));

        fs::write(&path, "no archive").unwrap();
        assert!(read(&path).unwrap_err().contains("game.sh: "));
        assert!(can_list(Path::new("setup_game_(64bit).exe")) && can_list(Path::new("a.tar.zst")) && !can_list(Path::new("setup-1.bin")) && !can_list(Path::new("a.ico")));
        fs::remove_dir_all(dir).unwrap();
    }
}
