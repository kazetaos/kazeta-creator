//! MSI packages, installed from their tables instead of with msiexec (which would run in Wine and write
//! the build machine's hardware into the registry). Files go to the prefix, registry values to a
//! registry layer of the cart (see the windows-3.0 runtime), directories added to PATH to the cart's
//! WINEPATH (Wine adds it to PATH; the registry's PATH stays the runtime's). Anything else a package
//! would do (custom actions that run code, COM registration, services, ...) stops the build, unless the
//! recipe names the component or action in `skip`.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{glob, run_checked};
use crate::recipes::{Pairs, Source};

/// The standard folders, as in a 64-bit Wine prefix; 32-bit packages get the (x86) and syswow64 ones
const FOLDERS: [(&str, &str); 21] = [
    ("TARGETDIR", ""), ("WindowsVolume", ""), ("ROOTDRIVE", ""),
    ("ProgramFilesFolder", "Program Files (x86)"), ("ProgramFiles64Folder", "Program Files"),
    ("CommonFilesFolder", "Program Files (x86)/Common Files"), ("CommonFiles64Folder", "Program Files/Common Files"),
    ("WindowsFolder", "windows"), ("SystemFolder", "windows/syswow64"), ("System64Folder", "windows/system32"),
    ("System16Folder", "windows/system"), ("FontsFolder", "windows/Fonts"),
    ("CommonAppDataFolder", "ProgramData"), ("AppDataFolder", "users/steamuser/AppData/Roaming"),
    ("LocalAppDataFolder", "users/steamuser/AppData/Local"), ("TempFolder", "users/steamuser/AppData/Local/Temp"),
    ("PersonalFolder", "users/steamuser/Documents"), ("DesktopFolder", "users/steamuser/Desktop"),
    ("ProgramMenuFolder", "ProgramData/Microsoft/Windows/Start Menu/Programs"),
    ("StartMenuFolder", "ProgramData/Microsoft/Windows/Start Menu"),
    ("StartupFolder", "ProgramData/Microsoft/Windows/Start Menu/Programs/StartUp"),
];
/// The prefix's spelling of directories packages may write with another case
const SPELLING: [&str; 9] = ["windows", "system32", "syswow64", "Fonts", "Program Files", "Program Files (x86)",
    "Common Files", "ProgramData", "users"];
/// Tables whose rows would do something this installer doesn't, for the components they name
const UNSUPPORTED: [&str; 16] = ["IniFile", "ServiceInstall", "Class", "TypeLib", "ProgId", "Extension", "AppId",
    "DuplicateFile", "MoveFile", "Font", "PublishComponent", "IsolatedComponent", "MsiDriverPackages", "ODBCDriver",
    "ODBCDataSource", "Complus"];
const DRIVE_C: &str = ".kazeta/var/prefix/drive_c";

#[derive(Clone, Debug)]
enum Cell {
    Empty,
    Text(String),
    Number(i64),
}

#[derive(Clone, Debug, Default)]
struct Row(HashMap<String, Cell>);

impl Row {
    fn text(&self, column: &str) -> Option<&str> {
        match self.0.get(column) {
            Some(Cell::Text(t)) => Some(t),
            _ => None,
        }
    }

    /// A column that always has a value in a valid package
    fn name(&self, column: &str) -> &str {
        self.text(column).unwrap_or_default()
    }

    fn number(&self, column: &str) -> Option<i64> {
        match self.0.get(column) {
            Some(Cell::Number(n)) => Some(*n),
            _ => None,
        }
    }

    /// The long name of a "short|long" file name
    fn file_name(&self) -> &str {
        self.name("FileName").rsplit('|').next().unwrap_or_default()
    }
}

fn number(data: &[u8]) -> u64 {
    data.iter().rev().fold(0, |n, b| n << 8 | *b as u64)
}

/// The tables of an MSI database, from its streams as `7z -tCompound` extracts them
struct Database {
    streams: PathBuf,
    strings: Vec<String>,
    refsize: usize,
    columns: HashMap<String, Vec<(i64, String, i64)>>,
}

