//! The volume of every player. Players forget it when they are switched off.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A player that was never used before could be connected to a power amplifier.
pub const FIRST_VOLUME: u32 = 50;

#[derive(Default, Clone, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    players: HashMap<String, Entry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    volume: u32,
}

pub struct Volumes {
    path: Option<PathBuf>,
    file: Arc<Mutex<File>>,
    saving: Arc<AtomicBool>,
}

impl Volumes {
    pub fn load(path: Option<PathBuf>) -> Self {
        let file = path
            .as_deref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { path, file: Arc::new(Mutex::new(file)), saving: Arc::default() }
    }

    pub fn get(&self, id: &str) -> u32 {
        let file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.players.get(id).map_or(FIRST_VOLUME, |e| e.volume.min(100))
    }

    /// Saved a moment later, because a slider sends many values. Needs a Tokio runtime.
    pub fn set(&self, id: &str, volume: u32) {
        self.file.lock().unwrap_or_else(|e| e.into_inner()).players.insert(id.to_string(), Entry { volume });
        let Some(path) = self.path.clone() else { return };
        if self.saving.swap(true, Ordering::SeqCst) {
            return;
        }
        let (file, saving) = (self.file.clone(), self.saving.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            saving.store(false, Ordering::SeqCst);
            let snapshot = file.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Err(e) = save(&path, &snapshot) {
                tracing::warn!("[SlimProto] The volume could not be saved: {e}");
            }
        });
    }
}

fn save(path: &Path, file: &File) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(file)?)?;
    std::fs::rename(&tmp, path)
}
