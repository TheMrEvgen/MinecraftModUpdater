//! Иконки модов: скачивание и расшифровка в фоновых потоках, готовые картинки — в поток окна.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use mmu_core::config;
use mmu_core::modrinth;
use slint::{Rgba8Pixel, SharedPixelBuffer};

const SIZE: u32 = 96;
const WORKERS: usize = 4;

pub struct Job {
    pub project_id: String,
    pub url: String,
}

/// Готовая иконка (пиксели можно передавать между потоками, `slint::Image` — нет).
pub type Done = Box<dyn Fn(String, Option<SharedPixelBuffer<Rgba8Pixel>>) + Send + Sync>;

fn decode(bytes: &[u8]) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let image = image::load_from_memory(bytes).ok()?;
    let thumb = image.thumbnail(SIZE, SIZE).to_rgba8();
    let (w, h) = thumb.dimensions();
    Some(SharedPixelBuffer::clone_from_slice(thumb.as_raw(), w, h))
}

/// Запускает потоки загрузки и возвращает канал для заданий.
pub fn start(done: Done) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    let done = Arc::new(done);
    let cache: PathBuf = config::cache_dir().join("icons");
    for _ in 0..WORKERS {
        let rx = rx.clone();
        let done = done.clone();
        let cache = cache.clone();
        std::thread::spawn(move || {
            let agent = ureq::AgentBuilder::new()
                .user_agent(&modrinth::user_agent())
                .timeout(std::time::Duration::from_secs(20))
                .build();
            loop {
                let job = match rx.lock().unwrap().recv() {
                    Ok(job) => job,
                    Err(_) => break,
                };
                let pixels = mmu_core::ops::icon_bytes(&agent, &cache, &job.project_id, &job.url)
                    .ok()
                    .and_then(|bytes| decode(&bytes));
                done(job.project_id, pixels);
            }
        });
    }
    tx
}
