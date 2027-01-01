//! The interface.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Frame, Layout, Margin, RichText, Sense, Stroke, TextStyle, Vec2, vec2};

use crate::archives;
use crate::build::tools;
use crate::builds::{Builds, Unverified};
use crate::burn;
use crate::catalog::{self, Filter, Game, Libraries, Library, STORES, Show, has_library, platform_title, store_title};
use crate::checksums::{Checksums, Mark};
use crate::collection::{Collection, Entry, FLASHED, Medium, Outcome, Standing, date};
use crate::command::{Task, lock};
use crate::contents::{self, Kind};
use crate::icons::{self, Icons};
use crate::jobs::{Action, Context, Job, Queue, State, builder};
use crate::local;
use crate::media::{self, Burner, Drive, Volume, size_text};
use crate::places::{Places, cache_dir, config_dir, data_dir};
use crate::play;
use crate::recipes::{self, Recipe, Source, SourceDirs};
use crate::sources::{self, For, Group, SourceFile};
use crate::store::{Status, Stores, sign_in_help};

const ACCENT: Color32 = Color32::from_rgb(0x21, 0xcb, 0xf3);
const GOOD: Color32 = Color32::from_rgb(0x6f, 0xd6, 0x8b);
const WARN: Color32 = Color32::from_rgb(0xf5, 0xb9, 0x4a);
const BAD: Color32 = Color32::from_rgb(0xff, 0x7b, 0x7b);
// font sizes, other than those of `style`
const TITLE: f32 = 24.0;
const SUBTITLE: f32 = 17.0;
const SMALL: f32 = 14.0;
const LOG: f32 = 14.0;
// surfaces, from the back to the front
const BACK: Color32 = Color32::from_rgb(0x10, 0x12, 0x19);
const PANEL: Color32 = Color32::from_rgb(0x15, 0x18, 0x21);
const CARD: Color32 = Color32::from_rgb(0x1c, 0x20, 0x2c);
const BORDER: Color32 = Color32::from_rgb(0x2b, 0x30, 0x40);
const TEXT: Color32 = Color32::from_rgb(0xd5, 0xd9, 0xe3);
const BRIGHT: Color32 = Color32::from_rgb(0xf4, 0xf6, 0xfa);
const DIM: Color32 = Color32::from_rgb(0x8d, 0x94, 0xa6);
/// What marks the user's own recipes; more orange than `WARN`
const CUSTOM: Color32 = Color32::from_rgb(0xff, 0x8c, 0x42);
const ROW: f32 = 60.0;
const TABS: f32 = 52.0;
const LOG_LINE: f32 = 19.0;
/// Libraries listed longer ago than this are listed again at startup
const LIBRARY_AGE: u64 = 24 * 3600;
const RUNTIMES_PAGE: &str = "https://kazeta.org/docs/runtimes.html";

/// Inter, as on Kazeta's website. The default fonts stay for what it lacks, such as symbols
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallbacks = fonts.families[&FontFamily::Proportional].clone();
    for (name, family, data) in [
        ("Inter", FontFamily::Proportional, &include_bytes!("../assets/Inter-Regular.ttf")[..]),
        ("Inter SemiBold", bold(), &include_bytes!("../assets/Inter-SemiBold.ttf")[..]),
    ] {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(data)));
        fonts.families.insert(family, [vec![name.to_string()], fallbacks.clone()].concat());
    }
    fonts
}

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

pub fn style(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        for (style, size) in [
            (TextStyle::Small, 12.0), (TextStyle::Body, 15.0), (TextStyle::Button, 15.0), (TextStyle::Heading, 21.0), (TextStyle::Monospace, 14.5),
        ] {
            if let Some(font) = s.text_styles.get_mut(&style) {
                font.size = size;
            }
        }
        s.text_styles.insert(TextStyle::Heading, FontId::new(21.0, bold()));
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.icon_width = 17.0;
        s.spacing.icon_spacing = 7.0;
        // room of its own for the scroll bar, so it isn't drawn over the rows
        s.spacing.scroll.floating_allocated_width = 10.0;
        let v = &mut s.visuals;
        (v.panel_fill, v.window_fill, v.extreme_bg_color) = (BACK, CARD, Color32::from_rgb(0x0b, 0x0d, 0x12));
        v.window_stroke = Stroke::new(1.0, BORDER);
        (v.window_corner_radius, v.menu_corner_radius) = (14.into(), 10.into());
        v.selection.bg_fill = Color32::from_rgb(0x14, 0x4f, 0x69);
        v.selection.stroke.color = BRIGHT;
        v.hyperlink_color = ACCENT;
        v.weak_text_color = Some(DIM);
        let w = &mut v.widgets;
        for (w, fill, border, text) in [
            (&mut w.noninteractive, CARD, BORDER, TEXT),
            (&mut w.inactive, Color32::from_rgb(0x29, 0x2f, 0x40), Color32::from_rgb(0x3a, 0x42, 0x57), TEXT),
            (&mut w.hovered, Color32::from_rgb(0x35, 0x3d, 0x53), Color32::from_rgb(0x55, 0x60, 0x7c), BRIGHT),
            (&mut w.active, Color32::from_rgb(0x22, 0x28, 0x37), ACCENT, BRIGHT),
            (&mut w.open, Color32::from_rgb(0x29, 0x2f, 0x40), Color32::from_rgb(0x55, 0x60, 0x7c), BRIGHT),
        ] {
            (w.bg_fill, w.weak_bg_fill, w.bg_stroke, w.fg_stroke.color) = (fill, fill, Stroke::new(1.0, border), text);
            (w.corner_radius, w.expansion) = (7.into(), 0.0);
        }
    });
}

/// Shown instead of the app when it can't start
pub struct Broken(pub String);

impl eframe::App for Broken {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.heading("Kazeta Creator can't start");
                ui.label(&self.0);
            });
        });
    }
}

/// Gets the latest recipes, then shows the app
pub enum Start {
    Updating(PathBuf, mpsc::Receiver<Result<(), String>>),
    Done(Box<dyn eframe::App>),
}

impl Start {
    pub fn new(ctx: &egui::Context, creator: PathBuf) -> Start {
        let (tx, rx) = mpsc::channel();
        let (dir, ctx) = (creator.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(recipes::update(&dir));
            ctx.request_repaint();
        });
        Start::Updating(creator, rx)
    }
}

impl eframe::App for Start {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Start::Updating(creator, rx) = self {
            let updated = match rx.try_recv() {
                Ok(updated) => updated,
                Err(mpsc::TryRecvError::Disconnected) => Err("Couldn't get the latest recipes".into()),
                Err(mpsc::TryRecvError::Empty) => {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| {
                            ui.spinner();
                            ui.label("Getting the latest recipes");
                        });
                    });
                    return;
                }
            };
            *self = Start::Done(match App::new(ui.ctx(), creator.clone(), updated.err()) {
                Ok(app) => Box::new(app),
                Err(e) => Box::new(Broken(e)),
            });
        }
        if let Start::Done(app) = self {
            app.ui(ui, frame);
        }
    }
}

/// What a recipe has on this computer
#[derive(Default, Clone)]
struct Local {
    /// The recipe's tested cart
    cart: Option<PathBuf>,
    /// A cart that isn't, if it's newer
    unverified: Option<Unverified>,
    /// Its other carts, older than these
    older: Vec<PathBuf>,
    missing: Vec<PathBuf>,
}

enum Message {
    Library(String, Library),
    /// And the discs that can be burned
    Drives(Result<Vec<Drive>, String>, Result<Option<Vec<Burner>>, String>),
    /// With the recipes they were listed for, which they have the indexes of
    Files(Arc<Vec<Recipe>>, Vec<SourceFile>),
    FilesDeleted(Result<(), String>),
    /// With its files, if that was asked for
    RecipeDeleted(Result<(), String>),
    /// Whether a recipe could be created, and why it has a placeholder for the files to download
    Created(Result<Option<String>, String>),
    /// Whether a recipe or directory could be opened
    Opened(Result<(), String>),
    JobChanged,
}

struct Login {
    store: &'static str,
    /// Steam's user name, asked for before running anything
    user: String,
    task: Option<Arc<Task>>,
    result: Arc<Mutex<Option<Result<(), String>>>>,
    input: String,
}

/// The connected drives, listed again while a dialog shows them
#[derive(Default)]
struct DriveList {
    found: Option<Result<Vec<Drive>, String>>,
    /// When they were last asked for, and whether the answer is still to come
    asked: Option<Instant>,
    waiting: bool,
}

impl DriveList {
    /// Shows what there is to say when there are none
    fn show(&self, ui: &mut egui::Ui) -> &[Drive] {
        match &self.found {
            None => { ui.spinner(); &[] }
            Some(Err(e)) => { ui.colored_label(BAD, e); &[] }
            Some(Ok(d)) => {
                if d.is_empty() {
                    ui.label("Insert an SD card or connect a USB drive.");
                }
                d
            }
        }
    }
}

/// A drive to check the carts of
struct Verify {
    drives: DriveList,
    /// The chosen drive and volume
    chosen: Option<(String, String)>,
    eject: bool,
}

struct WriteTo {
    recipe: usize,
    cart: PathBuf,
    unverified: Option<Unverified>,
    drives: DriveList,
    /// The discs that can be burned, None if there's no drive for them
    burners: Option<Vec<Burner>>,
    way: Way,
    drive: Option<String>,
    volume: Option<String>,
    with_runtime: bool,
    eject: bool,
    confirmed: bool,
    /// The DLC (by recipe) not to burn with the game
    without: HashSet<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Copy,
    /// Over the whole drive
    Flash,
    /// To a CD, DVD or Blu-ray disc
    Burn,
}

/// A cart or runtime to delete, asked about first
struct Delete {
    title: String,
    is_runtime: bool,
    name: String,
    /// The same cart can be in both places carts are looked for
    files: Vec<PathBuf>,
    error: Option<String>,
}

/// A file of the user's own recipes to delete, asked about first
struct DeleteRecipe {
    file: PathBuf,
    /// Until they're listed
    listing: Option<mpsc::Receiver<Vec<SourceFile>>>,
    /// What Kazeta Creator downloaded only for it, and whether to delete that too
    downloads: Vec<SourceFile>,
    with_downloads: bool,
    /// The carts made with it, with their sizes, and whether to delete them too
    packages: Vec<(PathBuf, u64)>,
    with_packages: bool,
    deleting: bool,
    error: Option<String>,
}

/// Source files to delete, asked about first
struct DeleteFiles {
    files: Vec<SourceFile>,
    deleting: bool,
    error: Option<String>,
}

/// The files in a cart, installer or archive
struct Contents {
    title: String,
    file: PathBuf,
    /// Until they're read
    reading: Option<mpsc::Receiver<Result<Vec<contents::Entry>, String>>>,
    entries: Result<Vec<contents::Entry>, String>,
    open: HashSet<String>,
    search: String,
    /// The entries to show, for this search and these open directories
    shown: Vec<usize>,
}

enum Dialog {
    Contents(Contents),
    Stores(Option<Login>),
    Write(WriteTo),
    Verify(Verify),
    Delete(Delete),
    DeleteRecipe(DeleteRecipe),
    DeleteFiles(DeleteFiles),
    StopBurning(Arc<Job>),
    Quit,
}

pub struct App {
    places: Places,
    stores: Stores,
    recipes: Arc<Vec<Recipe>>,
    checksums: Arc<Checksums>,
    dirs: SourceDirs,
    local: Vec<Local>,
    /// What was written to drives, or why that can't be read
    collection: Result<Collection, String>,
    /// Of each recipe, how its carts on drives compare with it: the worst if there are several
    on_media: Vec<Option<Standing>>,
    /// The packages to show in the "Carts" tab, by drive: its UUID and their paths
    shown_media: Vec<(String, Vec<String>)>,
    /// The one selected there
    selected_cart: Option<(String, String)>,
    /// The UUID of a drive to take off the list, asked about first
    forget: Option<String>,
    /// What was downloaded to make carts, once listed
    files: Option<Vec<SourceFile>>,
    /// Whether they may have changed since, and whether they're being listed
    files_changed: bool,
    listing_files: bool,
    /// Indexes of the ones the filter lets through
    shown_files: Vec<usize>,
    /// The same by game, as listed
    file_groups: Vec<Group>,
    selected_files: Option<For>,
    libraries: Libraries,
    games: Vec<Game>,
    /// Indexes of the games the filter lets through
    shown: Vec<usize>,
    filter: Filter,
    selected: Option<String>,
    /// The list has to show the selected game, which the keyboard chose
    reveal: bool,
    /// How many games the list shows at once
    page: usize,
    status: HashMap<String, Status>,
    refreshing: HashSet<String>,
    missing_tools: Vec<&'static str>,
    /// Why the recipes may not be the latest
    old_recipes: Option<String>,
    /// The state of the user's recipe files when they were read (see `local::state`), and what's wrong in them
    own_files: Vec<(PathBuf, Option<SystemTime>, u64)>,
    recipe_problems: Vec<String>,
    /// Whether they may have changed since
    own_files_changed: bool,
    /// The recipe file being created, which can wait for the store
    creating: Option<PathBuf>,
    /// Why a recipe or directory couldn't be created or opened
    not_opened: Option<String>,
    /// Whether Kazeta is installed, to play carts with
    kazeta: bool,
    queue: Queue,
    open_log: Option<u64>,
    answer: String,
    /// The job and question a popup asks about, and since when
    asking: Option<(u64, String, Instant)>,
    dialog: Option<Dialog>,
    icons: Icons,
    tx: mpsc::Sender<Message>,
    rx: mpsc::Receiver<Message>,
    was_focused: bool,
    quitting: bool,
}