impl Database {
    fn open(streams: &Path) -> Result<Database, String> {
        let mut db = Database { streams: streams.into(), strings: vec![String::new()], refsize: 2, columns: HashMap::new() };
        let (pool, data) = (db.read("!_StringPool"), db.read("!_StringData"));
        let header = number(pool.get(..4).ok_or("not an MSI database")?);
        if header & 0x8000_0000 != 0 {
            db.refsize = 3;
        }
        let encoding = match header & 0xffff {
            65001 => encoding_rs::UTF_8,
            932 => encoding_rs::SHIFT_JIS,
            936 => encoding_rs::GBK,
            949 => encoding_rs::EUC_KR,
            950 => encoding_rs::BIG5,
            0 | 1252 => encoding_rs::WINDOWS_1252,
            1250 => encoding_rs::WINDOWS_1250,
            1251 => encoding_rs::WINDOWS_1251,
            1253 => encoding_rs::WINDOWS_1253,
            1254 => encoding_rs::WINDOWS_1254,
            1255 => encoding_rs::WINDOWS_1255,
            1256 => encoding_rs::WINDOWS_1256,
            1257 => encoding_rs::WINDOWS_1257,
            1258 => encoding_rs::WINDOWS_1258,
            c => return Err(format!("its code page {c} isn't supported")),
        };
        let (mut at, mut i) = (0, 4);
        while i + 4 <= pool.len() {
            let (mut n, refs) = (number(&pool[i..i + 2]) as usize, number(&pool[i + 2..i + 4]));
            i += 4;
            if n == 0 && refs != 0 { // longer than 64K: the length follows
                n = number(pool.get(i..i + 4).ok_or("its strings are damaged")?) as usize;
                i += 4;
            }
            let text = data.get(at..at + n).ok_or("its strings are damaged")?;
            db.strings.push(encoding.decode_without_bom_handling(text).0.into_owned());
            at += n;
        }
        for row in db.rows("_Columns", "sisi") {
            if let [Cell::Text(table), Cell::Number(n), Cell::Text(name), Cell::Number(kind)] = &row[..] {
                db.columns.entry(table.clone()).or_default().push((*n, name.clone(), *kind));
            }
        }
        Ok(db)
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.streams.join(name)).unwrap_or_default()
    }

    /// The rows of a table's stream, stored column by column; kinds: s (string) or i/I (2/4-byte int)
    fn rows(&self, table: &str, kinds: &str) -> Vec<Vec<Cell>> {
        let data = self.read(&format!("!{table}"));
        let width = |k| match k { 's' => self.refsize, 'i' => 2, _ => 4 };
        let n = data.len() / kinds.chars().map(width).sum::<usize>().max(1);
        let mut rows = vec![Vec::new(); if kinds.is_empty() { 0 } else { n }];
        let mut at = 0;
        for k in kinds.chars() {
            let w = width(k);
            for (r, row) in rows.iter_mut().enumerate() {
                let v = number(&data[at + r * w..at + (r + 1) * w]);
                row.push(match (v, k) {
                    (0, _) => Cell::Empty,
                    (v, 's') => self.strings.get(v as usize).map_or(Cell::Empty, |s| Cell::Text(s.clone())),
                    (v, 'i') => Cell::Number(v as i64 - 0x8000),
                    (v, _) => Cell::Number(v as i64 - 0x8000_0000),
                });
            }
            at += n * w;
        }
        rows
    }

    fn table(&self, name: &str) -> Vec<Row> {
        let mut columns = self.columns.get(name).cloned().unwrap_or_default();
        columns.sort();
        let kinds: String = columns.iter()
            .map(|(_, _, t)| if t & 0x0800 != 0 { 's' } else if t & 0xff == 4 { 'I' } else { 'i' }).collect();
        self.rows(name, &kinds).into_iter()
            .map(|row| Row(columns.iter().map(|c| c.1.clone()).zip(row).collect())).collect()
    }
}

