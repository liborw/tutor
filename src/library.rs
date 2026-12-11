use crate::sources::{load_json, save_json};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Library {
    pub projects: BTreeSet<PathBuf>,
}

impl Library {
    pub fn load(data: &Path) -> Result<Self> {
        load_json(&data.join("library.json"))
    }

    pub fn track_project(data: &Path, project: &Path) -> Result<()> {
        if !Self::load(data)?.projects.contains(project) {
            Self::change(data, |library| library.projects.insert(project.to_owned()))?;
        }
        Ok(())
    }

    fn change(data: &Path, update: impl FnOnce(&mut Self) -> bool) -> Result<()> {
        fs::create_dir_all(data)?;
        // Lock a separate file because library.json is replaced atomically.
        let guard = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(data.join("library.lock"))?;
        guard.lock().context("Locking the skill library")?;
        let mut library = Self::load(data)?;
        if update(&mut library) {
            save_json(&data.join("library.json"), &library)?;
        }
        Ok(())
    }
}