impl App {
    fn new(ctx: &egui::Context, creator: PathBuf, old_recipes: Option<String>) -> Result<App, String> {
        let own_files = local::state(&local::dir());
        let loaded = recipes::load(&creator, &local::dir())?;
        let recipes = Arc::new(loaded.recipes);
        let checksums = Arc::new(Checksums::load(&creator));
        let dirs = SourceDirs::load(&config_dir(), &data_dir())?;
        let places = Places::new(creator);
        let stores = Stores::new();
        let (tx, rx) = mpsc::channel();
        let (job_tx, job_ctx) = (tx.clone(), ctx.clone());
        let context = Context {
            places: places.clone(), recipes: recipes.clone(), checksums: checksums.clone(), dirs: dirs.clone(), stores: stores.clone(), builder: builder()?, legacy: false,
        };
        let queue = Queue::new(context, move || {
            let _ = job_tx.send(Message::JobChanged);
            job_ctx.request_repaint();
        });
        let libraries = fs::read(library_cache()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut app = App {
            local: Vec::new(),
            collection: Ok(Collection::default()),
            checksums,
            on_media: Vec::new(),
            shown_media: Vec::new(),
            selected_cart: None,
            forget: None,
            files: None,
            files_changed: true,
            listing_files: false,
            shown_files: Vec::new(),
            file_groups: Vec::new(),
            selected_files: None,
            libraries,
            games: Vec::new(),
            shown: Vec::new(),
            filter: Filter { show: Show::Games, with_recipe: false, own_recipe: false, owned_only: false, store: String::new(), search: String::new() },
            selected: None,
            reveal: false,
            page: 1,
            status: HashMap::new(),
            refreshing: HashSet::new(),
            missing_tools: tools::missing(),
            old_recipes,
            own_files,
            recipe_problems: loaded.problems,
            own_files_changed: false,
            creating: None,
            not_opened: None,
            kazeta: false,
            queue,
            open_log: None,
            answer: String::new(),
            asking: None,
            dialog: None,
            icons: Icons::new(ctx, cache_dir().join("icons")),
            places, stores, recipes, dirs, tx, rx,
            was_focused: true,
            quitting: false,
        };
        app.check_files();
        app.rebuild();
        app.check_status(ctx);
        Ok(app)
    }

    // ---- data

    /// Runs `work` on a thread of its own and hands its answer to `receive`
    fn background(&self, ctx: &egui::Context, work: impl FnOnce() -> Message + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    fn check_status(&mut self, ctx: &egui::Context) {
        self.status = self.stores.status();
        self.refresh_all(ctx, LIBRARY_AGE);
    }

    fn refresh(&mut self, ctx: &egui::Context, store: &str) {
        if !self.refreshing.insert(store.to_string()) {
            return;
        }
        let (stores, recipes, store) = (self.stores.clone(), self.recipes.clone(), store.to_string());
        self.background(ctx, move || {
            let library = match stores.library(&store, &recipes) {
                Ok(games) => Library { games, ..Default::default() },
                Err(e) => Library { error: Some(e), ..Default::default() },
            };
            Message::Library(store, library)
        });
    }

    fn signed_in(&self, store: &str) -> bool {
        self.status.get(store).is_some_and(|s| s.signed_in)
    }

    fn refresh_all(&mut self, ctx: &egui::Context, older_than: u64) {
        for (store, _) in STORES {
            let fetched = self.libraries.get(store).map_or(0, |l| l.fetched);
            if self.signed_in(store) && now().saturating_sub(fetched) >= older_than {
                self.refresh(ctx, store);
            }
        }
    }

    fn receive(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Library(store, mut library) => {
                    self.refreshing.remove(&store);
                    if library.error.is_some() {
                        // keep showing the games known from before
                        let old = self.libraries.remove(&store).unwrap_or_default();
                        library.games = old.games;
                        library.fetched = old.fetched;
                    } else {
                        library.fetched = now();
                    }
                    self.libraries.insert(store, library);
                    let _ = fs::create_dir_all(cache_dir())
                        .and_then(|_| fs::write(library_cache(), serde_json::to_vec(&self.libraries).unwrap_or_default()));
                    self.rebuild();
                }
                Message::Drives(drives, burners) => {
                    if let Some(Dialog::Write(w)) = &mut self.dialog {
                        w.burners = burners.unwrap_or_default();
                    }
                    if let Some(Dialog::Write(WriteTo { drives: list, .. }) | Dialog::Verify(Verify { drives: list, .. })) = &mut self.dialog {
                        list.waiting = false;
                        list.found = Some(drives);
                    }
                }
                Message::Files(recipes, files) => {
                    self.listing_files = false;
                    if !Arc::ptr_eq(&recipes, &self.recipes) {
                        self.files_changed = true;
                        continue;
                    }
                    self.files = Some(files);
                    self.update_shown();
                }
                Message::FilesDeleted(result) => {
                    match (result, &mut self.dialog) {
                        (Err(e), Some(Dialog::DeleteFiles(d))) => (d.deleting, d.error) = (false, Some(e)),
                        (Ok(()), Some(Dialog::DeleteFiles(_))) => self.dialog = None,
                        _ => {}
                    }
                    self.check_files();
                    self.update_shown();
                }
                Message::RecipeDeleted(result) => {
                    match (result, &mut self.dialog) {
                        (Err(e), Some(Dialog::DeleteRecipe(d))) => (d.deleting, d.error) = (false, Some(e)),
                        (Ok(()), Some(Dialog::DeleteRecipe(_))) => self.dialog = None,
                        _ => {}
                    }
                    self.own_files_changed = true;
                    self.check_files();
                    self.update_shown();
                }
                Message::Created(result) => {
                    self.creating = None;
                    self.own_files_changed = true;
                    self.not_opened = result.unwrap_or_else(Some);
                }
                Message::Opened(Ok(())) => {}
                Message::Opened(Err(e)) => self.not_opened = Some(e),
                Message::JobChanged => {
                    self.check_files();
                    self.update_shown();
                }
            }
        }
    }

    /// Lists the source files again if they're shown and may have changed
    fn look_for_files(&mut self, ctx: &egui::Context) {
        if self.filter.show != Show::GameFiles || !self.files_changed || self.listing_files {
            return;
        }
        (self.files_changed, self.listing_files) = (false, true);
        let (dirs, recipes) = (self.dirs.clone(), self.recipes.clone());
        self.background(ctx, move || {
            let files = sources::list(&dirs, &recipes);
            Message::Files(recipes, files)
        });
    }

    /// Whether a task may be using a source file
    fn in_use(&self, file: &SourceFile) -> bool {
        self.queue.jobs.iter().any(|j| j.is_active() && file.used_by.iter().any(|r| j.needs_files_of(&self.recipes[*r], &self.recipes)))
    }

    fn check_files(&mut self) {
        self.files_changed = true;
        self.kazeta = play::is_installed();
        let builds = Builds::load(&self.places.builds);
        let dirs = self.places.all();
        let unverified = builds.unverified(&dirs, &self.recipes);
        let time = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        self.local = self.recipes.iter().zip(unverified).map(|(r, unverified)| {
            let cart = self.places.made(r)
                // (a runtime's file has the same name either way)
                .filter(|p| unverified.as_ref().is_none_or(|u| u.file != *p));
            if r.is_own() {
                // there's no hash to verify it with
                return Local { cart: unverified.map(|u| u.file), unverified: None, older: Vec::new(), missing: if r.personal { Vec::new() } else { self.dirs.missing(r) } };
            }
            let unverified = unverified.filter(|u| cart.as_ref().is_none_or(|c| time(c) < time(&u.file)));
            Local { cart, unverified, older: Vec::new(), missing: self.dirs.missing(r) }
        }).collect();
        let shown: Vec<Vec<&Path>> = self.local.iter()
            .map(|l| l.cart.iter().chain(l.unverified.iter().map(|u| &u.file)).map(PathBuf::as_path).collect()).collect();
        let older = builds.others(&dirs, &self.recipes, &shown);
        self.local.iter_mut().zip(older).for_each(|(l, older)| l.older = older);
        self.set_collection(Collection::load(&self.places.collection));
    }

    fn set_collection(&mut self, collection: Result<Collection, String>) {
        self.collection = collection;
        self.on_media = self.recipes.iter().map(|r| {
            self.collection.as_ref().ok()?.of(r).iter().map(|(_, e)| e.standing(&self.recipes, &self.checksums)).max()
        }).collect();
    }

    fn change_collection(&mut self, change: impl FnOnce(&mut Collection)) {
        let changed = Collection::update(&self.places.collection, change);
        self.set_collection(changed);
        self.update_shown();
    }

    /// Reads the recipes again if the user's own have changed
    fn reload_recipes(&mut self) {
        let own_files = local::state(&local::dir());
        if own_files == self.own_files {
            return;
        }
        let loaded = match recipes::load(&self.places.creator, &local::dir()) {
            Ok(loaded) => loaded,
            Err(e) => {
                self.recipe_problems = vec![e];
                return;
            }
        };
        (self.own_files, self.recipe_problems, self.recipes) = (own_files, loaded.problems, Arc::new(loaded.recipes));
        self.queue.set_recipes(self.recipes.clone());
        // these have indexes of the recipes from before
        self.files = None;
        self.shown_files.clear();
        self.file_groups.clear();
        self.check_files();
        self.rebuild();
    }