/// Text as a string of a registry file
fn escape(text: &str) -> String {
    text.chars().map(|c| match c {
        '\\' | '"' => format!("\\{c}"),
        '\0' => "\\0".into(),
        ' '..='~' => c.to_string(),
        _ => format!("\\x{:04x}", c as u32),
    }).collect()
}

struct Package {
    props: HashMap<String, String>,
    components: HashMap<String, Row>,
    directories: HashMap<String, Row>,
    /// Directories set by custom actions
    moved: HashMap<String, String>,
    files: Vec<Row>,
}

impl Package {
    fn is_directory(&self, name: &str) -> bool {
        self.moved.contains_key(name) || FOLDERS.iter().any(|f| f.0 == name) || self.directories.contains_key(name)
    }

    /// A directory's path in drive_c, '/'-separated
    fn directory(&self, name: &str) -> Result<String, String> {
        self.directory_below(name, &mut Vec::new())
    }

    fn directory_below(&self, name: &str, seen: &mut Vec<String>) -> Result<String, String> {
        if let Some(path) = self.moved.get(name) {
            return Ok(path.clone());
        }
        if let Some((_, path)) = FOLDERS.iter().find(|f| f.0 == name) {
            return Ok(path.to_string());
        }
        let row = self.directories.get(name).filter(|_| !seen.iter().any(|s| s == name)).ok_or_else(|| format!("unknown directory {name}"))?;
        seen.push(name.into());
        let parent = match row.text("Directory_Parent").filter(|p| !p.is_empty() && *p != name) {
            Some(p) => self.directory_below(p, seen)?,
            None => String::new(),
        };
        let target = row.name("DefaultDir").split(':').next().unwrap_or_default().rsplit('|').next().unwrap_or_default();
        Ok(if [".", "SourceDir", "SOURCEDIR"].contains(&target) { parent } else { format!("{parent}/{target}").trim_matches('/').into() })
    }

    /// The directory of a component
    fn directory_of(&self, component: &str) -> Result<String, String> {
        self.directory(self.components.get(component).map(|c| c.name("Directory_")).unwrap_or_default())
    }

    /// An MSI formatted string: [Property], [Directory], [#file], [~], [\x]
    fn format(&self, value: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut rest = value;
        while let Some(open) = rest.find('[') {
            out += &rest[..open];
            rest = &rest[open + 1..];
            let key = match rest.find(['[', ']']) {
                Some(end) if end > 0 && rest[end..].starts_with(']') => &rest[..end],
                _ => {
                    out.push('[');
                    continue;
                }
            };
            out += &self.lookup(key)?;
            rest = &rest[key.len() + 1..];
        }
        Ok(out + rest)
    }

    fn lookup(&self, key: &str) -> Result<String, String> {
        let windows = |p: String| format!("C:\\{}{}", p.replace('/', "\\"), if p.is_empty() { "" } else { "\\" });
        if key == "~" {
            return Ok("\0".into());
        }
        if let Some(c) = key.strip_prefix('\\') {
            return Ok(c.into());
        }
        if let Some(id) = key.strip_prefix(['#', '!']) {
            let file = self.files.iter().find(|f| f.name("File") == id)
                .ok_or_else(|| format!("formatted string refers to {key}, which isn't installed"))?;
            return Ok(windows(self.directory_of(file.name("Component_"))?) + file.file_name());
        }
        if let Some(value) = self.props.get(key) {
            return Ok(value.clone());
        }
        if self.is_directory(key) {
            return Ok(windows(self.directory(key)?));
        }
        Err(format!("formatted string refers to {key}, which isn't supported"))
    }

    fn is_64bit(&self, component: &str) -> bool {
        self.components.get(component).and_then(|c| c.number("Attributes")).unwrap_or(0) & 0x100 != 0
    }

