//! Game icons, from the recipes' icon sources: downloaded when first shown, then kept in the cache.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::command::lock;

/// Twice the size shown, for high-density screens
const SIZE: u32 = 72;
const MAX_BYTES: u64 = 8 << 20;

pub struct Icons {
    /// None while loading, or when there is none
    textures: HashMap<String, Option<egui::TextureHandle>>,
    wanted: mpsc::Sender<String>,
    loaded: mpsc::Receiver<(String, egui::ColorImage)>,
}

impl Icons {
    pub fn new(ctx: &egui::Context, cache: PathBuf) -> Icons {
        let (wanted, queue) = mpsc::channel::<String>();
        let (done, loaded) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build());
        for _ in 0..4 {
            let (queue, done, cache, ctx, agent) = (queue.clone(), done.clone(), cache.clone(), ctx.clone(), agent.clone());
            thread::spawn(move || loop {
                let Ok(url) = lock(&queue).recv() else { return };
                if let Some(image) = load(&agent, &cache, &url) {
                    if done.send((url, image)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Icons { textures: HashMap::new(), wanted, loaded }
    }

    /// Takes in the icons loaded since the last frame
    pub fn update(&mut self, ctx: &egui::Context) {
        while let Ok((url, image)) = self.loaded.try_recv() {
            let texture = ctx.load_texture(&url, image, egui::TextureOptions::LINEAR);
            self.textures.insert(url, Some(texture));
        }
    }

    pub fn get(&mut self, url: &str) -> Option<egui::TextureId> {
        if !self.textures.contains_key(url) {
            self.textures.insert(url.to_string(), None);
            let _ = self.wanted.send(url.to_string());
        }
        self.textures[url].as_ref().map(|t| t.id())
    }
}

fn load(agent: &ureq::Agent, cache: &Path, url: &str) -> Option<egui::ColorImage> {
    let file = cache.join(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(url.as_bytes())));
    let bytes = fs::read(&file).ok().or_else(|| {
        let mut bytes = Vec::new();
        agent.get(url).call().ok()?.into_body().into_reader().take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
        let _ = fs::create_dir_all(cache).and_then(|_| fs::write(&file, &bytes));
        Some(bytes)
    })?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    // small icons are pixel art, or look like it: keep them sharp
    let filter = if image.width() <= 32 { image::imageops::FilterType::Nearest } else { image::imageops::FilterType::Lanczos3 };
    let image = image.resize(SIZE, SIZE, filter).into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}