    /// Opens a file or directory with the system's program for it
    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.not_opened = None;
        self.background(ctx, move || Message::Opened(local::open(&path)));
    }

    /// Shows a file or a game's directory in the file manager
    fn show_file(&mut self, ctx: &egui::Context, file: PathBuf) {
        self.not_opened = None;
        self.background(ctx, move || Message::Opened(local::show(&file)));
    }

    /// Starts a recipe for a game, with the names of the files its store has, and opens it in the text editor
    fn create_recipe(&mut self, ctx: &egui::Context, owned: &catalog::Owned) {
        let dir = local::dir();
        (self.creating, self.not_opened) = (Some(local::file_for(&dir, owned)), None);
        let (stores, owned, tx, ctx) = (self.stores.clone(), owned.clone(), self.tx.clone(), ctx.clone());
        thread::spawn(move || {
            let (downloads, note) = if SourceDirs::has_files(&owned.store) {
                match stores.installers(&owned.store, &owned.game.key, local::platform(&owned)) {
                    Ok(names) => (names, None),
                    Err(e) => (Vec::new(), Some(format!("The recipe has a placeholder for the file to download, as {} didn't tell its name: {e}", store_title(&owned.store)))),
                }
            } else {
                (Vec::new(), None)
            };
            let created = local::create(&dir, &owned, &downloads);
            let _ = tx.send(Message::Created(created.as_ref().map(|_| note).map_err(String::clone)));
            ctx.request_repaint();
            if let Ok(file) = created {
                let _ = tx.send(Message::Opened(local::open(&file)));
                ctx.request_repaint();
            }
        });
    }

    fn rebuild(&mut self) {
        let before = self.selected.as_ref().and_then(|k| self.games.iter().find(|g| g.key == *k)).cloned();
        catalog::link_own_recipes(&self.recipes, &mut self.libraries);
        self.games = catalog::build(&self.recipes, &self.libraries);
        // a game's key changes with its first recipe
        if let Some(before) = before.filter(|b| !self.games.iter().any(|g| g.key == b.key)) {
            let owned = |g: &Game| g.owned.iter().any(|o| before.owned.iter().any(|b| b.store == o.store && b.game.key == o.game.key));
            self.selected = self.games.iter().find(|g| owned(g)).or_else(|| self.games.iter().find(|g| g.norm == before.norm)).map(|g| g.key.clone());
            self.reveal = self.selected.is_some();
        }
        self.update_shown();
    }

    fn update_shown(&mut self) {
        let has_cart = |r: usize| self.local[r].cart.is_some() || self.local[r].unverified.is_some();
        self.shown = (0..self.games.len())
            .filter(|g| self.filter.matches(&self.games[*g], &self.recipes, has_cart)).collect();
        let words: Vec<String> = self.filter.search.split_whitespace().map(catalog::norm).collect();
        self.shown_media = self.collection.as_ref().map(|c| c.by_medium(|m, e| {
            let store = &self.filter.store;
            let text = catalog::norm(&format!("{} {}", e.name, m.name));
            (store.is_empty() || e.recipe.split(':').nth(1) == Some(store)) && words.iter().all(|w| text.contains(w))
        })).unwrap_or_default();
        let files = self.files.as_deref().unwrap_or_default();
        self.shown_files = (0..files.len()).filter(|f| {
            let (f, store) = (&files[*f], &self.filter.store);
            let recipes = || f.used_by.iter().map(|r| &self.recipes[*r]);
            let text = recipes().fold(catalog::norm(&f.name), |text, r| text + " " + &catalog::norm(&r.name));
            (store.is_empty() || f.store.as_ref() == Some(store) || (f.store.is_none() && recipes().any(|r| r.provider == *store)))
                && words.iter().all(|w| text.contains(w))
        }).collect();
        self.file_groups = sources::by_game(files, &self.shown_files, &self.recipes);
        if !self.file_groups.iter().any(|g| Some(&g.of) == self.selected_files.as_ref()) {
            self.selected_files = None;
        }
        let shown = |(uuid, path): &(String, String)| self.shown_media.iter().any(|(u, files)| u == uuid && files.contains(path));
        if self.selected_cart.as_ref().is_some_and(|c| !shown(c)) {
            self.selected_cart = None;
        }
    }

    // ---- top bar

    /// The tabs, then what the open one can show
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.allocate_ui_with_layout(vec2(ui.available_width(), TABS), Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            for (show, label, hint) in [
                (Show::Games, "Games", "Your store libraries and every game with a recipe"),
                (Show::Carts, "Packages", "The packages on this computer"),
                (Show::Drives, "Carts", "The SD cards, drives and discs you put packages on"),
                (Show::Runtimes, "Runtimes", "What Windows and console games run on"),
                (Show::GameFiles, "Files", "What was downloaded to build packages, which can be deleted"),
            ] {
                if tab(ui, self.filter.show == show, label).on_hover_text(hint).clicked() && self.filter.show != show {
                    self.filter.show = show;
                    // each tab starts without details
                    (self.selected, self.selected_cart, self.selected_files, self.forget) = (None, None, None, None);
                    changed = true;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let error = self.libraries.values().any(|l| l.error.is_some());
                let text = if error { RichText::new("⚠ Stores…").color(WARN) } else { RichText::new("Stores…") };
                if ui.button(text).on_hover_text("Sign in to stores and see the state of your libraries").clicked() {
                    self.dialog = Some(Dialog::Stores(None));
                }
            });
        });
        // the whole width, over the panel's margin
        ui.painter().hline(ui.clip_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, BORDER));
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let hint = match self.filter.show {
                Show::Games => "Search games",
                Show::Carts | Show::Drives => "Search packages",
                Show::Runtimes => "Search runtimes",
                Show::GameFiles => "Search files",
            };
            // leaves room for the filters in a small window
            let width = (ui.available_width() - 740.0).clamp(120.0, 220.0);
            let search = egui::TextEdit::singleline(&mut self.filter.search).hint_text(hint).desired_width(width).id(search_id());
            changed |= ui.add(search).changed();
            if !self.filter.search.is_empty() && ui.button("Clear").clicked() {
                self.filter.search.clear();
                changed = true;
            }
            if self.filter.show != Show::Runtimes {
                let stores: Vec<String> = {
                    let names: HashSet<&str> = self.recipes.iter().filter(|r| !r.is_runtime).map(|r| r.provider.as_str())
                        .chain(STORES.iter().map(|s| s.0)).collect();
                    let mut names: Vec<String> = names.into_iter().map(String::from).collect();
                    names.sort_by_key(|n| store_title(n).to_lowercase());
                    names
                };
                let current = if self.filter.store.is_empty() { "Any store" } else { store_title(&self.filter.store) };
                // (as high as the whole list, which only scrolls if the window is lower)
                let height = ui.ctx().content_rect().bottom() - ui.max_rect().bottom() - 40.0;
                egui::ComboBox::from_id_salt("store").selected_text(current.to_string()).height(height).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut self.filter.store, String::new(), "Any store").changed();
                    for name in &stores {
                        changed |= ui.selectable_value(&mut self.filter.store, name.clone(), store_title(name)).changed();
                    }
                });
            }
            if self.filter.show == Show::Games {
                ui.add_space(6.0);
                changed |= ui.checkbox(&mut self.filter.with_recipe, "Has recipe")
                    .on_hover_text("Only games Kazeta Creator can build a package for").changed();
                // (it stays while it's on, to turn it off after deleting the last one)
                if self.filter.own_recipe || self.recipes.iter().any(|r| r.local.is_some()) {
                    ui.add_space(6.0);
                    changed |= ui.checkbox(&mut self.filter.own_recipe, "Custom recipe")
                        .on_hover_text("Only games with a recipe you added").changed();
                }
                ui.add_space(6.0);
                changed |= ui.checkbox(&mut self.filter.owned_only, "Owned")
                    .on_hover_text("Only games in your store libraries. With “Has recipe”: owned in the store the recipe takes the game from").changed();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                match self.filter.show {
                    Show::Games if !self.refreshing.is_empty() => {
                        let names: Vec<&str> = STORES.iter().filter(|s| self.refreshing.contains(s.0)).map(|s| s.1).collect();
                        ui.spinner().on_hover_text(format!("Listing your games on {}", names.join(", ")));
                    }
                    Show::Games => if ui.button("Refresh").on_hover_text("List the games of your store libraries again").clicked() {
                        self.refresh_all(ui.ctx(), 0);
                        self.own_files_changed = true;
                        self.check_files();
                        changed = true;
                    },
                    Show::Drives => if ui.button("Check a cart…").on_hover_text("Check the packages on an SD card or other drive for damage, and list them here").clicked() {
                        self.dialog = Some(Dialog::Verify(Verify { drives: DriveList::default(), chosen: None, eject: true }));
                    },
                    Show::GameFiles if !self.shown_files.is_empty() => {
                        let about = "Deletes the files listed here. Kazeta Creator keeps the files it downloads, so packages can be rebuilt without \
                            another download. Deleting them frees space and doesn't change the packages you built.";
                        if ui.button("Delete all…").on_hover_text(about).clicked() {
                            let all = self.files.as_deref().unwrap_or_default();
                            let files = self.shown_files.iter().map(|f| all[*f].clone()).collect();
                            self.dialog = Some(Dialog::DeleteFiles(DeleteFiles { files, deleting: false, error: None }));
                        }
                    }
                    _ => {}
                }
                if changed {
                    self.update_shown();
                }
                ui.weak(match self.filter.show {
                    Show::GameFiles => {
                        let files = self.files.as_deref().unwrap_or_default();
                        files_text(self.shown_files.iter().map(|f| &files[*f]))
                    }
                    Show::Drives => counted(self.shown_media.iter().map(|(_, f)| f.len()).sum(), "package"),
                    Show::Runtimes => counted(self.shown.len(), "runtime"),
                    Show::Games | Show::Carts => counted(self.shown.len(), "game"),
                });
            });
        });
        if let Some(why) = &self.old_recipes {
            ui.add_space(8.0);
            ui.colored_label(WARN, format!("⚠ {why}"));
        }
        for problem in self.recipe_problems.iter().chain(&self.not_opened) {
            ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new(format!("⚠ {problem}")).color(WARN)).wrap());
        }
        if !self.missing_tools.is_empty() {
            ui.add_space(8.0);
            ui.colored_label(WARN, format!("⚠ Building some of the packages needs programs that aren't installed: {}", self.missing_tools.join(", ")));
        }
        ui.add_space(10.0);
    }

    // ---- list

    /// Moves the selection with the arrow, Page Up/Down, Home and End keys, also while searching
    fn navigate(&mut self, ctx: &egui::Context) {
        // elsewhere these keys are for the control in focus, or the dialog or menu that's open
        let focus = ctx.memory(|m| m.focused());
        let searching = focus == Some(search_id());
        let carts: Option<Vec<(String, String)>> = (self.filter.show == Show::Drives)
            .then(|| self.shown_media.iter().flat_map(|(u, files)| files.iter().map(move |f| (u.clone(), f.clone()))).collect());
        let by_file = self.filter.show == Show::GameFiles;
        let len = if by_file { self.file_groups.len() } else { carts.as_ref().map_or(self.shown.len(), Vec::len) };
        if self.dialog.is_some() || self.asking.is_some() || len == 0 || egui::Popup::is_any_open(ctx) || (focus.is_some() && !searching) {
            return;
        }
        let at = match &carts {
            _ if by_file => self.file_groups.iter().position(|g| Some(&g.of) == self.selected_files.as_ref()),
            Some(carts) => carts.iter().position(|c| Some(c) == self.selected_cart.as_ref()),
            _ => self.shown.iter().position(|g| Some(&self.games[*g].key) == self.selected.as_ref()),
        };
        let to = ctx.input_mut(|i| {
            let mut count = |key| i.count_and_consume_key(egui::Modifiers::NONE, key) as isize;
            let by = count(egui::Key::ArrowDown) - count(egui::Key::ArrowUp)
                + (count(egui::Key::PageDown) - count(egui::Key::PageUp)) * self.page as isize;
            // (in the search field these move the cursor)
            let (home, end) = if searching { (0, 0) } else { (count(egui::Key::Home), count(egui::Key::End)) };
            move_by(at, len, by, home > 0, end > 0)
        });
        if let Some(to) = to {
            match carts {
                _ if by_file => self.selected_files = Some(self.file_groups[to].of.clone()),
                Some(mut carts) => self.selected_cart = Some(carts.swap_remove(to)),
                _ => self.selected = Some(self.games[self.shown[to]].key.clone()),
            }
            self.reveal = true;
        }
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        if self.filter.show == Show::Drives {
            return self.media_list(ui);
        }
        if self.filter.show == Show::GameFiles {
            return self.file_list(ui);
        }
        if self.shown.is_empty() {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| {
                let unfiltered = self.filter.search.trim().is_empty() && self.filter.store.is_empty();
                ui.label(match self.filter.show {
                    Show::Carts if unfiltered => "The packages you build are listed here. Choose a game under “Games” to build its package.",
                    Show::Runtimes => "No runtimes match.",
                    _ => "No games match.",
                });
                if self.filter.show == Show::Games && !STORES.iter().any(|s| self.signed_in(s.0)) && self.refreshing.is_empty()
                    && ui.button("Sign in to a store…").clicked() {
                    self.dialog = Some(Dialog::Stores(None));
                }
            });
            return;
        }
        const GAP: f32 = 2.0;
        ui.spacing_mut().item_spacing.y = GAP;
        self.page = ((ui.available_height() / (ROW + GAP)) as usize).max(2) - 1;
        let reveal = std::mem::take(&mut self.reveal)
            .then(|| self.shown.iter().position(|g| Some(&self.games[*g].key) == self.selected.as_ref())).flatten();
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, self.shown.len(), |ui, rows| {
            if let Some(row) = reveal {
                // its place is known even if it isn't among the rows drawn
                let top = ui.max_rect().top() + (row as f32 - rows.start as f32) * (ROW + GAP);
                let rect = egui::Rect::from_min_size(egui::pos2(ui.max_rect().left(), top), vec2(1.0, ROW));
                ui.scroll_to_rect_animation(rect, None, egui::style::ScrollAnimation::none());
            }
            for row in rows {
                self.row(ui, self.shown[row]);
            }
        });
    }

    fn row(&mut self, ui: &mut egui::Ui, index: usize) {
        let game = &self.games[index];
        let selected = self.selected.as_ref() == Some(&game.key);
        let status = row_status(game, &self.recipes, &self.local, &self.on_media, &self.queue.jobs);
        let custom = game.recipes.iter().any(|r| self.recipes[*r].local.is_some());
        if draw_row(ui, selected, &game.title, icon_url(game, &self.recipes).as_deref(), (&subtitle(game, &self.recipes), custom), status, &mut self.icons).clicked() {
            self.selected = Some(game.key.clone());
        }
    }

    /// The carts on drives, with those on the same one together
    fn media_list(&mut self, ui: &mut egui::Ui) {
        let collection = match &self.collection {
            Ok(c) => c,
            Err(e) => {
                ui.colored_label(BAD, e);
                return;
            }
        };
        if self.shown_media.is_empty() {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| ui.label(if collection.media.is_empty() {
                "Packages you write to drives or burn to discs are listed here. Use “Check a cart…” to add the carts you already have."
            } else {
                "No packages match."
            }));
            return;
        }
        ui.spacing_mut().item_spacing.y = 2.0;
        self.page = ((ui.available_height() / (ROW + 2.0)) as usize).max(2) - 1;
        let reveal = std::mem::take(&mut self.reveal);
        let mut clicked = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (uuid, files) in &self.shown_media {
                let Some(medium) = collection.media.get(uuid) else { continue };
                let several = medium.files.keys().filter(|p| !p.ends_with(".kzr")).count() > 1;
                let mut rows = |ui: &mut egui::Ui| for path in files {
                    let Some(entry) = medium.files.get(path) else { continue };
                    let selected = self.selected_cart.as_ref().is_some_and(|(u, p)| u == uuid && p == path);
                    let mut below = build_title(entry);
                    if !several {
                        below += &format!("  ·  {}", medium_text(medium));
                    }
                    let icon = self.recipes.iter().filter(|r| entry.is_of(r)).find_map(Recipe::icon_url);
                    let row = draw_row(ui, selected, &entry.name, icon.as_deref(), (&below, false), cart_status(entry, &self.recipes, &self.checksums), &mut self.icons);
                    if row.clicked() {
                        clicked = Some((uuid.clone(), path.clone()));
                    }
                    if selected && reveal {
                        ui.scroll_to_rect_animation(row.rect, None, egui::style::ScrollAnimation::none());
                    }
                };
                if several {
                    ui.add_space(4.0);
                    card().inner_margin(6.0).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.label(RichText::new(&medium.name).strong().family(bold()));
                            ui.weak(size_text(medium.size));
                        });
                        rows(ui);
                    });
                    ui.add_space(4.0);
                } else {
                    rows(ui);
                }
            }
        });
        if clicked.is_some() {
            // clicking it again goes back to the whole history
            self.selected_cart = clicked.filter(|c| self.selected_cart.as_ref() != Some(c));
            self.forget = None;
        }
    }

    /// What was downloaded to make carts, by game
    fn file_list(&mut self, ui: &mut egui::Ui) {
        let Some(files) = &self.files else {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| ui.spinner());
            return;
        };
        if self.file_groups.is_empty() {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| ui.label(if files.is_empty() {
                "The files downloaded to build packages are kept and listed here."
            } else {
                "No files match."
            }));
            return;
        }
        const GAP: f32 = 2.0;
        ui.spacing_mut().item_spacing.y = GAP;
        self.page = ((ui.available_height() / (ROW + GAP)) as usize).max(2) - 1;
        let reveal = std::mem::take(&mut self.reveal)
            .then(|| self.file_groups.iter().position(|g| Some(&g.of) == self.selected_files.as_ref())).flatten();
        let mut clicked = None;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, self.file_groups.len(), |ui, rows| {
            if let Some(row) = reveal {
                let top = ui.max_rect().top() + (row as f32 - rows.start as f32) * (ROW + GAP);
                let rect = egui::Rect::from_min_size(egui::pos2(ui.max_rect().left(), top), vec2(1.0, ROW));
                ui.scroll_to_rect_animation(rect, None, egui::style::ScrollAnimation::none());
            }
            for row in rows {
                let group = &self.file_groups[row];
                let selected = self.selected_files.as_ref() == Some(&group.of);
                let mut recipes = group.files.iter().flat_map(|f| &files[*f].used_by);
                let icon = recipes.find_map(|r| self.recipes[*r].icon_url()).filter(|_| matches!(group.of, For::Game(_)));
                let size = size_text(group.size);
                let status = match group.files.iter().all(|f| files[*f].complete) {
                    true => (size.as_str(), Color32::from_gray(0xb0)),
                    false => (&*format!("Unfinished  ·  {size}"), WARN),
                };
                if draw_row(ui, selected, group_title(&group.of), icon.as_deref(), (&group_subtitle(group, files), false), status, &mut self.icons).clicked() {
                    clicked = Some(group.of.clone());
                }
            }
        });
        if clicked.is_some() {
            self.selected_files = clicked;
        }
    }

    /// Why carts can't be played now
    fn cannot_play(&self) -> Option<&'static str> {
        if self.kazeta { self.queue.cannot_play() } else { Some("Install Kazeta on this computer to play packages here") }
    }

    fn play(&mut self, recipe: usize, cart: PathBuf) {
        let recipe = self.recipes[recipe].clone();
        self.queue.play(format!("Play {}", describe(&recipe)), cart, recipe);
    }

    // ---- details

    fn details(&mut self, ui: &mut egui::Ui) {
        // the panel would shrink to what's in it, which can be nothing yet
        ui.set_min_width(ui.available_width());
        if self.filter.show == Show::Drives {
            return self.cart_details(ui);
        }
        if self.filter.show == Show::GameFiles {
            return self.file_details(ui);
        }
        let Some(game) = self.selected.as_ref().and_then(|k| self.games.iter().find(|g| g.key == *k)).cloned() else {
            ui.add_space(80.0);
            ui.vertical_centered(|ui| ui.weak(if self.filter.show == Show::Runtimes { "Select a runtime to see its details" } else { "Select a game to see its details" }));
            return;
        };
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
                paint_icon(ui.painter(), rect, &game.title, icon_url(&game, &self.recipes).as_deref(), &mut self.icons);
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(&game.title).size(TITLE).strong().family(bold())).wrap());
            });
            ui.add_space(6.0);
            if !game.is_runtime {
                self.owned(ui, &game);
                ui.add_space(6.0);
            }
            if game.recipes.is_empty() {
                ui.separator();
                ui.label("There's no recipe for this game yet, so Kazeta Creator can't build a package for it.");
                ui.add_space(4.0);
                let dir = local::dir();
                // one that was started, but can't be read or is for another game now
                let started = game.owned.iter().find(|o| local::file_for(&dir, o).exists());
                let copies: Vec<&catalog::Owned> = started.map_or(game.owned.iter().collect(), |o| vec![o]);
                wrapped_buttons(ui, |ui| for (i, o) in copies.iter().enumerate() {
                    let text = match started {
                        Some(_) => "Open recipe".into(),
                        None if copies.len() > 1 => format!("Create recipe ({})", store_title(&o.store)),
                        None => "Create recipe".to_string(),
                    };
                    let hint = "Opens the recipe in your text editor. Save it and come back here to build the package";
                    if ui.add_enabled(self.creating.is_none(), if i == 0 { primary(&text) } else { plain(&text) }).on_hover_text(hint).clicked() {
                        match started {
                            Some(_) => self.open(ui.ctx(), local::file_for(&dir, o)),
                            None => self.create_recipe(ui.ctx(), o),
                        }
                    }
                    if started.is_some() && ui.button("Delete recipe…").clicked() {
                        self.ask_to_delete_recipe(ui.ctx(), local::file_for(&dir, o));
                    }
                });
                if copies.iter().any(|o| self.creating.as_ref() == Some(&local::file_for(&dir, o))) {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Creating the recipe…");
                    });
                }
                ui.add_space(4.0);
                ui.hyperlink_to("How to create a recipe", local::HELP);
            }
            for r in &game.recipes {
                self.recipe(ui, &game, *r);
            }
        });
    }

    /// The package selected in the "Carts" tab, and what was written to drives before
    fn cart_details(&mut self, ui: &mut egui::Ui) {
        let Ok(collection) = &self.collection else { return };
        let mut forget = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(6.0);
            let found = self.selected_cart.as_ref().and_then(|(uuid, path)| {
                let medium = collection.media.get(uuid)?;
                Some((uuid, medium, path, medium.files.get(path)?))
            });
            if let Some((uuid, medium, path, entry)) = found {
                let recipe = self.recipes.iter().find(|r| entry.is_of(r));
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
                    paint_icon(ui.painter(), rect, &entry.name, recipe.and_then(Recipe::icon_url).as_deref(), &mut self.icons);
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(&entry.name).size(TITLE).strong().family(bold())).wrap());
                });
                ui.add_space(4.0);
                card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    cart_lines(ui, medium, path, entry, &self.recipes, &self.checksums);
                    ui.add_space(4.0);
                    let kind = if medium.is_disc { "disc" } else { "cart" };
                    if self.forget.as_ref() != Some(uuid) {
                        if ui.button(format!("Forget this {kind}…")).on_hover_text(format!("Takes it off the list, for a {kind} you no longer have or that was erased elsewhere")).clicked() {
                            self.forget = Some(uuid.clone());
                        }
                        return;
                    }
                    let others = medium.files.keys().filter(|p| !p.ends_with(".kzr") && *p != path).count();
                    ui.label(match others {
                        0 => format!("Forget this {kind}? The {kind} itself isn't changed."),
                        1 => format!("Forget this {kind}, with the other game on it? The {kind} itself isn't changed."),
                        n => format!("Forget this {kind}, with the {n} other games on it? The {kind} itself isn't changed."),
                    });
                    ui.horizontal(|ui| {
                        if ui.add(danger("Forget")).clicked() {
                            forget = Some(uuid.clone());
                        }
                        if ui.button("Cancel").clicked() {
                            self.forget = None;
                        }
                    });
                });
                ui.add_space(8.0);
            }
            // the selected game's, or everything
            let history: Vec<_> = collection.history.iter().rev().filter(|e| found.is_none_or(|(_, _, _, entry)| e.is_about(entry))).collect();
            if history.is_empty() && found.is_none() && !self.shown_media.is_empty() {
                ui.add_space(74.0);
                ui.vertical_centered(|ui| ui.weak("Select a package to see its details"));
            }
            if !history.is_empty() {
                egui::CollapsingHeader::new("History").default_open(true).show(ui, |ui| {
                    for e in history {
                        let of = if e.recipe.is_empty() { String::new() } else { format!(" ({})", origin(&e.recipe)) };
                        ui.add(egui::Label::new(format!("{}  {}{of} {} {} {}", date(e.time), e.name, e.action, if e.action == "erased" { "from" } else { "to" }, e.medium)).wrap())
                            .on_hover_text(format!("Checksum {}", e.hash));
                    }
                });
            }
        });
        if let Some(uuid) = forget {
            self.forget = None;
            self.change_collection(|c| { c.media.remove(&uuid); });
        }
    }

    /// Returns whether to delete it
    fn file(&self, ui: &mut egui::Ui, file: &SourceFile) -> bool {
        ui.add(egui::Label::new(RichText::new(file_title(file, &self.recipes)).strong().family(bold())).wrap());
        if !file.complete {
            ui.colored_label(WARN, "⚠ The download wasn't finished");
        }
        line(ui, "Size", &size_text(file.size));
        line(ui, "From", &file_origin(file));
        // which of the game's recipes, or which games
        let mut names: Vec<String> = file.used_by.iter().map(|r| describe(&self.recipes[*r])).collect();
        names.dedup();
        const MOST: usize = 5;
        if names.len() > MOST {
            let others = names.split_off(MOST - 1);
            names.push(format!("and {} others", others.len()));
        }
        for (i, name) in names.iter().enumerate() {
            line(ui, if i == 0 { "Used by" } else { "" }, name);
        }
        ui.button("Delete…").on_hover_text(format!("{}\nChanged {}", file.path.display(), date(file.time))).clicked()
    }

    /// The source files of the selected game, and deleting several at once
    fn file_details(&mut self, ui: &mut egui::Ui) {
        let Some(files) = &self.files else { return };
        let mut delete = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(6.0);
            if let Some(group) = self.file_groups.iter().find(|g| Some(&g.of) == self.selected_files.as_ref()) {
                let all = || group.files.iter().map(|f| &files[*f]);
                ui.add(egui::Label::new(RichText::new(group_title(&group.of)).size(TITLE).strong().family(bold())).wrap());
                button_row(ui, |ui| {
                    ui.label(files_text(all()));
                    if group.files.len() > 1 && ui.button("Delete all of these…").clicked() {
                        delete = Some(all().cloned().collect());
                    }
                });
                ui.add_space(4.0);
                for file in all() {
                    ui.push_id(&file.path, |ui| card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.file(ui, file) {
                            delete = Some(vec![file.clone()]);
                        }
                    }));
                }
                ui.add_space(8.0);
            }
            let unused: Vec<&SourceFile> = self.shown_files.iter().map(|f| &files[*f]).filter(|f| f.used_by.is_empty()).collect();
            if !unused.is_empty() && ui.button("Delete files no recipe uses…").on_hover_text(files_text(unused.iter().copied())).clicked() {
                delete = Some(unused.into_iter().cloned().collect());
            }
        });
        if let Some(files) = delete {
            self.dialog = Some(Dialog::DeleteFiles(DeleteFiles { files, deleting: false, error: None }));
        }
    }

    fn owned(&self, ui: &mut egui::Ui, game: &Game) {
        if game.owned.is_empty() {
            ui.weak("Not in your store libraries");
            return;
        }
        ui.label(RichText::new("In your libraries").strong().family(bold()));
        for o in &game.owned {
            let platforms: Vec<&str> = o.game.platforms.iter().map(|p| platform_title(p)).collect();
            // the store's title too when it's another one: it may be another edition or game
            let title = if catalog::norm(&o.game.title) == game.norm { String::new() } else { format!(" as “{}”", o.game.title) };
            ui.add(egui::Label::new(format!("{}{}  ·  {}", store_title(&o.store), title, platforms.join(", "))).wrap());
        }
    }

    fn recipe(&mut self, ui: &mut egui::Ui, game: &Game, index: usize) {
        let recipes = self.recipes.clone();
        let recipe = &recipes[index];
        let local = self.local[index].clone();
        let active = self.queue.jobs.iter().any(|j| j.is_active() && j.is_for(recipe));
        ui.add_space(4.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !recipe.is_runtime {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{}  ·  {}", store_title(&recipe.provider), platform_title(&recipe.platform))).strong().family(bold()).size(SUBTITLE));
                    if recipe.local.is_some() {
                        ui.colored_label(CUSTOM, CUSTOM_RECIPE);
                    }
                    if let Some(url) = store_page(recipe) {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.hyperlink_to("Store page", url));
                    }
                });
            }
            if let Some(file) = recipe.local.as_ref().filter(|_| !recipe.personal) {
                wrapped_buttons(ui, |ui| {
                    if ui.button("Edit recipe").on_hover_text(file.display().to_string()).clicked() {
                        self.open(ui.ctx(), file.clone());
                    }
                    if ui.button("Delete recipe…").clicked() {
                        self.ask_to_delete_recipe(ui.ctx(), file.clone());
                    }
                    ui.hyperlink_to("How to create a recipe", local::HELP);
                });
                if recipe.lacks_exec() {
                    ui.add(egui::Label::new(RichText::new("The recipe isn't finished: “exec” has to name the program that starts the game").color(WARN)).wrap());
                }
            }
            if let Some(base) = recipes::base_game(recipe, &recipes) {
                if recipe.is_answer() {
                    ui.add(egui::Label::new(format!("Goes with {}: put both packages on the same drive and play the game", base.name)).wrap());
                } else {
                    ui.add(egui::Label::new(format!("DLC for {}: put both packages on the same drive", base.name)).wrap());
                }
                if recipe.personal {
                    ui.add(egui::Label::new("Unlocks the DLC you own on Steam whose content is in the game's own files. Rebuild it after buying more.").wrap());
                }
            }
            let with: Vec<String> = recipes::answers(recipe, &recipes).iter().map(|r| format!("“{}”", r.name)).collect();
            if !with.is_empty() && !recipe.is_answer() {
                ui.add(egui::Label::new(format!("Goes with {}, built with what only you have, such as a CD key: put the packages on the same drive", with.join(" and "))).wrap());
            }
            let (on_disc, others): (Vec<&PathBuf>, Vec<&PathBuf>) = local.missing.iter().partition(|m| self.dirs.disc_source(recipe, m).is_some());
            let obtainable = has_library(&recipe.provider);
            let made: Vec<(&PathBuf, Option<&Unverified>)> = local.cart.iter().map(|c| (c, None)).chain(local.unverified.iter().map(|u| (&u.file, Some(u)))).collect();
            for (i, (cart, unverified)) in made.iter().enumerate() {
                let last = i + 1 == made.len();
                ui.push_id(cart, |ui| self.made(ui, index, cart, *unverified, active, last));
            }
            if self.filter.show == Show::Carts && !local.older.is_empty() {
                self.older(ui, recipe, &local.older);
            }
            if !made.is_empty() {
                // nothing to say about its files
            } else if recipe.personal && !self.signed_in(&recipe.provider) {
                ui.colored_label(WARN, "Sign in to Steam to see which DLC you own");
                if ui.button("Sign in…").clicked() {
                    self.dialog = Some(Dialog::Stores(None));
                }
            } else if recipe.personal {
                ui.label("Not built yet");
            } else if local.missing.is_empty() {
                ui.label(if recipe.is_runtime || recipe.is_own() { "Not built yet" } else { "The files are ready" });
            } else if obtainable && game.owns(recipe) {
                ui.label("The files will be downloaded");
            } else if obtainable && !self.signed_in(&recipe.provider) {
                ui.colored_label(WARN, format!("Sign in to {} to download the files", store_title(&recipe.provider)));
                if ui.button("Sign in…").clicked() {
                    self.dialog = Some(Dialog::Stores(None));
                }
            } else if obtainable {
                ui.colored_label(WARN, format!("Not in your {} library", store_title(&recipe.provider)));
            } else {
                if !on_disc.is_empty() {
                    ui.label("The files will be read from the game's disc: insert it in a CD or DVD drive");
                }
                if !others.is_empty() {
                    ui.colored_label(WARN, "Get these files yourself and put them here:");
                }
                for m in &others {
                    ui.add(egui::Label::new(RichText::new(m.display().to_string()).monospace().size(LOG)).wrap());
                }
            }
            if let Ok(collection) = &self.collection {
                for (medium, entry) in collection.of(recipe) {
                    let what = if medium.is_disc { "Burned to" } else if medium.is_flashed() { "Flashed to" } else { "On" };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{what} {}{}", medium.name, entry.written.map_or(String::new(), |t| format!(", {}", date(t)))))
                            .on_hover_text(&entry.hash);
                        standing(ui, entry, &recipes, &self.checksums);
                    });
                }
            }
            if active {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label("In progress, see “Tasks” below");
                });
            } else if made.is_empty() {
                wrapped_buttons(ui, |ui| self.build_buttons(ui, index));
            }
        });
    }

    /// The buttons that build a recipe's package, or only get its files
    fn build_buttons(&mut self, ui: &mut egui::Ui, index: usize) {
        let recipe = &self.recipes[index];
        let local = &self.local[index];
        let (on_disc, others): (Vec<&PathBuf>, Vec<&PathBuf>) = local.missing.iter().partition(|m| self.dirs.disc_source(recipe, m).is_some());
        let can_get = others.is_empty() || has_library(&recipe.provider);
        let button = if local.cart.is_some() || local.unverified.is_some() {
            plain("Rebuild")
        } else {
            primary(if recipe.is_runtime { "Build runtime" } else { "Build package" })
        };
        if ui.add_enabled(can_get && !recipe.lacks_exec(), button).clicked() {
            self.queue.add(format!("Build {}", describe(recipe)), Action::Make(recipe.clone()));
        }
        let only = if on_disc.is_empty() { "Fetch files" } else { "Only read the disc" };
        if !local.missing.is_empty() && can_get && ui.button(only).on_hover_text("Get the files now, to build the package later").clicked() {
            self.queue.add(format!("Download {}", describe(recipe)), Action::Download(recipe.clone()));
        }
        // the rest is about the files
        if self.filter.show == Show::Carts {
            return;
        }
        // to find what `exec` can start, when writing a recipe. (what isn't processed goes with another file)
        let archives: Vec<PathBuf> = recipe.sources.iter().filter(|s| recipe.local.is_some() && s.process != Some(false)).filter_map(|s| self.dirs.path(recipe, s))
            .filter(|p| p.is_file() && !local.missing.contains(p)).collect();
        for file in archives {
            if list_button(ui, &file) {
                self.dialog = Some(Dialog::Contents(Contents::of(file_name(&file), file, ui.ctx())));
            }
        }
        // a game's files are mostly in one place
        let mut folders: Vec<(PathBuf, PathBuf)> = Vec::new();
        // (an installer rather than its other parts)
        let (parts, whole): (Vec<&Source>, Vec<&Source>) = recipe.sources.iter().partition(|s| s.process == Some(false));
        for file in whole.into_iter().chain(parts).filter_map(|s| self.dirs.path(recipe, s)).filter(|p| p.exists()) {
            let folder = local::folder(&file).to_path_buf();
            if !folders.iter().any(|f| f.0 == folder) {
                folders.push((folder, file));
            }
        }
        for (folder, file) in folders {
            if ui.button("Show files").on_hover_text(format!("Open {}", folder.display())).clicked() {
                self.show_file(ui.ctx(), file);
            }
        }
    }

    /// A cart or runtime of a recipe that was made, with what can be done with it. `busy`: it may be about to be replaced.
    /// `rebuild`: with the buttons to build it again, which only one of a recipe's carts has
    fn made(&mut self, ui: &mut egui::Ui, index: usize, cart: &Path, unverified: Option<&Unverified>, busy: bool, rebuild: bool) {
        let recipes = self.recipes.clone();
        let recipe = &recipes[index];
        let size = fs::metadata(cart).map(|m| size_text(m.len())).unwrap_or_default();
        match unverified {
            None => ui.colored_label(GOOD, format!("✔ {} ({size})", if recipe.is_runtime { "Runtime available" } else { "Package built" })),
            Some(_) => ui.colored_label(WARN, format!("⚠ {} built, not verified ({size})", if recipe.is_runtime { "Runtime" } else { "Package" })),
        }.on_hover_text(cart.display().to_string());
        if let Some(u) = unverified {
            doubt(ui, recipe, u);
        }
        if busy {
            return;
        }
        // (the games' list is for building them)
        let is_package = !recipe.is_runtime && self.filter.show == Show::Carts;
        wrapped_buttons(ui, |ui| {
            if play::CAN_PLAY && is_package && !recipe.is_answer() {
                let refusal = self.cannot_play();
                if ui.add_enabled(refusal.is_none(), plain("Play")).on_disabled_hover_text(refusal.unwrap_or_default()).clicked() {
                    self.play(index, cart.into());
                }
            }
            if is_package {
                let write = if unverified.is_some() { plain("Write to drive…") } else { primary("Write to drive…") };
                if ui.add(write).clicked() {
                    self.dialog = Some(Dialog::Write(WriteTo {
                        recipe: index, cart: cart.into(), unverified: unverified.cloned(), drives: DriveList::default(), burners: None, way: Way::Copy, without: HashSet::new(),
                        drive: None, volume: None, with_runtime: true, eject: true, confirmed: false,
                    }));
                }
            }
            if matches!(self.filter.show, Show::Carts | Show::Runtimes) && ui.button("Contents…").on_hover_text("List the files in it").clicked() {
                self.dialog = Some(Dialog::Contents(Contents::of(describe(recipe), cart.into(), ui.ctx())));
            }
            if rebuild {
                self.build_buttons(ui, index);
            }
            if (is_package || recipe.is_runtime) && ui.button("Delete…").clicked() {
                let name = file_name(cart);
                self.dialog = Some(Dialog::Delete(Delete { title: describe(recipe), is_runtime: recipe.is_runtime, files: self.places.carts(&name), name, error: None }));
            }
        });
    }

    /// A recipe's older carts, which a newer one has replaced in the lists, to delete them
    fn older(&mut self, ui: &mut egui::Ui, recipe: &Recipe, carts: &[PathBuf]) {
        ui.add_space(6.0);
        ui.label(RichText::new("Older builds").strong().family(bold()));
        for cart in carts {
            let Ok(about) = fs::metadata(cart) else { continue };
            let time = about.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let name = file_name(cart);
            ui.push_id(cart, |ui| ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Delete…").clicked() {
                        self.dialog = Some(Dialog::Delete(Delete { title: describe(recipe), is_runtime: false, files: self.places.carts(&name), name: name.clone(), error: None }));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(format!("{name} ({}), {}", size_text(about.len()), date(time))).truncate()).on_hover_text(cart.display().to_string());
                    });
                });
            }));
        }
    }

    // ---- jobs

    fn jobs(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Tasks").strong().family(bold()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.queue.jobs.iter().any(|j| !j.is_active()) && ui.button("Clear finished").clicked() {
                    self.queue.jobs.retain(|j| j.is_active());
                    self.open_log = self.open_log.filter(|id| self.queue.jobs.iter().any(|j| j.id == *id));
                }
            });
        });
        let jobs = self.queue.jobs.clone();
        let log = jobs.iter().find(|j| Some(j.id) == self.open_log);
        let list_height = if log.is_some() { (ui.available_height() * 0.4).max(70.0) } else { ui.available_height() };
        egui::ScrollArea::vertical().id_salt("tasks").max_height(list_height).auto_shrink([false, log.is_some()]).show(ui, |ui| {
            for job in jobs.iter().rev() {
                self.job(ui, job);
            }
        });
        if let Some(job) = log {
            let lines = lock(&job.task.term).lines();
            egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(10.0).corner_radius(8.0).show(ui, |ui| {
                egui::ScrollArea::both().id_salt(("log", job.id)).auto_shrink(false).stick_to_bottom(true)
                    .show_rows(ui, LOG_LINE, lines.len(), |ui, rows| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for line in &lines[rows] {
                            let (rect, _) = ui.allocate_exact_size(vec2(line.chars().count() as f32 * LOG * 0.62, LOG_LINE), Sense::hover());
                            ui.put(rect, |ui: &mut egui::Ui| ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(line).monospace().size(LOG)).extend())
                            }).inner);
                        }
                    });
            });
        }
    }

    fn job(&mut self, ui: &mut egui::Ui, job: &Arc<Job>) {
        let state = lock(&job.state).clone();
        button_row(ui, |ui| {
            match &state {
                State::Queued => ui.weak("•"),
                State::Running => ui.add(egui::Spinner::new().size(15.0).color(ACCENT)),
                State::Done(_) => ui.colored_label(GOOD, "✔"),
                State::Unverified(_) => ui.colored_label(WARN, "⚠"),
                State::Failed(m) if m == "Cancelled" => ui.weak("•"),
                State::Failed(_) => ui.colored_label(BAD, "✖"),
            };
            ui.label(&job.title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if job.is_active() {
                    if job.task.is_cancelled() {
                        ui.weak("Stopping…");
                    } else if ui.button(if job.is_play() { "Stop" } else { "Cancel" }).clicked() {
                        if job.is_burning() {
                            self.dialog = Some(Dialog::StopBurning(job.clone()));
                        } else {
                            job.task.cancel();
                        }
                    }
                }
                let open = self.open_log == Some(job.id);
                if state != State::Queued && ui.selectable_label(open, "Log").clicked() {
                    self.open_log = (!open).then_some(job.id);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| match &state {
                    State::Queued => { ui.weak("Waiting"); }
                    State::Running if job.is_play() => { ui.weak("Playing"); }
                    State::Running => {
                        let line = lock(&job.task.term).lines().into_iter().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
                        if let Some(p) = job.progress() {
                            ui.add(egui::ProgressBar::new(p).desired_width(140.0).desired_height(8.0).fill(ACCENT));
                            // as wide for every number, so what follows stays in place
                            ui.allocate_ui_with_layout(vec2(40.0, ui.available_height()), Layout::right_to_left(Align::Center), |ui| {
                                ui.set_min_width(40.0);
                                ui.label(RichText::new(format!("{:.0}%", p * 100.0)).size(SMALL));
                            });
                        }
                        ui.add(egui::Label::new(RichText::new(line.trim()).weak().size(SMALL)).truncate());
                    }
                    State::Done(m) => { ui.add(egui::Label::new(RichText::new(m).weak()).truncate()); }
                    State::Unverified(m) => { ui.add(egui::Label::new(RichText::new(m).color(WARN)).truncate()).on_hover_text(m); }
                    State::Failed(m) if m == "Cancelled" => { ui.weak(m); }
                    State::Failed(m) => { ui.add(egui::Label::new(RichText::new(m).color(BAD)).truncate()).on_hover_text(m); }
                });
            });
        });
    }

    /// Asks in a popup what a job's command is waiting for
    fn ask(&mut self, ctx: &egui::Context) {
        let waiting = self.queue.jobs.iter().filter(|j| *lock(&j.state) == State::Running && !j.is_play() && !j.task.is_cancelled())
            .find_map(|j| Some((j.clone(), j.task.prompt()?)));
        let Some((job, prompt)) = waiting else {
            self.asking = None;
            self.answer.clear();
            return;
        };
        let since = match &self.asking {
            Some((id, asked, since)) if *id == job.id && *asked == prompt => *since,
            _ => {
                self.asking = Some((job.id, prompt.clone(), Instant::now()));
                self.answer.clear();
                return;
            }
        };
        // output that is only passing by can look like a question
        if since.elapsed() < Duration::from_millis(500) {
            return;
        }
        let steam = match &job.action {
            Action::Make(r) | Action::Download(r) if r.provider == "steam" => steam_question(&prompt, self.stores.steam_user().as_deref()),
            _ => None,
        };
        let frame = egui::Frame::window(&ctx.global_style()).inner_margin(24.0);
        egui::Modal::new(egui::Id::unique("question")).frame(frame).show(ctx, |ui| {
            ui.set_width(500.0);
            if let Some(question) = &steam {
                ui.heading("Sign in to Steam");
                ui.label(format!("Steam asks for this to download {}. It goes to steamcmd, Valve's own download program, which \
                    keeps the sign-in. Kazeta Creator doesn't store your password.", job.title));
                ui.add_space(8.0);
                ui.label(RichText::new(question).strong().family(bold()));
            } else {
                ui.heading(&job.title);
                ui.label(&prompt);
                if matches!(&job.action, Action::Make(r) if r.is_own()) {
                    ui.weak("It only goes in this package, and isn't kept anywhere else.");
                }
            }
            ui.horizontal(|ui| {
                answer_field(ui, &mut self.answer, &prompt, &job.task);
                if ui.button("Cancel").clicked() {
                    job.task.cancel();
                }
            });
        });
    }

    // ---- dialogs

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            self.ask(ctx);
            return;
        };
        let width = if matches!(dialog, Dialog::Quit | Dialog::Delete(_) | Dialog::DeleteRecipe(_) | Dialog::DeleteFiles(_) | Dialog::StopBurning(_)) { 500.0 } else { 660.0 };
        let frame = egui::Frame::window(&ctx.global_style()).inner_margin(24.0);
        let modal = egui::Modal::new(egui::Id::unique("dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(width);
            match &mut dialog {
                Dialog::Stores(login) => self.stores(ui, login),
                Dialog::Write(w) => self.write_to(ui, w),
                Dialog::Verify(v) => self.verify(ui, v),
                Dialog::Delete(d) => self.delete(ui, d),
                Dialog::DeleteRecipe(d) => self.delete_recipe(ui, d),
                Dialog::Contents(c) => contents_dialog(ui, c),
                Dialog::DeleteFiles(d) => self.delete_files(ui, d),
                Dialog::StopBurning(j) => self.stop_burning(ui, j),
                Dialog::Quit => self.quit(ui),
            }
        });
        // clicking outside doesn't close: a sign-in would be lost while copying a code from the browser
        let escape = modal.is_top_modal && !modal.any_popup_open && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if !modal.inner && !escape {
            // a button of the dialog may have opened another one
            if self.dialog.is_none() {
                self.dialog = Some(dialog);
            }
        } else if let Dialog::Stores(Some(Login { task: Some(task), .. })) = &dialog {
            task.cancel();
        }
    }

    /// Returns whether to close the dialog, as the other dialogs do
    fn stores(&mut self, ui: &mut egui::Ui, login: &mut Option<Login>) -> bool {
        ui.heading("Stores");
        let mut start = None;
        egui::Grid::new("stores").num_columns(3).spacing([16.0, 10.0]).show(ui, |ui| {
            for (store, title) in STORES {
                let status = self.status.get(store).cloned().unwrap_or_default();
                let library = self.libraries.get(store);
                ui.label(RichText::new(title).strong().family(bold()));
                ui.horizontal_wrapped(|ui| {
                    ui.set_width(444.0);
                    if let Some(e) = &status.error {
                        ui.add(egui::Label::new(RichText::new(e).color(WARN)).wrap());
                    } else if self.refreshing.contains(store) {
                        ui.label(if store == "steam" && library.is_none() {
                            "Listing games… (the first time takes a few minutes)"
                        } else {
                            "Listing games…"
                        });
                    } else if let Some(e) = library.and_then(|l| l.error.as_ref()).filter(|_| status.signed_in) {
                        ui.add(egui::Label::new(RichText::new(e).color(WARN)).wrap());
                    } else if status.signed_in {
                        ui.colored_label(GOOD, format!("Signed in, {}", counted(library.map_or(0, |l| l.games.len()), "game")));
                    } else {
                        ui.weak("Not signed in");
                    }
                });
                let label = if status.signed_in { "Sign in again" } else { "Sign in" };
                ui.allocate_ui_with_layout(vec2(124.0, 30.0), Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(status.error.is_none() && login.is_none(), plain(label)).clicked() {
                        start = Some(store);
                    }
                });
                ui.end_row();
            }
        });
        if let Some(store) = start {
            let mut l = Login { store, user: String::new(), task: None, result: Arc::default(), input: String::new() };
            if store != "steam" {
                self.start_login(ui.ctx(), &mut l);
            }
            *login = Some(l);
        }
        if let Some(l) = login {
            ui.separator();
            if self.login(ui, l) {
                *login = None;
            }
        }
        ui.separator();
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| ui.button("Close").clicked()).inner
    }

    fn start_login(&self, ctx: &egui::Context, login: &mut Login) {
        let task = Arc::new(Task::default());
        login.task = Some(task.clone());
        let (stores, store, user) = (self.stores.clone(), login.store, login.user.trim().to_string());
        let (result, ctx) = (login.result.clone(), ctx.clone());
        thread::spawn(move || {
            let r = stores.login(store, &user, &task, &|url| ctx.open_url(egui::OpenUrl::new_tab(url)));
            *lock(&result) = Some(r);
            ctx.request_repaint();
        });
    }

    /// Returns whether the sign-in is over
    fn login(&mut self, ui: &mut egui::Ui, login: &mut Login) -> bool {
        ui.label(RichText::new(format!("Sign in to {}", store_title(login.store))).strong().family(bold()));
        let Some(task) = login.task.clone() else {
            ui.label("Steam games are downloaded with steamcmd, Valve's own download program. It asks for your password and a Steam \
                Guard code next, and keeps the sign-in. Kazeta Creator doesn't store your password.");
            let mut go = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                ui.label("Steam account name:");
                let field = ui.add(egui::TextEdit::singleline(&mut login.user).desired_width(220.0));
                let ok = !login.user.trim().is_empty() && !login.user.trim().starts_with('+');
                go = ui.add_enabled(ok, primary("Continue")).clicked()
                    || (ok && field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                cancel = ui.button("Cancel").clicked();
            });
            if go {
                self.start_login(ui.ctx(), login);
            }
            return cancel;
        };
        ui.label(sign_in_help(login.store));
        let result = lock(&login.result).clone();
        let lines = lock(&task.term).lines();
        egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(10.0).corner_radius(8.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("login").max_height(130.0).min_scrolled_height(130.0).stick_to_bottom(true).show(ui, |ui| {
                for line in &lines {
                    ui.add(egui::Label::new(RichText::new(line).monospace().size(LOG)).wrap());
                }
            });
        });
        if let Some(url) = lines.iter().flat_map(|l| l.split_whitespace()).find(|w| w.starts_with("https://")) {
            ui.hyperlink_to("Open the sign-in page again", url);
        }
        match result {
            None => {
                let prompt = task.prompt();
                if let Some(question) = prompt.as_deref().filter(|_| login.store == "steam").and_then(|p| steam_question(p, Some(login.user.trim()))) {
                    ui.label(RichText::new(question).strong().family(bold()));
                }
                ui.horizontal(|ui| {
                    answer_field(ui, &mut login.input, prompt.as_deref().unwrap_or_default(), &task);
                    if ui.button("Cancel").clicked() {
                        task.cancel();
                    }
                });
                false
            }
            Some(Ok(())) => {
                let ctx = ui.ctx().clone();
                self.check_status(&ctx);
                self.refresh(&ctx, login.store);
                true
            }
            Some(Err(e)) => {
                ui.colored_label(BAD, if e == "Cancelled" { e } else { format!("The sign-in failed: {e}") });
                ui.button("OK").clicked()
            }
        }
    }

    fn look_for_drives(&self, ctx: &egui::Context, list: &mut DriveList) {
        if !list.waiting && list.asked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            list.asked = Some(Instant::now());
            list.waiting = true;
            self.background(ctx, || Message::Drives(media::drives(), media::burners()));
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn verify(&mut self, ui: &mut egui::Ui, w: &mut Verify) -> bool {
        self.look_for_drives(ui.ctx(), &mut w.drives);
        ui.heading("Check a cart");
        ui.label("Reads the packages and runtimes on an SD card or other drive and checks them for damage. Nothing on it is changed. What's on it is then listed under “Carts”.");
        ui.separator();
        let mut chosen = None;
        for d in w.drives.show(ui) {
            if d.volumes.is_empty() {
                ui.weak(format!("{} ({}) has nothing that can be read", d.name, size_text(d.size)));
            }
            for v in &d.volumes {
                let is_chosen = |c: &Option<(String, String)>| c.as_ref().is_some_and(|(drive, volume)| *drive == d.id && *volume == v.id);
                let text = if v.is_cart() {
                    format!("{}  ·  {}  ·  flashed cart", d.name, size_text(v.size))
                } else {
                    volume_text(d, v)
                };
                if ui.radio(is_chosen(&w.chosen), text).on_hover_text(format!("{} {}", d.name, d.device)).clicked() {
                    w.chosen = Some((d.id.clone(), v.id.clone()));
                }
                if is_chosen(&w.chosen) {
                    chosen = Some((d, v));
                }
            }
        }
        ui.separator();
        if chosen.is_some_and(|(_, v)| v.is_cart()) {
            ui.weak("Reading a flashed drive may ask for your password.");
        }
        if media::CAN_FLASH {
            ui.checkbox(&mut w.eject, "Unmount the drive when done, so it can be removed");
        }
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let mut close = false;
            if ui.add_enabled(chosen.is_some(), primary("Check")).clicked() && let Some((d, v)) = chosen {
                let name = if v.label.is_empty() || v.is_cart() { &d.name } else { &v.label };
                self.queue.add(format!("Check {name}"), Action::Verify { drive: d.clone(), volume: v.id.clone(), eject: w.eject });
                close = true;
            }
            close | ui.button("Cancel").clicked()
        }).inner
    }

    fn write_to(&mut self, ui: &mut egui::Ui, w: &mut WriteTo) -> bool {
        let recipes = self.recipes.clone();
        let recipe = &recipes[w.recipe];
        self.look_for_drives(ui.ctx(), &mut w.drives);

        let size = fs::metadata(&w.cart).map_or(0, |m| m.len());
        ui.heading(format!("Write {} to a drive", recipe.name));
        ui.weak(format!("{} ({})", w.cart.file_name().unwrap_or_default().to_string_lossy(), size_text(size)));
        if let Some(u) = &w.unverified {
            ui.colored_label(WARN, "⚠ This package is not verified and may not work");
            doubt(ui, recipe, u);
        }
        if media::CAN_FLASH {
            let before = w.way;
            ui.radio_value(&mut w.way, Way::Copy, "Copy: keeps what's on the drive, which can hold several games");
            // a flashed drive only holds the one cart
            let refusal = if recipe.extends.is_some() {
                Some("This is DLC, which needs its base game's package, and a flashed drive only holds the DLC. Copy the package instead: the base game can go on the same drive.".to_string())
            } else {
                recipe.runtime.as_ref().map(|name| format!("This game needs the {name} runtime, and a flashed drive only holds the game. Copy the package instead: the runtime can go on the same drive."))
            };
            let flash = ui.add_enabled_ui(refusal.is_none(), |ui| {
                ui.radio_value(&mut w.way, Way::Flash, "Flash: erases the drive, which then holds only this game")
            }).inner;
            if let Some(refusal) = refusal {
                flash.on_disabled_hover_text(refusal);
            }
            // (it stays while the drive is busy with a new disc)
            if w.burners.is_some() || w.way == Way::Burn {
                let refusal = if let Some(base) = recipes::base_game(recipe, &recipes) {
                    Some(format!("This goes with {}, and nothing can be added to a disc later. Burn that game instead: this can go on the same disc.", base.name))
                } else {
                    (!tools::is_installed(burn::TOOL)).then(|| format!("Burning needs the program {}, which isn't installed", burn::TOOL))
                };
                let burn = ui.add_enabled_ui(refusal.is_none(), |ui| {
                    ui.radio_value(&mut w.way, Way::Burn, "Burn: makes a CD, DVD or Blu-ray disc with this game")
                }).inner;
                if let Some(refusal) = refusal {
                    burn.on_disabled_hover_text(refusal);
                }
            }
            if before != w.way {
                w.confirmed = false;
            }
        }
        ui.separator();
        if w.way == Way::Burn {
            return self.burn(ui, w, recipe, size);
        }

        let drives = w.drives.show(ui);
        let was = (w.drive.clone(), w.volume.clone());
        let mut chosen: Option<(&Drive, Option<&Volume>)> = None;
        for d in drives {
            if w.way == Way::Flash {
                let on = w.drive.as_ref() == Some(&d.id);
                let labels: Vec<&str> = d.volumes.iter().map(|v| v.label.as_str()).filter(|l| !l.is_empty()).collect();
                let labels = if labels.is_empty() { String::new() } else { format!("  “{}”", labels.join("”, “")) };
                if ui.radio(on, format!("{}  ·  {}{labels}  ·  {}", d.name, size_text(d.size), d.device)).clicked() {
                    w.drive = Some(d.id.clone());
                }
                if w.drive.as_ref() == Some(&d.id) {
                    chosen = Some((d, None));
                }
                continue;
            }
            if d.volumes.is_empty() {
                ui.weak(format!("{} ({}) has no file system to copy to", d.name, size_text(d.size)));
            }
            for v in &d.volumes {
                let on = w.volume.as_ref() == Some(&v.id) && w.drive.as_ref() == Some(&d.id);
                if ui.radio(on, volume_text(d, v)).on_hover_text(format!("{} {}", d.name, d.device)).clicked() {
                    (w.drive, w.volume) = (Some(d.id.clone()), Some(v.id.clone()));
                }
                if w.volume.as_ref() == Some(&v.id) && w.drive.as_ref() == Some(&d.id) {
                    chosen = Some((d, Some(v)));
                }
            }
        }
        if was != (w.drive.clone(), w.volume.clone()) {
            w.confirmed = false;
        }
        ui.separator();

        let mut problem = None;
        let mut runtime = None;
        if let Some(name) = &recipe.runtime {
            runtime = self.places.runtime(name);
            let on_drive = chosen.and_then(|c| c.1).and_then(|v| v.mount.as_deref())
                .map(|m| media::runtimes_on(m, name)).filter(|r| !r.is_empty());
            if let Some(found) = on_drive {
                // Kazeta doesn't choose between several versions, so never add a second one
                if found.len() > 1 {
                    ui.colored_label(WARN, format!("The drive has several versions of the {name} runtime. Kazeta only uses it when there's one: remove the older ones."));
                } else {
                    ui.label(format!("The drive already has the runtime this game needs ({})", file_name(&found[0])));
                }
                runtime = None;
            } else if let Some(file) = &runtime {
                if self.local.iter().any(|l| l.unverified.as_ref().is_some_and(|u| u.file == *file)) {
                    ui.colored_label(WARN, format!("⚠ {} is not verified", file_name(file)));
                }
                ui.checkbox(&mut w.with_runtime, format!("Also copy the runtime it needs, {} (you can leave it out if the console has it)", file_name(file)));
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("This game needs the {name} runtime on the drive or the console."));
                    ui.hyperlink_to("Get runtimes", RUNTIMES_PAGE);
                });
            }
        }
        if let Some((d, v)) = chosen {
            if w.way == Way::Flash {
                for m in d.volumes.iter().filter_map(|v| self.collection.as_ref().ok()?.media.get(&v.uuid)) {
                    ui.colored_label(WARN, if m.is_flashed() {
                        format!("⚠ This is your {} cart", medium_title(m))
                    } else {
                        let carts: Vec<&str> = m.files.iter().filter(|(p, _)| !p.ends_with(".kzr")).map(|(_, e)| e.name.as_str()).collect();
                        format!("⚠ This drive holds {}", carts.join(", "))
                    });
                }
                if size > d.size {
                    problem = Some(format!("The package is larger than {}", d.name));
                } else {
                    ui.checkbox(&mut w.confirmed, RichText::new(format!("Erase everything on {} ({}, {})", d.name, size_text(d.size), d.device)).color(BAD));
                }
            } else if let Some(v) = v {
                let total = size + runtime.as_ref().filter(|_| w.with_runtime).and_then(|r| fs::metadata(r).ok()).map_or(0, |m| m.len());
                if v.free.is_some_and(|f| f < total) {
                    problem = Some(format!("Not enough space: {} needed", size_text(total)));
                } else if media::max_file_size(&v.fs).is_some_and(|m| size > m) {
                    problem = Some("The package is larger than 4 GB, which the drive's FAT32 file system can't hold".into());
                }
                if media::CAN_FLASH {
                    ui.checkbox(&mut w.eject, "Unmount the drive when done, so it can be removed");
                }
            }
        }
        if let Some(p) = &problem {
            ui.colored_label(BAD, p);
        }

        let ready = problem.is_none() && chosen.is_some() && (w.way != Way::Flash || w.confirmed);
        let mut close = false;
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let button = if w.way == Way::Flash {
                danger("Erase and flash")
            } else {
                primary("Copy")
            };
            if ui.add_enabled(ready, button).clicked() && let Some((drive, volume)) = chosen {
                let (cart, hash, drive) = (w.cart.clone(), match &w.unverified {
                    // its own hash still tells whether the file was damaged since
                    Some(u) => u.hash.clone(),
                    None => recipe.hash.clone(),
                }, drive.clone());
                let (title, action) = match volume {
                    None => (format!("Flash {} to {}", recipe.name, drive.name), Action::Flash { recipe: recipe.clone(), cart, hash, drive }),
                    Some(v) => (format!("Copy {} to {}", recipe.name, if v.label.is_empty() { &drive.name } else { &v.label }), Action::Copy {
                        recipe: recipe.clone(), cart, hash, runtime: runtime.filter(|_| w.with_runtime), volume: v.id.clone(), eject: w.eject, drive,
                    }),
                };
                self.queue.add(title, action);
                close = true;
            }
            close |= ui.button("Cancel").clicked();
        });
        close
    }

    /// The part of `write_to` about discs. `size` is the cart's
    fn burn(&mut self, ui: &mut egui::Ui, w: &mut WriteTo, recipe: &Recipe, size: u64) -> bool {
        let recipes = self.recipes.clone();
        let mut chosen = None;
        for b in w.burners.iter().flatten() {
            let state = if b.blank { "blank".into() } else if b.label.is_empty() { "used, can be erased".into() } else { format!("“{}”, can be erased", b.label) };
            // the only one doesn't have to be chosen
            if w.drive.is_none() && w.burners.as_ref().is_some_and(|b| b.len() == 1) {
                w.drive = Some(b.id.clone());
            }
            if ui.radio(w.drive.as_ref() == Some(&b.id), format!("{}  ·  {state}  ·  {}", b.kind.name, b.name)).on_hover_text(b.device.display().to_string()).clicked() {
                w.drive = Some(b.id.clone());
                w.confirmed = false;
            }
            if w.drive.as_ref() == Some(&b.id) {
                chosen = Some(b.clone());
            }
        }
        if chosen.is_none() {
            // it was taken out, or was a drive to copy to
            (w.drive, w.confirmed) = (None, false);
        }
        if w.burners.as_ref().is_none_or(Vec::is_empty) {
            ui.label("Insert a blank or rewritable disc.");
        }
        ui.separator();

        let hash = |r: &Recipe, u: Option<&Unverified>| u.map_or(r.hash.clone(), |u| u.hash.clone());
        let mut files = vec![burn::Item { recipe: Some(recipe.clone()), file: w.cart.clone(), hash: hash(recipe, w.unverified.as_ref()) }];
        // nothing can be added to the disc later
        for (i, r) in recipes.iter().enumerate() {
            let (local, of) = (&self.local[i], recipes::base_game(r, &recipes));
            let Some(file) = local.unverified.as_ref().map(|u| &u.file).or(local.cart.as_ref()).filter(|_| of.is_some_and(|b| b.full_id() == recipe.full_id())) else { continue };
            let mut with = !w.without.contains(&i);
            if ui.checkbox(&mut with, format!("Also burn {}{}", r.name, if local.unverified.is_some() { " (not verified)" } else { "" })).changed() {
                if with { w.without.remove(&i); } else { w.without.insert(i); }
            }
            if with {
                files.push(burn::Item { recipe: Some(r.clone()), file: file.clone(), hash: hash(r, local.unverified.as_ref()) });
            }
        }
        if let Some(name) = &recipe.runtime {
            if let Some(file) = self.places.runtime(name) {
                if self.local.iter().any(|l| l.unverified.as_ref().is_some_and(|u| u.file == file)) {
                    ui.colored_label(WARN, format!("⚠ {} is not verified", file_name(&file)));
                }
                ui.checkbox(&mut w.with_runtime, format!("Also burn the runtime it needs, {} (you can leave it out if the console has it)", file_name(&file)));
                if w.with_runtime {
                    files.push(burn::Item { recipe: None, file, hash: None });
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("This game needs the {name} runtime on the disc or the console."));
                    ui.hyperlink_to("Get runtimes", RUNTIMES_PAGE);
                });
            }
        }
        let total = size + files[1..].iter().filter_map(|f| fs::metadata(&f.file).ok()).map(|m| m.len()).sum::<u64>();
        let mut fits = true;
        if let Some(b) = &chosen {
            if burn::space_for(total) > b.kind.size {
                fits = b.kind.may_be_larger;
                if fits {
                    ui.colored_label(WARN, format!("{} are needed: this only fits on a {} with more than one layer", size_text(total), b.kind.name));
                } else {
                    ui.colored_label(BAD, burn::too_large(total, b.kind.size));
                }
            } else {
                ui.label(format!("{} of {} used", size_text(total), size_text(b.kind.size)));
            }
            if !b.kind.rewritable {
                ui.weak(format!("A {} can be burned once: nothing can be added later, and cancelling makes it unusable.", b.kind.name));
            } else if !b.blank {
                if let Some(m) = self.collection.as_ref().ok().and_then(|c| c.media.get(&b.uuid)) {
                    let carts: Vec<&str> = m.files.iter().filter(|(p, _)| !p.ends_with(".kzr")).map(|(_, e)| e.name.as_str()).collect();
                    ui.colored_label(WARN, format!("⚠ This disc holds {}", carts.join(", ")));
                }
                if fits {
                    ui.checkbox(&mut w.confirmed, RichText::new(format!("Erase everything on this {}", b.kind.name)).color(BAD));
                }
            }
        }
        let erases = chosen.as_ref().is_some_and(|b| !b.blank);
        let mut close = false;
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let button = if erases { danger("Erase and burn") } else { primary("Burn") };
            if ui.add_enabled(chosen.is_some() && fits && (!erases || w.confirmed), button).clicked() && let Some(disc) = chosen {
                self.queue.add(format!("Burn {} to a {}", recipe.name, disc.kind.name), Action::Burn { recipe: recipe.clone(), files, disc });
                close = true;
            }
            close |= ui.button("Cancel").clicked();
        });
        close
    }

    /// Asks before stopping to burn a disc
    fn stop_burning(&mut self, ui: &mut egui::Ui, job: &Job) -> bool {
        ui.heading("Stop burning?");
        ui.label("A disc that can only be burned once can't be used after that. A rewritable one can be burned again.");
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let stop = ui.add(danger("Stop burning")).clicked();
            if stop {
                job.task.cancel();
            }
            stop | ui.button("Keep burning").clicked() | !job.is_active()
        }).inner
    }

    fn delete(&mut self, ui: &mut egui::Ui, d: &mut Delete) -> bool {
        ui.heading(if d.is_runtime { format!("Delete {}?", d.title) } else { format!("Delete the package of {}?", d.title) });
        for file in &d.files {
            let size = fs::metadata(file).map(|m| size_text(m.len())).unwrap_or_default();
            ui.add(egui::Label::new(format!("{} ({size})", file.display())).wrap());
        }
        if d.is_runtime {
            ui.add(egui::Label::new("Games that need it can't be played on this computer without it. The files it was built from, saves and copies on drives are kept.").wrap());
        } else {
            ui.label("The files it was built from, the game's saves and copies on drives are kept.");
        }
        let in_use = self.queue.jobs.iter().any(|j| j.is_active() && j.uses(&d.name, &self.recipes));
        if in_use {
            ui.colored_label(WARN, if d.is_runtime { "A task is using this runtime." } else { "A task is using this package." });
        }
        if let Some(e) = &d.error {
            ui.colored_label(BAD, e);
        }
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let mut close = false;
            if ui.add_enabled(!in_use, danger("Delete")).clicked() {
                d.error = d.files.iter().filter(|f| f.exists())
                    .find_map(|f| fs::remove_file(f).err().map(|e| format!("{}: {e}", f.display())));
                self.check_files();
                self.update_shown();
                close = d.error.is_none();
            }
            close | ui.button("Cancel").clicked()
        }).inner
    }

    fn ask_to_delete_recipe(&mut self, ctx: &egui::Context, file: PathBuf) {
        let inside: Vec<usize> = (0..self.recipes.len()).filter(|r| self.recipes[*r].local.as_ref() == Some(&file)).collect();
        let packages = Builds::load(&self.places.builds).carts_of(&self.places.all(), &self.recipes, &inside).into_iter()
            .map(|p| (fs::metadata(&p).map_or(0, |m| m.len()), p)).map(|(size, p)| (p, size)).collect();
        let (sender, listing) = mpsc::channel();
        let (dirs, recipes, ctx) = (self.dirs.clone(), self.recipes.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = sender.send(sources::only_used_by(sources::list(&dirs, &recipes), &inside));
            ctx.request_repaint();
        });
        self.dialog = Some(Dialog::DeleteRecipe(DeleteRecipe {
            file, listing: Some(listing), downloads: Vec::new(), with_downloads: false, packages, with_packages: false, deleting: false, error: None,
        }));
    }

    fn delete_recipe(&mut self, ui: &mut egui::Ui, d: &mut DeleteRecipe) -> bool {
        if let Some(files) = d.listing.as_ref().and_then(|l| l.try_recv().ok()) {
            (d.downloads, d.listing) = (files, None);
        }
        let recipes = self.recipes.clone();
        let inside: Vec<&Recipe> = recipes.iter().filter(|r| r.local.as_ref() == Some(&d.file)).collect();
        ui.heading("Delete this custom recipe?");
        ui.add(egui::Label::new(d.file.display().to_string()).wrap());
        let names: Vec<String> = inside.iter().filter(|r| !r.personal).map(|r| describe(r)).collect();
        if names.len() > 1 {
            ui.add(egui::Label::new(RichText::new(format!("This file has {} recipes: {}", names.len(), names.join(", "))).color(WARN)).wrap());
        }
        if !d.packages.is_empty() {
            let size = size_text(d.packages.iter().map(|p| p.1).sum());
            let text = match d.packages.len() {
                1 => format!("Also delete the package built with it ({size})"),
                n => format!("Also delete the {n} packages built with it ({size})"),
            };
            let names: Vec<String> = d.packages.iter().map(|p| p.0.display().to_string()).collect();
            ui.add_enabled(!d.deleting, egui::Checkbox::new(&mut d.with_packages, text))
                .on_hover_text(format!("{}\n\nWithout the recipe, packages are no longer listed here. Saves and copies on drives are kept", names.join("\n")));
        }
        if d.listing.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Looking for its downloaded files");
            });
        } else if !d.downloads.is_empty() {
            let names: Vec<String> = d.downloads.iter().map(|f| file_title(f, &recipes)).collect();
            ui.add_enabled(!d.deleting, egui::Checkbox::new(&mut d.with_downloads, format!("Also delete its downloaded files ({})", files_text(&d.downloads))))
                .on_hover_text(names.join("\n"));
        }
        let in_use = self.queue.jobs.iter().any(|j| j.is_active() && inside.iter().any(|r| j.needs_files_of(r, &recipes)));
        let is_used = |p: &PathBuf| self.queue.jobs.iter().any(|j| j.is_active() && j.uses(&file_name(p), &recipes));
        let package_in_use = d.with_packages && d.packages.iter().any(|p| is_used(&p.0));
        if in_use {
            ui.colored_label(WARN, "A task is using this recipe.");
        } else if package_in_use {
            ui.colored_label(WARN, "A task is using this package.");
        }
        if let Some(e) = &d.error {
            ui.colored_label(BAD, e);
        }
        if d.deleting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Deleting…");
            });
            return false;
        }
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if ui.add_enabled(!in_use && !package_in_use, danger("Delete")).clicked() {
                let packages: Vec<PathBuf> = d.packages.iter().filter(|_| d.with_packages).map(|p| p.0.clone()).collect();
                let (file, downloads) = (d.file.clone(), if d.with_downloads { d.downloads.clone() } else { Vec::new() });
                self.background(ui.ctx(), move || {
                    // the others are deleted even if one can't be. The recipe stays then, to try again
                    let remove = |file: &PathBuf| match fs::remove_file(file) {
                        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", file.display())),
                        _ => Ok(()),
                    };
                    let mut errors: Vec<String> = downloads.iter().filter(|f| f.path.exists()).filter_map(|f| sources::delete(f).err()).collect();
                    errors.extend(packages.iter().filter_map(|p| remove(p).err()));
                    Message::RecipeDeleted(errors.into_iter().next().map_or(Ok(()), Err).and_then(|_| remove(&file)))
                });
                (d.deleting, d.error) = (true, None);
            }
            ui.button("Cancel").clicked()
        }).inner
    }

    fn delete_files(&mut self, ui: &mut egui::Ui, d: &mut DeleteFiles) -> bool {
        let (used, free): (Vec<&SourceFile>, Vec<&SourceFile>) = d.files.iter().partition(|f| self.in_use(f));
        match &d.files[..] {
            [one] => ui.heading(format!("Delete {} ({})?", file_title(one, &self.recipes), size_text(one.size))),
            all => ui.heading(format!("Delete {}?", files_text(all))),
        };
        const MOST: usize = 8;
        if d.files.len() > 1 {
            for f in d.files.iter().take(MOST) {
                ui.add(egui::Label::new(format!("{} ({})", file_title(f, &self.recipes), size_text(f.size))).truncate());
            }
            if d.files.len() > MOST {
                ui.weak(format!("and {} others", d.files.len() - MOST));
            }
        }
        ui.label("The packages you built are kept. To rebuild them, these files have to be downloaded or read from the disc again.");
        if d.files.iter().any(|f| f.store.as_deref().is_some_and(|s| s != sources::DISC) && !f.used_by.is_empty()) {
            ui.colored_label(WARN, "Stores usually only offer a game's current version. If the recipe was made with an older one, you may not be able to get it again.");
        }
        if !used.is_empty() {
            ui.colored_label(WARN, if free.is_empty() { "A task is using this.".into() } else { format!("Tasks are using {}, which will stay.", files_text(used)) });
        }
        if let Some(e) = &d.error {
            ui.colored_label(BAD, e);
        }
        if d.deleting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Deleting…");
            });
            return false;
        }
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if ui.add_enabled(!free.is_empty(), danger("Delete")).clicked() {
                let files: Vec<SourceFile> = free.into_iter().cloned().collect();
                self.background(ui.ctx(), move || {
                    // the others are deleted even if one can't be
                    let errors: Vec<String> = files.iter().filter_map(|f| sources::delete(f).err()).collect();
                    Message::FilesDeleted(errors.into_iter().next().map_or(Ok(()), Err))
                });
                (d.deleting, d.error) = (true, None);
            }
            ui.button("Cancel").clicked()
        }).inner
    }

    fn quit(&mut self, ui: &mut egui::Ui) -> bool {
        ui.heading("Tasks are still running");
        let playing = self.queue.jobs.iter().any(|j| j.is_active() && j.is_play());
        ui.label(if playing {
            "Quitting stops them, and the game being played: save your progress first. Unfinished downloads and packages have to be started again."
        } else {
            "Quitting stops them. Unfinished downloads and packages have to be started again."
        });
        if self.queue.jobs.iter().any(|j| j.is_burning()) {
            ui.colored_label(WARN, "A disc is being burned. If it can only be burned once, it can't be used after stopping.");
        }
        if self.quitting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Stopping…");
            });
            return false;
        }
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if ui.button("Stop and quit").clicked() {
                self.quitting = true;
                self.queue.jobs.iter().for_each(|j| j.task.cancel());
            }
            ui.add(primary("Keep running")).clicked()
        }).inner
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive();
        self.icons.update(&ctx);
        // files may have been added or removed meanwhile
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused {
            self.own_files_changed = true;
            self.check_files();
            self.update_shown();
        }
        self.was_focused = focused;
        // (dialogs have indexes of the recipes)
        if self.own_files_changed && self.dialog.is_none() {
            self.own_files_changed = false;
            self.reload_recipes();
        }
        self.look_for_files(&ctx);

        if ctx.input(|i| i.viewport().close_requested()) && self.queue.is_active() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::Quit);
        } else if self.quitting && !self.queue.is_active() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let signing_in = matches!(&self.dialog, Some(Dialog::Stores(Some(l))) if l.task.is_some());
        if self.queue.jobs.iter().any(|j| j.is_active() && !j.is_play()) || signing_in {
            ctx.request_repaint_after(Duration::from_millis(150)); // progress and output
        } else if self.queue.is_active() {
            ctx.request_repaint_after(Duration::from_secs(1)); // leaves the computer to the game
        }

        self.navigate(&ctx);
        let frame = |fill, x, y| Frame::new().fill(fill).inner_margin(Margin::symmetric(x, y));
        egui::Panel::top("top").frame(frame(PANEL, 14, 0)).show(ui, |ui| self.top_bar(ui));
        if !self.queue.jobs.is_empty() {
            // a panel remembers its size: one of its own when there's a log to show
            let (id, size) = if self.open_log.is_some() { ("jobs with log", 340.0) } else { ("jobs", 150.0) };
            egui::Panel::bottom(id).frame(frame(PANEL, 14, 6)).resizable(true).default_size(size).min_size(80.0)
                .show(ui, |ui| self.jobs(ui));
        }
        egui::Panel::right("details").frame(frame(PANEL, 16, 10)).resizable(true).default_size(480.0).min_size(360.0).show(ui, |ui| self.details(ui));
        egui::CentralPanel::default().frame(frame(BACK, 10, 8)).show(ui, |ui| self.list(ui));
        self.dialogs(&ctx);
    }
}