    /// Where a directory of a component is in the cart
    fn cart_path(&self, cart_dir: &Path, component: &str, path: &str) -> PathBuf {
        let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty())
            .map(|p| SPELLING.into_iter().find(|s| s.eq_ignore_ascii_case(p)).unwrap_or(p)).collect();
        // 32-bit components see syswow64 as system32
        if !self.is_64bit(component) && parts.starts_with(&["windows", "system32"]) {
            parts[1] = "syswow64";
        }
        parts.iter().fold(cart_dir.join(DRIVE_C), |p, part| p.join(part))
    }
}

/// Copies a file's content, which gets the default mode
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    File::open(from).and_then(|mut f| io::copy(&mut f, &mut File::create(to)?)).map(drop).map_err(|e| format!("{}: {e}", to.display()))
}

fn make_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn unpack(archive: &Path, to: &Path, options: &[&str]) -> Result<(), String> {
    let mut out = std::ffi::OsString::from("-o");
    out.push(to);
    run_checked(Command::new("7z").args(["x", "-y", "-bso0", "-bsp0"]).args(options.iter().filter(|o| o.starts_with('-')))
        .arg(out).arg(archive).args(options.iter().filter(|o| !o.starts_with('-'))))
}

pub fn install(path: &Path, source: &Source, cart_dir: &Path, work_dir: &Path, env: &mut Pairs<String>) -> Result<(), String> {
    let shown = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    install_tables(path, &shown, source, cart_dir, work_dir, env).map_err(|e| format!("{shown}: {e}"))
}

