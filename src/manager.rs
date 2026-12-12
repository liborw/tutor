use crate::{
    library::Library,
    package,
    sources::{self, Repo, Sources},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const LOCK_FILE: &str = ".skills.lock.toml";
const LEGACY_LOCK_FILE: &str = "skills.lock.json";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Origin {
    pub repo: String,
    pub url: String,
    pub path: String,
}

impl Origin {
    fn name(&self) -> &str {
        if self.path == "." {
            &self.repo
        } else {
            self.path.rsplit('/').next().unwrap()
        }
    }

    pub fn id(&self) -> String {
        format!("{}:{}", self.repo, self.name())
    }

    fn qualified_id(&self) -> String {
        if self.path == "." {
            format!("{}:.", self.repo)
        } else {
            format!("{}:./{}", self.repo, self.path)
        }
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

type Installations = BTreeMap<PathBuf, Vec<PathBuf>>;

pub struct Skill {
    pub pin: Pin,
    pub text: String,
    pub hidden: bool,
    pub installations: Installations,
    directory: PathBuf,
}

impl Skill {
    pub fn manifest(&self) -> Result<PathBuf> {
        skill_manifest(&self.directory)
    }
}

pub fn skill_ids<'a>(skills: impl IntoIterator<Item = &'a Skill>) -> Vec<String> {
    let mut by_id = BTreeMap::<_, Vec<_>>::new();
    for skill in skills {
        let source = &skill.pin.source;
        by_id.entry(source.id()).or_default().push(source);
    }
    let mut ids = Vec::new();
    for (id, sources) in by_id {
        if sources.len() == 1 {
            ids.push(id);
        } else {
            ids.extend(sources.into_iter().map(Origin::qualified_id));
        }
    }
    ids.sort();
    ids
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

    pub fn by_id(&self, id: &str) -> Result<&Skill> {
        let mut matches = self.skills.iter().filter(|skill| {
            let source = &skill.pin.source;
            id.split_once(':').is_some_and(|(repo, name)| {
                repo == source.repo
                    && if let Some(path) = name.strip_prefix("./") {
                        source.path == path
                    } else {
                        source.name() == name || source.path == name
                    }
            })
        });
        let first = matches
            .next()
            .with_context(|| format!("Unknown skill '{id}'; use search to list IDs"))?;
        if let Some(second) = matches.next() {
            let choices = [first, second]
                .into_iter()
                .chain(matches)
                .map(|skill| skill.pin.source.qualified_id())
                .collect::<Vec<_>>();
            bail!(
                "Skill '{id}' is ambiguous; use one of: {}",
                choices.join(", ")
            );
        }
        Ok(first)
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
    directory: PathBuf,
}

impl Installed {
    pub fn manifest(&self) -> Result<PathBuf> {
        skill_manifest(&self.directory)
    }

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

pub struct RepoAddition {
    pub name: String,
    pub skill_ids: Vec<String>,
    pub warnings: Vec<String>,
}

impl RepoAddition {
    pub fn message(&self) -> String {
        let count = self.skill_ids.len();
        let name = &self.name;
        match count {
            0 => format!("No skills found in {name}; repository not added"),
            1 => format!("Added {name} (1 skill)"),
            _ => format!("Added {name} ({count} skills)"),
        }
    }
}

#[derive(Clone)]
pub struct Manager {
    project: PathBuf,
    data: PathBuf,
    home: Option<PathBuf>,
    pub sources: Sources,
}

impl Manager {
    pub fn new(project: PathBuf, data: PathBuf, home: Option<PathBuf>) -> Result<Self> {
        let project = project
            .canonicalize()
            .with_context(|| format!("Opening project {}", project.display()))?;
        ensure!(project.is_dir(), "Project must be a directory");
        Ok(Self {
            project,
            sources: Sources::new(data.clone()),
            data,
            home,
        })
    }

    pub fn add_repo(&self, name: &str, url: &str) -> Result<RepoAddition> {
        let (repo, staged) = self.sources.prepare_add(name, url)?;
        let (skills, warnings) = Self::scan_repo(&repo, &staged.path().join("checkout"));
        let skill_ids = skill_ids(&skills);
        if !skill_ids.is_empty() {
            self.sources.register(repo, staged)?;
        }
        Ok(RepoAddition {
            name: name.into(),
            skill_ids,
            warnings,
        })
    }

    pub fn catalog(&self) -> Result<Catalog> {
        let repos = self.sources.list()?;
        let mut catalog = Catalog {
            repos,
            skills: vec![],
            warnings: vec![],
        };
        let mut library = Library::load(&self.data)?;
        let newly_seen = library.projects.insert(self.project.clone());
        library.projects.extend(self.global_home());
        let mut installations = BTreeMap::new();
        for project in library.projects {
            let result = (|| -> Result<()> {
                let lock = read_lock(&project, project == self.project)?;
                if lock.skills.is_empty() {
                    return Ok(());
                }
                if newly_seen && project == self.project {
                    Library::track_project(&self.data, &project)?;
                }
                record_installations(&project, lock, &mut installations)
            })();
            if let Err(error) = result {
                catalog
                    .warnings
                    .push(format!("Tracking {}: {error:#}", project.display()));
            }
        }
        for repo in &catalog.repos {
            let (mut skills, warnings) = Self::scan_repo(repo, &self.sources.checkout(repo));
            for skill in &mut skills {
                let source = &skill.pin.source;
                skill.hidden = library.hidden.contains(source);
                skill.installations = installations.remove(source).unwrap_or_default();
            }
            catalog.skills.extend(skills);
            catalog.warnings.extend(warnings);
        }
        catalog.skills.sort_by(|a, b| {
            let (left, right) = (&a.pin.source, &b.pin.source);
            (
                Reverse(a.installations.len()),
                &left.repo,
                left.name(),
                &left.path,
            )
                .cmp(&(
                    Reverse(b.installations.len()),
                    &right.repo,
                    right.name(),
                    &right.path,
                ))
        });
        Ok(catalog)
    }

    fn scan_repo(repo: &Repo, root: &Path) -> (Vec<Skill>, Vec<String>) {
        let revision = match sources::revision(root) {
            Ok(rev) => rev,
            Err(error) => return (vec![], vec![format!("{}: {error:#}", repo.name)]),
        };
        let mut skills = Vec::new();
        let mut warnings = Vec::new();
        for entry in package::walk(root) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    warnings.push(format!("{}: {error}", repo.name));
                    continue;
                }
            };
            if entry.file_name() == "SKILL.md" && entry.file_type().is_file() {
                let directory = entry.path().parent().unwrap();
                let result: Result<Skill> = (|| {
                    Ok(Skill {
                        hidden: false,
                        installations: BTreeMap::new(),
                        pin: Pin {
                            source: Origin {
                                repo: repo.name.clone(),
                                url: repo.url.clone(),
                                path: package::source_path(root, directory)?,
                            },
                            revision: revision.clone(),
                            digest: package::digest(directory, false)?,
                        },
                        text: fs::read_to_string(entry.path())?,
                        directory: directory.to_owned(),
                    })
                })();
                match result {
                    Ok(skill) => skills.push(skill),
                    Err(error) => warnings.push(format!(
                        "{}: {}: {error:#}",
                        repo.name,
                        entry.path().display()
                    )),
                }
            }
        }
        (skills, warnings)
    }

    pub fn set_hidden(&self, skill: &Skill, hidden: bool) -> Result<()> {
        Library::set_hidden(&self.data, &skill.pin.source, hidden)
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

    pub fn global_home(&self) -> Option<PathBuf> {
        let home = self.home.as_ref().filter(|home| home.is_absolute())?;
        home.canonicalize().ok()
    }

    pub fn installation_paths_here<'a>(&self, skill: &'a Skill) -> &'a [PathBuf] {
        skill
            .installations
            .get(&self.project)
            .map_or(&[], Vec::as_slice)
    }

    pub fn installed(&self) -> Result<Vec<Installed>> {
        let lock = read_lock(&self.project, true)?;
        let root = skills_dir(&self.project)?;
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
                directory,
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
                            directory: entry.path(),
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
        let name = name.unwrap_or_else(|| skill.pin.source.name());
        sources::validate_name(name).context("Choose a valid installation name with --as")?;
        let lock = read_lock(&self.project, true)?;
        ensure!(
            !lock.skills.contains_key(name),
            "'{name}' is already tracked; use update or choose another name with --as"
        );
        let destination = skills_dir(&self.project)?.join(name);
        ensure!(
            metadata(&destination)?.is_none(),
            "{} already exists; choose another name with --as",
            destination.display()
        );
        Library::track_project(&self.data, &self.project)?;
        self.write_skill(name, skill, lock, &destination, false)?;
        Ok(name.into())
    }

    pub fn install_global(&self, skill: &Skill) -> Result<String> {
        let home = self
            .home
            .as_ref()
            .filter(|home| home.is_absolute())
            .context("Cannot find a home directory for the global installation")?;
        let global = Self::new(home.clone(), self.data.clone(), self.home.clone())?;
        global.install(skill, None)
    }

    pub fn update(&self, name: &str, catalog: &Catalog) -> Result<bool> {
        sources::validate_name(name)?;
        let lock = read_lock(&self.project, true)?;
        let pin = lock
            .skills
            .get(name)
            .with_context(|| format!("'{name}' is not tracked"))?;
        let skill = catalog
            .find(&pin.source)
            .with_context(|| format!("Source '{}' unavailable", pin.source.qualified_id()))?;
        let destination = skills_dir(&self.project)?.join(name);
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
        let mut lock = read_lock(&self.project, true)?;
        let pin = lock
            .skills
            .remove(name)
            .with_context(|| format!("'{name}' is not tracked"))?;
        let root = skills_dir(&self.project)?;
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

    fn save_lock(&self, lock: &Lock) -> Result<()> {
        save_lock(&self.project.join(LOCK_FILE), lock)
    }
}

fn record_installations(
    project: &Path,
    lock: Lock,
    usage: &mut BTreeMap<Origin, Installations>,
) -> Result<()> {
    let root = skills_dir(project)?;
    for (name, pin) in lock.skills {
        let directory = root.join(name);
        if metadata(&directory)?.is_some_and(|entry| entry.is_dir())
            && metadata(&directory.join("SKILL.md"))?.is_some_and(|entry| entry.is_file())
        {
            usage
                .entry(pin.source)
                .or_default()
                .entry(project.to_owned())
                .or_default()
                .push(directory);
        }
    }
    Ok(())
}

fn skill_manifest(directory: &Path) -> Result<PathBuf> {
    let path = directory.join("SKILL.md");
    ensure!(
        metadata(directory)?.is_some_and(|entry| entry.is_dir())
            && metadata(&path)?.is_some_and(|entry| entry.is_file()),
        "No regular skill file at {}",
        path.display()
    );
    Ok(path)
}

fn skills_dir(project: &Path) -> Result<PathBuf> {
    let agents = project.join(".agents");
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

fn read_lock(project: &Path, migrate: bool) -> Result<Lock> {
    let path = project.join(LOCK_FILE);
    let legacy = project.join(LEGACY_LOCK_FILE);
    let old_exists = metadata(&legacy)?.is_some();
    match fs::read_to_string(&path) {
        Ok(contents) => {
            ensure!(
                !old_exists,
                "Both {} and {} exist; resolve the duplicate lock files before proceeding",
                path.display(),
                legacy.display()
            );
            let lock =
                toml::from_str(&contents).with_context(|| format!("Reading {}", path.display()))?;
            validate_lock(&lock, &path)?;
            Ok(lock)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if !old_exists {
                return Ok(Lock::default());
            }
            let lock = sources::load_json(&legacy)?;
            validate_lock(&lock, &legacy)?;
            if migrate {
                save_lock(&path, &lock)?;
                remove_lock(&legacy)?;
            }
            Ok(lock)
        }
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

fn validate_lock(lock: &Lock, path: &Path) -> Result<()> {
    for name in lock.skills.keys() {
        sources::validate_name(name)
            .with_context(|| format!("Invalid installation name in {}", path.display()))?;
    }
    Ok(())
}

fn save_lock(path: &Path, lock: &Lock) -> Result<()> {
    if lock.skills.is_empty() {
        return remove_lock(path);
    }
    let contents = toml::to_string_pretty(lock)?;
    sources::save_file(path, |file| Ok(file.write_all(contents.as_bytes())?))
}

fn remove_lock(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Removing {}", path.display())),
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