// ---- pieces

fn search_id() -> egui::Id {
    egui::Id::unique("search")
}

/// Where the keys move the selection to in a list, None if they don't
fn move_by(at: Option<usize>, len: usize, by: isize, home: bool, end: bool) -> Option<usize> {
    match at {
        _ if home => Some(0),
        _ if end => Some(len - 1),
        _ if by == 0 => None,
        // nothing selected, or a game the filter hides
        None => Some(0),
        Some(at) => Some(at.saturating_add_signed(by).min(len - 1)),
    }
}

/// A button, colored if it's what to do next or can't be undone
struct Button<'a> {
    text: &'a str,
    /// Normal, and with the pointer over it
    fill: Option<[Color32; 2]>,
}

impl egui::Widget for Button<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let Some([normal, hovered]) = self.fill else { return ui.button(self.text) };
        // (not in a `scope`, which wouldn't wrap to the next line)
        let before = ui.visuals().widgets.clone();
        let w = &mut ui.visuals_mut().widgets;
        for (w, fill) in [(&mut w.inactive, normal), (&mut w.hovered, hovered), (&mut w.active, normal)] {
            (w.weak_bg_fill, w.bg_stroke) = (fill, Stroke::new(1.0, hovered));
        }
        let response = ui.button(RichText::new(self.text).color(Color32::WHITE).family(bold()));
        ui.visuals_mut().widgets = before;
        response
    }
}