fn install_tables(path: &Path, shown: &str, source: &Source, cart_dir: &Path, work_dir: &Path, env: &mut Pairs<String>) -> Result<(), String> {
    let skipped = |name: &str| source.skip.iter().any(|s| glob::matches(OsStr::new(name), s));
    let streams = work_dir.join("streams");
    unpack(path, &streams, &["-tCompound"])?;
    let db = Database::open(&streams)?;
    let by = |table: &str, key: &str| -> HashMap<String, Row> {
        db.table(table).into_iter().map(|r| (r.name(key).to_string(), r)).collect()
    };
    let props: HashMap<String, String> = db.table("Property").iter()
        .map(|r| (r.name("Property").to_string(), r.name("Value").to_string())).collect();

    // components of the chosen features (default: those installed by default)
    let features = db.table("Feature");
    let level: i64 = props.get("INSTALLLEVEL").and_then(|l| l.trim().parse().ok()).unwrap_or(1);
    let chosen: Vec<String> = match &source.features {
        Some(f) => f.words(),
        None => features.iter().filter(|f| f.number("Level").is_some_and(|l| l > 0 && l <= level)).map(|f| f.name("Feature").to_string()).collect(),
    };
    let mut unknown: Vec<&str> = chosen.iter().map(String::as_str).filter(|c| !features.iter().any(|f| f.name("Feature") == *c)).collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(format!("no feature {}", unknown.join(", ")));
    }
    let components = by("Component", "Component");
    let mut selected: Vec<String> = Vec::new();
    for r in db.table("FeatureComponents") {
        let c = r.name("Component_");
        if chosen.iter().any(|f| f == r.name("Feature_")) && !selected.iter().any(|s| s == c) && !skipped(c) {
            selected.push(c.into());
        }
    }
    for c in &selected {
        let row = components.get(c).ok_or_else(|| format!("unknown component {c}"))?;
        if let Some(condition) = row.text("Condition").filter(|c| !c.is_empty()) {
            return Err(format!("component {c} has a condition ({condition}); skip it or its feature"));
        }
    }
    let is_selected = |c: &str| selected.iter().any(|s| s == c);
    for t in UNSUPPORTED {
        for r in db.table(t) {
            let c = r.text("Component_").or(r.text("Component")).unwrap_or_default();
            if is_selected(c) {
                return Err(format!("component {c} has {t} entries, which aren't supported; skip it"));
            }
        }
    }
    // .NET assemblies for the GAC go where `gac` says (relative to the cart root): wine-mono doesn't
    // look in the GAC an MSI installs into. Private assemblies (File_Application) install as files
    let gac: HashSet<String> = db.table("MsiAssembly").iter()
        .filter(|r| is_selected(r.name("Component_")) && r.name("File_Application").is_empty()).map(|r| r.name("Component_").to_string()).collect();
    if !gac.is_empty() && source.gac.is_none() {
        let mut names: Vec<&str> = gac.iter().map(String::as_str).collect();
        names.sort();
        return Err(format!("components {} install .NET assemblies into the GAC; set `gac` or skip them", names.join(", ")));
    }
    let files: Vec<Row> = db.table("File").into_iter().filter(|f| is_selected(f.name("Component_"))).collect();
    let selfreg = by("SelfReg", "File_");
    if let Some(f) = files.iter().find(|f| selfreg.contains_key(f.name("File"))) {
        return Err(format!("file {} registers itself (SelfReg); skip component {}", f.name("File"), f.name("Component_")));
    }

    let mut package = Package { props, components, directories: by("Directory", "Directory"), moved: HashMap::new(), files };
    let custom = by("CustomAction", "Action");
    let mut sequence = db.table("InstallExecuteSequence");
    sequence.sort_by_key(|r| r.number("Sequence").unwrap_or(0));
    // DirectX's redistributable, run by an action as DXSETUP.exe (an installed file): installed here
    // as DXSETUP would, the DLLs from its cabinets into the system directories. Its own files (setup
    // program, cabinets) aren't installed
    let mut dxsetup: HashSet<String> = HashSet::new();
    for step in &sequence {
        let name = step.name("Action");
        let Some(action) = custom.get(name).filter(|_| !skipped(name)) else { continue };
        let kind = action.number("Type").unwrap_or(0);
        let base = kind & 0x3f;
        if base == 19 { // stops the install with an error message when its condition holds
            continue;
        }
        let target = action.name("Source");
        let file = package.files.iter().find(|f| f.name("File") == target);
        if let Some(f) = file.filter(|f| base == 18 && f.file_name().eq_ignore_ascii_case("dxsetup.exe")) {
            dxsetup.insert(f.name("Component_").into());
            continue;
        }
        if base != 35 && base != 51 {
            return Err(format!("custom action {name} (type {kind}) runs code; check what it does and skip it"));
        }
        if let Some(condition) = step.text("Condition").filter(|c| !c.is_empty()) {
            return Err(format!("custom action {name} has a condition ({condition}); skip it"));
        }
        let value = package.format(action.name("Target"))?;
        if base == 35 || package.directories.contains_key(target) {
            // a Windows path back to one in drive_c
            let path = value.replace('\\', "/");
            let path = path.split_once(':').map_or(path.as_str(), |p| p.1).trim_matches('/').to_string();
            package.moved.insert(target.into(), path);
        } else {
            package.props.insert(target.into(), value);
        }
    }

    // files, from the cabinets they're stored in (named by their File key)
    let cabs = work_dir.join("cabs");
    for m in db.table("Media") {
        let Some(cab) = m.text("Cabinet").filter(|c| !c.is_empty()) else { continue };
        let file = match cab.strip_prefix('#') {
            Some(stream) => streams.join(stream),
            None => path.with_file_name(cab),
        };
        if !file.is_file() {
            return Err(format!("cabinet {cab} not found"));
        }
        unpack(&file, &cabs, &[])?;
    }
    for f in &package.files {
        let (id, component, name) = (f.name("File"), f.name("Component_"), f.file_name());
        let packed = cabs.join(id);
        if !packed.is_file() {
            return Err(format!("file {id} not found in the cabinets"));
        }
        if dxsetup.contains(component) {
            // its x86 cabinets go to syswow64, x64 ones to system32 (dxupdate.cab is DXSETUP's own)
            let cab = name.to_lowercase();
            let system = if cab.ends_with("_x86.cab") { "syswow64" } else if cab.ends_with("_x64.cab") { "system32" } else { continue };
            let dlls = work_dir.join("directx").join(&cab);
            unpack(&packed, &dlls, &["*.dll"])?;
            let system = cart_dir.join(DRIVE_C).join("windows").join(system);
            make_dir(&system)?;
            let mut names: Vec<_> = fs::read_dir(&dlls).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
            names.sort();
            for dll in names {
                copy(&dlls.join(&dll), &system.join(dll.to_string_lossy().to_lowercase()))?;
            }
            continue;
        }
        let dir = match source.gac.as_deref().filter(|_| gac.contains(component)) {
            Some(dir) => cart_dir.join(dir),
            None => package.cart_path(cart_dir, component, &package.directory_of(component)?),
        };
        make_dir(&dir)?;
        copy(&packed, &dir.join(name))?;
    }
    for r in db.table("CreateFolder").iter().filter(|r| is_selected(r.name("Component_"))) {
        make_dir(&package.cart_path(cart_dir, r.name("Component_"), &package.directory(r.name("Directory_"))?))?;
    }

    // directories added to PATH ([~] stands for its current value), for Wine's WINEPATH
    for r in db.table("Environment").iter().filter(|r| is_selected(r.name("Component_"))) {
        let name = r.name("Name").trim_start_matches(['=', '+', '-', '!', '*']);
        let flags = &r.name("Name")[..r.name("Name").len() - name.len()];
        let value = package.format(r.name("Value"))?;
        let parts: Vec<&str> = value.split('\0').collect();
        if !name.eq_ignore_ascii_case("PATH") || flags.contains('!') || parts.len() != 2 {
            return Err(format!("environment variable {} ({}) isn't supported; skip component {}", r.name("Name"), r.name("Value"), r.name("Component_")));
        }
        let paths = env.entry("WINEPATH");
        *paths = paths.split(';').chain(parts.iter().flat_map(|p| p.split(';'))).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(";");
    }

    let mut hives: Pairs<Pairs<Pairs<String>>> = Pairs::default();
    for r in db.table("Registry").iter().filter(|r| is_selected(r.name("Component_"))) {
        registry_value(&package, r, &mut hives)?;
    }
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    for (hive, keys) in hives.iter() {
        let file = cart_dir.join(".kazeta/share/registry").join(format!("{hive}.d")).join(format!("45-msi-{name}.reg"));
        let mut text = format!(";; from {shown}\n");
        for (key, values) in keys.iter() {
            text += &format!("\n[{}] 0\n", escape(key));
            for (name, data) in values.iter() {
                text += &format!("{name}={data}\n");
            }
        }
        make_dir(file.parent().unwrap_or(cart_dir))?;
        fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    println!("{shown}: {} files, {} registry keys from features {}", package.files.len(),
        hives.iter().map(|h| h.1.iter().count()).sum::<usize>(), chosen.join(" "));
    Ok(())
}

