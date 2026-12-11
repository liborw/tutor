use crate::{
    package,
    sources::{self, Repo, Sources},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub repo: String,
    pub url: String,
    pub path: String,
}

impl Origin {
    pub fn id(&self) -> String {
        format!("{}:{}", self.repo, self.path)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pin {
    pub source: Origin,
    pub revision: String,
    pub digest: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Lock {
    skills: BTreeMap<String, Pin>,
}

pub struct Skill {
    pub pin: Pin,
    pub text: String,
    directory: PathBuf,
}

pub struct Catalog {
    pub repos: Vec<Repo>,
    pub skills: Vec<Skill>,
    pub warnings: Vec<String>,
}

impl Catalog {
    pub fn find(&self, source: &Origin) -> Option<&Skill> {
        self.skills.iter().find(|skill| &skill.pin.source == source)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Local {
    Clean,
    Modified,
    Missing,
    Untracked,
}

impl Local {
    pub fn label(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Modified => "local changes",
            Self::Missing => "missing locally",
            Self::Untracked => "untracked",
        }
    }
}

pub struct Installed {
    pub name: String,
    pub pin: Option<Pin>,
    pub local: Local,
    pub text: String,
}

impl Installed {
    pub fn status(&self, catalog: &Catalog) -> String {
        let local = self.local.label();
        let Some(pin) = &self.pin else {
            return local.into();
        };
        let upstream = match catalog.find(&pin.source) {
            Some(skill) if skill.pin.digest == pin.digest => "upstream unchanged",
            Some(_) => "upstream changed",
            None => "source unavailable",
        };
        format!("{local} · {upstream}")
    }
}

pub struct Manager {
    project: PathBuf,
    pub sources: Sources,
}

impl Manager {
    pub fn new(project: PathBuf, data: PathBuf) -> Result<Self> {
        let project = project
            .canonicalize()
            .with_context(|| format!("Opening project {}", project.display()))?;
        ensure!(project.is_dir(), "Project must be a directory");
        Ok(Self {
            project,
            sources: Sources::new(data),
        })
    }

    pub fn catalog(&self) -> Result<Catalog> {
        let repos = self.sources.list()?;
        let mut catalog = Catalog {
            repos,
            skills: vec![],
            warnings: vec![],
        };
        for repo in &catalog.repos {
            let root = self.sources.checkout(repo);
            let revision = match self.sources.revision(repo) {
                Ok(rev) => rev,
                Err(error) => {
                    catalog.warnings.push(format!("{}: {error:#}", repo.name));
                    continue;
                }
            };
            for entry in package::walk(&root) {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        catalog.warnings.push(format!("{}: {error}", repo.name));
                        continue;
                    }
                };
                if entry.file_name() == "SKILL.md" && entry.file_type().is_file() {
                    let directory = entry.path().parent().unwrap();
                    let result: Result<Skill> = (|| {
                        Ok(Skill {
                            pin: Pin {
                                source: Origin {
                                    repo: repo.name.clone(),
                                    url: repo.url.clone(),
                                    path: package::source_path(&root, directory)?,
                                },
                                revision: revision.clone(),
                                digest: package::digest(directory, false)?,
                            },
                            text: fs::read_to_string(entry.path())?,
                            directory: directory.to_owned(),
                        })
                    })();
                    match result {
                        Ok(skill) => catalog.skills.push(skill),
                        Err(error) => catalog.warnings.push(format!(
                            "{}: {}: {error:#}",
                            repo.name,
                            entry.path().display()
                        )),
                    }
                }
            }
        }
        Ok(catalog)
    }

    pub fn sync(&self, name: Option<&str>) -> Result<Vec<String>> {
        let repos = self.sources.list()?;
        if let Some(name) = name {
            ensure!(
                repos.iter().any(|repo| repo.name == name),
                "Unknown repository '{name}'"
            );
        }
        Ok(repos
            .iter()
            .filter(|repo| name.is_none_or(|name| repo.name == name))
            .filter_map(|repo| {
                self.sources
                    .sync(repo)
                    .err()
                    .map(|error| format!("{error:#}"))
            })
            .collect())
    }

    pub fn installed(&self) -> Result<Vec<Installed>> {
        let lock = self.lock()?;
        let root = self.skills_dir()?;
        let mut rows = Vec::new();
        for (name, pin) in lock.skills {
            let directory = root.join(&name);
            let local = local_state(&directory, &pin)?;
            let text = if directory.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                package::installed_text(&directory).unwrap_or_default()
            } else {
                String::new()
            };
            rows.push(Installed {
                name,
                pin: Some(pin),
                local,
                text,
            });
        }
        match fs::read_dir(root) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if entry.file_type()?.is_dir()
                        && !rows.iter().any(|row| row.name == name)
                        && let Some(text) = package::installed_text(&entry.path())
                    {
                        rows.push(Installed {
                            name,
                            pin: None,
                            local: Local::Untracked,
                            text,
                        });
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(rows)
    }

    pub fn install(&self, skill: &Skill, name: Option<&str>) -> Result<String> {
        let source = &skill.pin.source;
        let default = if source.path == "." {
            &source.repo
        } else {
            source.path.rsplit('/').next().unwrap()
        };
        let name = name.unwrap_or(default);
        sources::validate_name(name).context("Choose a valid installation name with --as")?;
        let lock = self.lock()?;
        ensure!(
            !lock.skills.contains_key(name),
            "'{name}' is already tracked; use update or choose another name with --as"
        );
        let destination = self.skills_dir()?.join(name);
        ensure!(
            metadata(&destination)?.is_none(),
            "{} already exists; choose another name with --as",
            destination.display()
        );
        self.write_skill(name, skill, lock, &destination, false)?;
        Ok(name.into())
    }

    pub fn update(&self, name: &str, catalog: &Catalog) -> Result<bool> {
        sources::validate_name(name)?;
        let lock = self.lock()?;
        let pin = lock
            .skills
            .get(name)
            .with_context(|| format!("'{name}' is not tracked"))?;
        let skill = catalog
            .find(&pin.source)
            .with_context(|| format!("Source '{}' unavailable", pin.source.id()))?;
        let destination = self.skills_dir()?.join(name);
        let local = local_state(&destination, pin)?;
        ensure!(
            local != Local::Modified,
            "'{name}' has local changes; back them up and restore the installed version or move the directory before updating"
        );
        if local == Local::Clean && pin.digest == skill.pin.digest {
            return Ok(false);
        }
        self.write_skill(name, skill, lock, &destination, local == Local::Clean)?;
        Ok(true)
    }

    pub fn uninstall(&self, name: &str) -> Result<()> {
        sources::validate_name(name)?;
        let mut lock = self.lock()?;
        let pin = lock
            .skills
            .remove(name)
            .with_context(|| format!("'{name}' is not tracked"))?;
        let root = self.skills_dir()?;
        let destination = root.join(name);
        match local_state(&destination, &pin)? {
            Local::Modified => bail!(
                "'{name}' has local changes; back them up and move the directory before uninstalling"
            ),
            Local::Missing => self.save_lock(&lock),
            _ => {
                let stage = tempfile::tempdir_in(root)?;
                let backup = stage.path().join("previous");
                fs::rename(&destination, &backup)?;
                if let Err(error) = self.save_lock(&lock) {
                    rollback(stage, &backup, &destination)?;
                    return Err(error);
                }
                Ok(())
            }
        }
    }

    fn write_skill(
        &self,
        name: &str,
        skill: &Skill,
        mut lock: Lock,
        dest: &Path,
        replace: bool,
    ) -> Result<()> {
        let root = dest.parent().unwrap();
        fs::create_dir_all(root)?;
        let stage = tempfile::tempdir_in(root)?;
        let next = stage.path().join("next");
        fs::create_dir(&next)?;
        package::copy(&skill.directory, &next)?;
        ensure!(
            package::digest(&next, true)? == skill.pin.digest,
            "Source snapshot changed; reload the catalog and try again"
        );
        let backup = stage.path().join("previous");
        if replace {
            let previous = lock.skills.get(name).unwrap();
            ensure!(
                local_state(dest, previous)? == Local::Clean,
                "'{name}' changed while preparing the update"
            );
            fs::rename(dest, &backup)?;
        } else {
            ensure!(
                metadata(dest)?.is_none(),
                "{} already exists",
                dest.display()
            );
        }
        if let Err(error) = fs::rename(&next, dest) {
            if replace {
                rollback(stage, &backup, dest)?;
            }
            return Err(error.into());
        }
        lock.skills.insert(name.into(), skill.pin.clone());
        if let Err(error) = self.save_lock(&lock) {
            if let Err(undo_error) = fs::rename(dest, &next) {
                let recovery = stage.keep();
                bail!(
                    "{error:#}; could not roll back {}: {undo_error}; staging directory: {}",
                    dest.display(),
                    recovery.display()
                );
            }
            if replace {
                rollback(stage, &backup, dest)?;
            }
            return Err(error);
        }
        Ok(())
    }

    fn skills_dir(&self) -> Result<PathBuf> {
        let agents = self.project.join(".agents");
        let skills = agents.join("skills");
        for path in [&agents, &skills] {
            ensure!(
                metadata(path)?.is_none_or(|entry| entry.is_dir()),
                "{} must be a real directory, not a symlink",
                path.display()
            );
        }
        Ok(skills)
    }

    fn lock(&self) -> Result<Lock> {
        let lock: Lock = sources::load_json(&self.project.join("skills.lock.json"))?;
        for name in lock.skills.keys() {
            sources::validate_name(name)
                .context("Invalid installation name in skills.lock.json")?;
        }
        Ok(lock)
    }

    fn save_lock(&self, lock: &Lock) -> Result<()> {
        sources::save_json(&self.project.join("skills.lock.json"), lock)
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Reading {}", path.display())),
    }
}

fn local_state(path: &Path, pin: &Pin) -> Result<Local> {
    Ok(match metadata(path)? {
        None => Local::Missing,
        Some(meta) if meta.is_dir() && package::digest(path, true)? == pin.digest => Local::Clean,
        _ => Local::Modified,
    })
}

fn rollback(stage: tempfile::TempDir, backup: &Path, dest: &Path) -> Result<()> {
    if let Err(error) = fs::rename(backup, dest) {
        let recovery = stage.keep();
        bail!(
            "Could not restore {}: {error}; previous files saved in {}",
            dest.display(),
            recovery.join("previous").display()
        );
    }
    Ok(())
}

pub fn searchable(parts: &[&str]) -> String {
    parts.join("\n").to_lowercase()
}

pub fn matches(haystack: &str, query: &str) -> bool {
    query.split_whitespace().all(|word| haystack.contains(word))
}