fn plain(text: &str) -> Button<'_> {
    Button { text, fill: None }
}

fn primary(text: &str) -> Button<'_> {
    Button { text, fill: Some([Color32::from_rgb(0x0f, 0x74, 0x99), Color32::from_rgb(0x15, 0x8d, 0xb8)]) }
}

fn danger(text: &str) -> Button<'_> {
    Button { text, fill: Some([Color32::from_rgb(0xa8, 0x2c, 0x34), Color32::from_rgb(0xc4, 0x3a, 0x43)]) }
}

/// Buttons in a row; those there's no room for go to the next one, whole
fn wrapped_buttons(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        content(ui);
    });
}

/// A line with buttons after other things. It's as high as those from the start, or what's before them is
/// placed higher
fn button_row(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    let height = ui.text_style_height(&TextStyle::Button) + 2.0 * ui.spacing().button_padding.y;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), height), Layout::left_to_right(Align::Center), content);
}

/// A button to list what's in an installer or archive, for files that are one
fn list_button(ui: &mut egui::Ui, file: &Path) -> bool {
    let text = if archives::is_installer(file) { "Installer contents…" } else { "Archive contents…" };
    archives::can_list(file) && ui.button(text).on_hover_text(format!("List the files in {}", file_name(file))).clicked()
}