/// Adds a row of the Registry table to the cart's registry layers, {hive: {key: {name: data}}}
fn registry_value(package: &Package, r: &Row, hives: &mut Pairs<Pairs<Pairs<String>>>) -> Result<(), String> {
    let mut root = r.number("Root").unwrap_or(0);
    if root == -1 {
        root = if package.props.get("ALLUSERS").is_some_and(|a| !a.is_empty()) { 2 } else { 1 };
    }
    let mut key = package.format(r.name("Key"))?.trim_matches('\\').to_string();
    if root == 0 { // HKEY_CLASSES_ROOT
        key = format!("Software\\Classes\\{key}");
        root = 2;
    }
    let lower = key.to_lowercase();
    if root == 2 && !package.is_64bit(r.name("Component_")) && lower.starts_with("software\\") && !lower.starts_with("software\\wow6432node") {
        // 32-bit components see Software\Wow6432Node; in Classes only the keys Windows redirects
        const REDIRECTED: [&str; 7] = ["clsid", "interface", "typelib", "appid", "directshow", "media type", "mediafoundation"];
        let rest = key["software\\".len()..].to_string();
        if !rest.to_lowercase().starts_with("classes\\") {
            key = format!("Software\\Wow6432Node\\{rest}");
        } else if rest.split('\\').nth(1).is_some_and(|k| REDIRECTED.contains(&k.to_lowercase().as_str())) {
            key = format!("Software\\Classes\\Wow6432Node\\{}", &rest["classes\\".len()..]);
        }
    }
    let hive = match root {
        1 => "user.reg",
        2 => "system.reg",
        _ => return Err(format!("registry root {root} isn't supported")),
    };
    let values = hives.entry(hive).entry(&key);
    let name = r.text("Name").filter(|n| !n.is_empty());
    let Some(raw) = r.text("Value") else {
        // creates the key (it is, with its values) or removes it when uninstalling
        if name.is_none_or(|n| ["+", "-", "*"].contains(&n)) {
            return Ok(());
        }
        *values.entry(&format!("\"{}\"", escape(name.unwrap_or_default()))) = "\"\"".into();
        return Ok(());
    };
    let value = package.format(raw)?;
    let data = if let Some(hex) = value.strip_prefix("#x").or(value.strip_prefix("#X")) {
        let hex: Vec<char> = hex.to_lowercase().chars().collect();
        format!("hex:{}", hex.chunks(2).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(","))
    } else if let Some(text) = value.strip_prefix("#%") {
        format!("str(2):\"{}\"", escape(text))
    } else if value.starts_with("##") {
        format!("\"{}\"", escape(&value[1..]))
    } else if let Some(n) = value.strip_prefix('#') {
        format!("dword:{:08x}", n.trim().parse::<i64>().map_err(|_| format!("the registry value {value} isn't a number"))? & 0xffff_ffff)
    } else if value.contains('\0') {
        let parts: Vec<&str> = value.split('\0').filter(|p| !p.is_empty()).collect();
        format!("str(7):\"{}\"", escape(&(parts.join("\0") + "\0\0")))
    } else {
        format!("\"{}\"", escape(&value))
    };
    *values.entry(&name.map_or("@".into(), |n| format!("\"{}\"", escape(n)))) = data;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_strings() {
        let row = |cells: &[(&str, &str)]| Row(cells.iter().map(|(k, v)| (k.to_string(), Cell::Text(v.to_string()))).collect());
        let p = Package {
            props: HashMap::from([("Name".into(), "Game".into())]),
            components: HashMap::from([("C".into(), row(&[("Directory_", "INSTALL")]))]),
            directories: HashMap::from([
                ("INSTALL".into(), row(&[("Directory_Parent", "Maker"), ("DefaultDir", "GAME~1|My Game:x")])),
                ("Maker".into(), row(&[("Directory_Parent", "ProgramFilesFolder"), ("DefaultDir", "Maker")])),
            ]),
            moved: HashMap::new(),
            files: vec![row(&[("File", "f1"), ("Component_", "C"), ("FileName", "A~1.DLL|a long.dll")])],
        };
        let f = |t: &str| p.format(t).unwrap();
        assert_eq!(f("[INSTALL]x"), r"C:\Program Files (x86)\Maker\My Game\x");
        assert_eq!(f("[#f1]"), r"C:\Program Files (x86)\Maker\My Game\a long.dll");
        assert_eq!(f("a[~][[Name] [\\x]b [] ["), "a\0[Game xb [] [");
        assert!(p.format("[Nothing]").is_err() && p.format("[#f2]").is_err());
        assert_eq!(p.cart_path(Path::new("c"), "C", "Windows/SYSTEM32/x"), Path::new("c").join(DRIVE_C).join("windows/syswow64/x"));
        assert_eq!(escape("a\"\\\0é\n"), "a\\\"\\\\\\0\\x00e9\\x000a");
    }
}