fn card() -> Frame {
    Frame::new().fill(CARD).stroke(Stroke::new(1.0, BORDER)).corner_radius(10.0).inner_margin(14.0)
}

fn tab(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(label.into(), FontId::new(16.0, bold()), Color32::PLACEHOLDER);
    let (rect, place) = ui.allocate_exact_size(vec2(galley.size().x + 8.0, TABS), Sense::hover());
    // the space between tabs can be clicked too
    let response = ui.interact(rect.expand2(vec2(ui.spacing().item_spacing.x / 2.0, 0.0)), place.id.with("tab"), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label));
    let color = if selected { BRIGHT } else if response.hovered() || response.has_focus() { TEXT } else { DIM };
    let line = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - 3.0), rect.max);
    if selected {
        ui.painter().rect_filled(line, 1.5, ACCENT);
    } else if response.has_focus() {
        ui.painter().rect_filled(line, 1.5, DIM);
    }
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    response
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn volume_text(drive: &Drive, volume: &Volume) -> String {
    let label = if volume.label.is_empty() { &drive.name } else { &volume.label };
    let space = volume.free.map_or(size_text(volume.size), |f| format!("{} free of {}", size_text(f), size_text(volume.size)));
    format!("{label}  ·  {space}  ·  {}", volume.fs)
}

fn describe(recipe: &Recipe) -> String {
    if recipe.is_runtime {
        return recipe.name.clone();
    }
    format!("{} ({}, {})", recipe.name, store_title(&recipe.provider), platform_title(&recipe.platform))
}

/// What steamcmd asks for when it signs in, None if it's something else
fn steam_question(prompt: &str, user: Option<&str>) -> Option<String> {
    let prompt = prompt.to_lowercase();
    let account = user.map(|u| format!(" for the account {u}")).unwrap_or_default();
    if prompt.contains("password") {
        Some(format!("Steam password{account}:"))
    } else if ["steam guard", "two-factor", "code"].iter().any(|t| prompt.contains(t)) {
        Some(format!("Steam Guard code{account}:"))
    } else {
        None
    }
}

/// An answer to a command's question, hidden when it asks for a password
fn answer_field(ui: &mut egui::Ui, text: &mut String, prompt: &str, task: &Task) {
    let secret = prompt.to_lowercase().contains("password");
    let field = ui.add(egui::TextEdit::singleline(text).password(secret).desired_width(300.0));
    // (before taking the focus back, which Enter takes away)
    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if ui.memory(|m| m.focused().is_none()) {
        field.request_focus();
    }
    if (ui.add(primary("Send")).clicked() || enter) && !text.trim().is_empty() {
        task.answer(text.trim());
        text.clear();
        field.request_focus();
    }
}

fn icon_url(game: &Game, recipes: &[Recipe]) -> Option<String> {
    game.recipes.iter().find_map(|r| recipes[*r].icon_url())
}

impl Contents {
    fn of(title: String, file: PathBuf, ctx: &egui::Context) -> Contents {
        // (it takes milliseconds for a cart, but large archives have to be read whole)
        let (sender, reading) = mpsc::channel();
        let (image, ctx) = (file.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = sender.send(contents::list(&image));
            ctx.request_repaint();
        });
        Contents { title, file, reading: Some(reading), entries: Ok(Vec::new()), open: HashSet::new(), search: String::new(), shown: Vec::new() }
    }

    fn update(&mut self) {
        let entries = self.entries.as_deref().unwrap_or_default();
        self.shown = contents::shown(entries, &self.open, &self.search.trim().to_lowercase());
    }
}

/// Lists the files in a cart. Returns whether to close it
fn contents_dialog(ui: &mut egui::Ui, c: &mut Contents) -> bool {
    if let Some(entries) = c.reading.as_ref().and_then(|r| r.try_recv().ok()) {
        (c.entries, c.reading) = (entries, None);
        c.update();
    }
    ui.heading(format!("Contents of {}", c.title));
    if c.title != file_name(&c.file) {
        ui.weak(file_name(&c.file)).on_hover_text(c.file.display().to_string());
    }
    ui.add_space(4.0);
    match &c.entries {
        Err(e) => { ui.add(egui::Label::new(RichText::new(e).color(BAD)).wrap()); }
        Ok(_) if c.reading.is_some() => { ui.spinner(); }
        Ok(entries) => {
            let (count, size) = contents::total(entries);
            let mut changed = ui.horizontal(|ui| {
                let changed = ui.add(egui::TextEdit::singleline(&mut c.search).hint_text("Search files").desired_width(220.0)).changed();
                ui.weak(format!("{count} files, {} unpacked", contents::size_text(size)));
                changed
            }).inner;
            let searching = !c.search.trim().is_empty();
            let height = (ui.ctx().content_rect().height() - 260.0).clamp(120.0, 460.0);
            const LINE: f32 = 25.0;
            let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 2.0);
            egui::ScrollArea::vertical().auto_shrink(false).max_height(height).show_rows(ui, LINE, c.shown.len(), |ui, rows| {
                for row in rows {
                    let e = &entries[c.shown[row]];
                    if file_row(ui, LINE, e, c.open.contains(&e.path), searching).clicked() && e.is_directory() {
                        if !c.open.remove(&e.path) {
                            c.open.insert(e.path.clone());
                        }
                        changed = true;
                    }
                }
                if c.shown.is_empty() {
                    ui.label(if searching { "No files match." } else { "There are no files in it." });
                }
            });
            ui.spacing_mut().item_spacing.y = spacing;
            if changed {
                c.update();
            }
        }
    }
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| ui.button("Close").clicked()).inner
}

/// A file or directory, with its size at the right. `whole`: show its path instead of its name
fn file_row(ui: &mut egui::Ui, height: f32, e: &contents::Entry, open: bool, whole: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), if e.is_directory() { Sense::click() } else { Sense::hover() });
    let (name, indent) = if whole { (e.path.as_str(), 0.0) } else { (e.name(), e.depth() as f32 * 18.0) };
    response.widget_info(|| if e.is_directory() {
        egui::WidgetInfo::selected(egui::Role::DisclosureTriangle, true, open, name)
    } else {
        egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{name}, {}", contents::size_text(e.size)))
    });
    let painter = ui.painter_at(rect);
    if response.hovered() {
        painter.rect_filled(rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let (font, weak) = (FontId::proportional(15.0), Color32::from_gray(0x98));
    let info = match &e.kind {
        Kind::Directory(1) => format!("1 file, {}", contents::size_text(e.size)),
        Kind::Directory(n) => format!("{n} files, {}", contents::size_text(e.size)),
        Kind::File => contents::size_text(e.size),
        Kind::Link(_) => "link".into(),
        Kind::Other => "device".into(),
    };
    // (room for the scroll bar)
    let info = painter.text(rect.right_center() - vec2(14.0, 0.0), Align2::RIGHT_CENTER, info, font.clone(), weak);
    let left = rect.left() + 6.0 + indent;
    if e.is_directory() {
        painter.text(egui::pos2(left, rect.center().y), Align2::LEFT_CENTER, if open { "⏷" } else { "⏵" }, font.clone(), weak);
    }
    let painter = painter.with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(info.left() - 8.0, rect.max.y)));
    painter.text(egui::pos2(left + if whole { 0.0 } else { 18.0 }, rect.center().y), Align2::LEFT_CENTER, name, font, Color32::from_gray(0xf0));
    let more = if let Kind::Link(to) = &e.kind { format!("{} → {to}", e.path) } else { e.path.clone() };
    response.on_hover_text(more)
}

const CUSTOM_RECIPE: &str = "Custom recipe";

/// A row of a list: icon, title with a line below, which can end with a mark for the user's own recipes, and a
/// status at the right
fn draw_row(ui: &mut egui::Ui, selected: bool, title: &str, icon: Option<&str>, (below, custom): (&str, bool), (label, color): (&str, Color32), icons: &mut Icons) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    response.widget_info(|| {
        let label = if custom { format!("{title}, {CUSTOM_RECIPE}") } else { title.into() };
        egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, label)
    });
    let painter = ui.painter_at(rect);
    if selected {
        painter.rect(rect, 9.0, Color32::from_rgb(0x16, 0x34, 0x44), Stroke::new(1.0, Color32::from_rgb(0x1f, 0x6a, 0x86)), egui::StrokeKind::Inside);
    } else if response.hovered() {
        painter.rect_filled(rect, 9.0, CARD);
    }

    let place = egui::Rect::from_min_size(rect.min + Vec2::splat((ROW - 32.0) / 2.0), Vec2::splat(32.0));
    paint_icon(&painter, place, title, icon, icons);

    // what's worth noticing is colored, and stands out in a pill
    let galley = painter.layout_no_wrap(label.into(), FontId::proportional(13.5), color);
    let pill = if color.r() == color.g() { 0.0 } else { 10.0 };
    let status = Align2::RIGHT_CENTER.anchor_size(rect.right_center() - vec2(12.0, 0.0), galley.size() + vec2(2.0 * pill, 8.0));
    if pill > 0.0 && !label.is_empty() {
        painter.rect_filled(status, status.height() / 2.0, color.gamma_multiply(0.13));
    }
    painter.galley(status.min + vec2(pill, 4.0), galley, color);
    let left = place.right() + 12.0;
    let painter = painter.with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(status.left() - 8.0, rect.max.y)));
    painter.text(egui::pos2(left, rect.center().y - 1.0), Align2::LEFT_BOTTOM, title, FontId::proportional(16.0), BRIGHT);
    let below = painter.layout_no_wrap(below.into(), FontId::proportional(13.5), if selected { TEXT } else { DIM });
    let (at, right) = (egui::pos2(left, rect.center().y + 3.0), painter.clip_rect().right());
    if custom {
        // the text before it is cut off when there's no room for both
        let mark = painter.layout_no_wrap(CUSTOM_RECIPE.into(), FontId::proportional(13.5), CUSTOM);
        let x = (left + below.size().x + 10.0).min(right - mark.size().x).max(left);
        painter.with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(x - 6.0, rect.max.y))).galley(at, below, DIM);
        painter.galley(egui::pos2(x, at.y), mark, CUSTOM);
    } else {
        painter.galley(at, below, DIM);
    }
    response
}

/// Where an icon is drawn in the space for it: at the largest multiple of its size, in the screen's pixels, that fits
fn icon_rect(space: egui::Rect, pixels_per_point: f32) -> egui::Rect {
    let size = icons::SIZE as f32;
    let size = size * (space.width() * pixels_per_point / size + 0.01).floor().max(1.0);
    let min = (space.center() * pixels_per_point - Vec2::splat(size / 2.0)).round();
    egui::Rect::from_min_size(min / pixels_per_point, Vec2::splat(size / pixels_per_point))
}

fn paint_icon(painter: &egui::Painter, rect: egui::Rect, title: &str, url: Option<&str>, icons: &mut Icons) {
    let texture = url.and_then(|url| icons.get(url));
    if let Some(texture) = texture {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        let rect = icon_rect(rect, painter.ctx().pixels_per_point());
        painter.image(texture, rect, uv, Color32::WHITE);
        // black icons would be lost on the background
        painter.rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::from_white_alpha(20)), egui::StrokeKind::Outside);
        return;
    }
    // no icon: the first letter, on a color of its own
    let hue = xxhash_rust::xxh3::xxh3_64(catalog::norm(title).as_bytes()) as u8 as f32 / 255.0;
    painter.rect_filled(rect, 7.0, egui::ecolor::Hsva::new(hue, 0.45, 0.09, 1.0));
    let letter = title.chars().find(|c| c.is_alphanumeric()).unwrap_or('?').to_uppercase().to_string();
    painter.text(rect.center(), Align2::CENTER_CENTER, letter, FontId::new(rect.height() * 0.45, bold()), egui::ecolor::Hsva::new(hue, 0.3, 0.6, 1.0).into());
}

/// The stores and platforms of a game: of its recipes, else of the library
fn subtitle(game: &Game, recipes: &[Recipe]) -> String {
    if game.is_runtime {
        return recipes[game.recipes[0]].id.clone();
    }
    let mut stores: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    if game.recipes.is_empty() {
        for o in &game.owned {
            stores.entry(store_title(&o.store)).or_default();
        }
    }
    for r in &game.recipes {
        stores.entry(store_title(&recipes[*r].provider)).or_default().push(platform_title(&recipes[*r].platform));
    }
    let parts: Vec<String> = stores.into_iter()
        .map(|(s, p)| if p.is_empty() { s.to_string() } else { format!("{s} ({})", p.join(", ")) }).collect();
    parts.join(", ")
}

fn row_status(game: &Game, recipes: &[Recipe], local: &[Local], on_media: &[Option<Standing>], jobs: &[Arc<Job>]) -> (&'static str, Color32) {
    let any = |f: &dyn Fn(usize) -> bool| game.recipes.iter().any(|r| f(*r));
    if any(&|r| jobs.iter().any(|j| j.is_active() && j.is_for(&recipes[r]))) {
        ("In progress", ACCENT)
    } else if any(&|r| on_media[r] == Some(Standing::Outdated)) {
        ("⚠ Outdated on a drive", WARN)
    } else if any(&|r| local[r].cart.is_some()) {
        (if game.is_runtime { "✔ Available" } else { "✔ Package built" }, GOOD)
    } else if any(&|r| local[r].unverified.is_some()) {
        ("⚠ Not verified", WARN)
    } else if game.is_runtime {
        ("Not built yet", Color32::from_gray(0xb0))
    } else if game.recipes.is_empty() {
        ("No recipe", Color32::from_gray(0x70))
    } else if any(&|r| game.owns(&recipes[r])) {
        ("Has recipe · owned", ACCENT)
    } else {
        ("Has recipe", Color32::from_gray(0xb0))
    }
}

/// A flashed card goes by its game's name
fn medium_title(medium: &Medium) -> String {
    medium.files.get(FLASHED).map_or(&medium.name, |e| &e.name).clone()
}

/// Which of its game's builds a cart is
fn build_title(entry: &Entry) -> String {
    match entry.recipe.split(':').collect::<Vec<_>>()[..] {
        [_, store, platform, ..] => format!("{} ({})", store_title(store), platform_title(platform)),
        _ => "Store not known".into(),
    }
}

/// The store and platform in a recipe's full id
fn origin(recipe: &str) -> String {
    match recipe.split(':').collect::<Vec<_>>()[..] {
        [_, store, platform, ..] => format!("{}, {}", store_title(store), platform_title(platform)),
        _ => recipe.into(),
    }
}

/// How a cart on a drive compares with its recipe's
fn standing(ui: &mut egui::Ui, entry: &Entry, recipes: &[Recipe], checksums: &Checksums) {
    let (text, color) = cart_status(entry, recipes, checksums);
    let label = ui.colored_label(color, text);
    if is_damaged(entry) {
        return;
    }
    match entry.standing(recipes, checksums) {
        Standing::Current | Standing::Unknown => {}
        Standing::Unverified => { label.on_hover_text("It isn't the package the recipe was tested with, or the recipe has no checksum yet"); }
        Standing::Outdated => { label.on_hover_text("An older version: the recipe has changed since and builds a different package now"); }
    }
}

fn cart_status(entry: &Entry, recipes: &[Recipe], checksums: &Checksums) -> (&'static str, Color32) {
    if is_damaged(entry) {
        return ("✖ Damaged", BAD);
    }
    match entry.standing(recipes, checksums) {
        Standing::Current => ("✔ Up to date", GOOD),
        Standing::Unknown => ("No recipe known", Color32::from_gray(0xb0)),
        Standing::Unverified => ("⚠ Not verified", WARN),
        Standing::Outdated => ("⚠ Outdated", WARN),
    }
}

fn is_damaged(entry: &Entry) -> bool {
    entry.checked.as_ref().is_some_and(|c| c.outcome == Outcome::Damaged)
}

fn medium_text(medium: &Medium) -> String {
    format!("{} ({}, {})", medium.name, size_text(medium.size), if medium.is_disc { "burned" } else if medium.is_flashed() { "flashed" } else { "copied" })
}

/// A name with its value
fn line(ui: &mut egui::Ui, name: &str, value: &str) {
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(80.0, 0.0), Layout::left_to_right(Align::Min), |ui| {
            ui.set_min_width(80.0);
            ui.weak(name);
        });
        ui.add(egui::Label::new(value).wrap());
    });
}

/// Icons' names on Steam's servers don't tell anything
fn file_title(file: &SourceFile, recipes: &[Recipe]) -> String {
    match file.used_by.first() {
        Some(r) if file.is_icon => format!("{} icon", recipes[*r].name),
        _ => file.name.clone(),
    }
}

/// The store or web address a source file is from
fn file_origin(file: &SourceFile) -> String {
    match (&file.store, &file.platform) {
        (Some(store), Some(platform)) => format!("{} ({})", store_title(store), platform_title(platform)),
        (Some(store), None) => store_title(store).into(),
        _ => file.url.clone().unwrap_or("The web".into()),
    }
}

fn group_title(group: &For) -> &str {
    match group {
        For::Game(name) => name,
        For::Several => "Used by multiple recipes",
        For::Nothing => "Not used by any recipe",
    }
}

/// "1 game", "2 games"
fn counted(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

/// How many files a group has, and the stores they're from
fn group_subtitle(group: &Group, files: &[SourceFile]) -> String {
    let count = group.files.len();
    let mut parts = vec![counted(count, "file")];
    let mut stores: Vec<String> = group.files.iter().map(|f| &files[*f]).filter(|f| f.store.is_some()).map(file_origin).collect();
    stores.sort();
    stores.dedup();
    if !stores.is_empty() {
        parts.push(stores.join(", "));
    }
    parts.join("  ·  ")
}

/// How many files there are, and their size
fn files_text<'a>(files: impl IntoIterator<Item = &'a SourceFile>) -> String {
    let (count, size) = files.into_iter().fold((0, 0), |(n, size), f| (n + 1, size + f.size));
    format!("{}, {}", counted(count, "file"), size_text(size))
}

/// What's known of a cart on a drive
fn cart_lines(ui: &mut egui::Ui, medium: &Medium, path: &str, entry: &Entry, recipes: &[Recipe], checksums: &Checksums) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(build_title(entry)).strong().family(bold()).size(SUBTITLE));
        standing(ui, entry, recipes, checksums);
    });
    let mut line = |name: &str, value: &str| line(ui, name, value);
    line(if medium.is_disc { "Disc" } else { "Drive" }, &medium_text(medium));
    if path != FLASHED {
        line("File", path);
    }
    if let Some(runtime) = &entry.runtime {
        let on_drive = medium.files.iter().find(|(p, _)| p.rsplit('/').next() == Some(runtime)).map(|(_, e)| e);
        let state = match on_drive {
            Some(e) if is_damaged(e) => ", damaged",
            Some(e) if e.standing(recipes, checksums) == Standing::Outdated => ", outdated",
            _ => "",
        };
        line("Runtime", &format!("{runtime}, on the {}{state}", if medium.is_disc { "disc" } else { "drive" }));
    } else if let Some(name) = recipes.iter().find(|r| entry.is_of(r)).and_then(|r| r.runtime.as_ref()) {
        line("Runtime", &format!("{name}, needed on the console"));
    }
    if let Some(time) = entry.written {
        line("Written", &date(time));
    }
    if let Some(check) = &entry.checked {
        let outcome = match check.outcome {
            Outcome::Intact => "no damage found",
            Outcome::Unknown => "can't tell whether it's damaged",
            Outcome::Damaged => "damaged",
        };
        line("Checked", &format!("{}, {outcome}", date(check.time)));
    }
    if let Some((found, _)) = checksums.find(&entry.hash, recipes) {
        line("Version", &match &found.mark {
            Mark::Withdrawn(reason) => format!("{}, which has a known problem: {reason}", found.since),
            _ => found.since.clone(),
        });
    }
    line("Checksum", &entry.hash);
    if entry.standing(recipes, checksums) == Standing::Outdated {
        for r in recipes.iter().filter(|r| entry.is_of(r)) {
            line("Expected", r.hash.as_deref().unwrap_or("no checksum"));
        }
    }
}

/// Why a cart isn't verified, with the hashes
fn doubt(ui: &mut egui::Ui, recipe: &Recipe, unverified: &Unverified) {
    if recipe.hash.is_some() {
        ui.add(egui::Label::new("Its checksum differs from the recipe's: the files may be another version.").wrap());
    }
    let mut line = |name: &str, hash: &str| ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{name:<10}")).monospace().size(LOG).weak());
        ui.label(RichText::new(hash).monospace().size(LOG));
    });
    line("Expected:", recipe.hash.as_deref().unwrap_or("no checksum"));
    line("Actual:", &unverified.hash_text());
}

fn store_page(recipe: &Recipe) -> Option<String> {
    let query: String = recipe.name.bytes()
        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    Some(match recipe.provider.as_str() {
        "steam" => match &recipe.steam_app_id {
            Some(id) => format!("https://store.steampowered.com/app/{id}"),
            None => format!("https://store.steampowered.com/search/?term={query}"),
        },
        "gog" => format!("https://www.gog.com/en/games?query={query}"),
        "epic" => format!("https://store.epicgames.com/en-US/browse?q={query}"),
        "itch" => format!("https://itch.io/search?q={query}"),
        "humble" => format!("https://www.humblebundle.com/store/search?search={query}"),
        _ => return None,
    })
}

fn library_cache() -> PathBuf {
    cache_dir().join("ui-libraries.json")
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_steam_asks() {
        assert_eq!(steam_question("password:", Some("me")).unwrap(), "Steam password for the account me:");
        assert_eq!(steam_question("Steam Guard code:", None).unwrap(), "Steam Guard code:");
        assert_eq!(steam_question("Two-factor code:", None).unwrap(), "Steam Guard code:");
        assert_eq!(steam_question("Checking:", None), None);
    }

    #[test]
    fn draws_icons_at_whole_multiples() {
        for (space, scale, shown) in [(32.0, 1.0, 32.0), (32.0, 1.25, 32.0), (32.0, 1.5, 32.0), (32.0, 2.0, 64.0), (64.0, 1.0, 64.0), (64.0, 1.5, 96.0), (24.0, 1.0, 32.0)] {
            let rect = icon_rect(egui::Rect::from_min_size(egui::pos2(10.3, 7.7), Vec2::splat(space)), scale) * scale;
            assert!((rect.width() - shown).abs() < 0.01, "{space} at {scale}: {}", rect.width());
            assert!((rect.min - rect.min.round()).length() < 0.01);
        }
    }

    #[test]
    fn moves_the_selection() {
        let go = |at, by| move_by(at, 10, by, false, false);
        assert_eq!((go(Some(3), 1), go(Some(3), -8), go(Some(3), 20)), (Some(4), Some(0), Some(9)));
        assert_eq!((go(None, 1), go(None, -1), go(None, 0), go(Some(3), 0)), (Some(0), Some(0), None, None));
        assert_eq!((move_by(Some(3), 10, 0, true, false), move_by(None, 10, 0, false, true)), (Some(0), Some(9)));
    }
}
