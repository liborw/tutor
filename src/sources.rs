use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{NamedTempFile, TempDir};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub url: String,
}

#[derive(Clone)]
pub struct Sources {
    root: PathBuf,
}

impl Sources {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn list(&self) -> Result<Vec<Repo>> {
        let repos: Vec<Repo> = load_json(&self.root.join("repos.json"))?;
        for repo in &repos {
            validate_name(&repo.name)?;
        }
        Ok(repos)
    }

    pub fn checkout(&self, repo: &Repo) -> PathBuf {
        // Include the URL so reusing a name for a different source never reuses its checkout.
        self.root.join("repos").join(format!(
            "{}-{}",
            repo.name,
            blake3::hash(repo.url.as_bytes())
        ))
    }

    pub fn prepare_add(&self, name: &str, url: &str) -> Result<(Repo, TempDir)> {
        validate_name(name)?;
        ensure_new_name(&self.list()?, name)?;
        let repo = Repo {
            name: name.into(),
            url: normalize_url(url)?,
        };
        let staged = self.clone_checkout(&repo)?;
        Ok((repo, staged))
    }

    pub fn register(&self, repo: Repo, staged: TempDir) -> Result<()> {
        let mut repos = self.list()?;
        ensure_new_name(&repos, &repo.name)?;
        let path = self.checkout(&repo);
        let staged_path = staged.path().join("checkout");
        fs::rename(&staged_path, &path)
            .with_context(|| format!("Caching repository '{}'", repo.name))?;
        repos.push(repo);
        repos.sort_by(|a, b| a.name.cmp(&b.name));
        if let Err(error) = save_json(&self.root.join("repos.json"), &repos) {
            // Return the checkout to the temporary directory for cleanup.
            let _ = fs::rename(path, staged_path);
            return Err(error);
        }
        Ok(())
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let mut repos = self.list()?;
        let index = repos
            .iter()
            .position(|r| r.name == name)
            .with_context(|| format!("Unknown repository '{name}'"))?;
        let repo = repos.remove(index);
        save_json(&self.root.join("repos.json"), &repos)?;
        match fs::remove_dir_all(self.checkout(&repo)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).context("Repository unregistered, but its cache could not be removed"),
        }
    }

    pub fn sync(&self, repo: &Repo) -> Result<()> {
        let path = self.checkout(repo);
        (|| -> Result<()> {
            if path.exists() {
                // The cache mirrors the remote default branch, including rewinds and rebases.
                checkout_git(
                    &path,
                    &[
                        "fetch",
                        "--no-tags",
                        "--no-recurse-submodules",
                        "origin",
                        "HEAD",
                    ],
                )?;
                checkout_git(
                    &path,
                    &["reset", "--hard", "--no-recurse-submodules", "FETCH_HEAD"],
                )?;
            } else {
                let staged = self.clone_checkout(repo)?;
                fs::rename(staged.path().join("checkout"), path)?;
            }
            Ok(())
        })()
        .with_context(|| format!("Syncing repository '{}'", repo.name))
    }

    fn clone_checkout(&self, repo: &Repo) -> Result<TempDir> {
        let parent = self.root.join("repos");
        fs::create_dir_all(&parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        git(
            temp.path(),
            false,
            &[
                "clone",
                "--no-local",
                "--single-branch",
                "--no-tags",
                "--",
                &repo.url,
                "checkout",
            ],
        )
        .with_context(|| format!("Cloning repository '{}'", repo.name))?;
        Ok(temp)
    }
}

fn ensure_new_name(repos: &[Repo], name: &str) -> Result<()> {
    ensure!(
        !repos.iter().any(|repo| repo.name == name),
        "Repository '{name}' already exists"
    );
    Ok(())
}

pub fn revision(path: &Path) -> Result<String> {
    checkout_git(path, &["rev-parse", "--verify", "HEAD"])
}

fn checkout_git(cwd: &Path, args: &[&str]) -> Result<String> {
    ensure!(
        cwd.symlink_metadata()?.is_dir() && cwd.join(".git").symlink_metadata()?.is_dir(),
        "{} is not a cache checkout",
        cwd.display()
    );
    git(cwd, true, args)
}

fn git(cwd: &Path, checkout: bool, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.args([
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.file.allow=always",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.http.allow=always",
        "-c",
        "protocol.ssh.allow=always",
        "-c",
        "core.hooksPath=",
    ]);
    if checkout {
        command.args(["--git-dir=.git", "--work-tree=."]);
    }
    let output = command
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .context("Running Git (is it installed?)")?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 120
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
        "Invalid name '{name}': use letters, numbers, '-' or '_', starting with a letter or number (max 120 bytes)"
    );
    Ok(())
}

fn normalize_url(url: &str) -> Result<String> {
    ensure!(!url.trim().is_empty(), "Repository URL is empty");
    let path = Path::new(url);
    if path.exists() || path.is_absolute() || !url.contains(':') {
        return path
            .canonicalize()
            .with_context(|| format!("Opening local repository '{url}'"))?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Repository path is not UTF-8"));
    }
    Ok(url.into())
}

pub fn load_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    match fs::File::open(path) {
        Ok(file) => serde_json::from_reader(io::BufReader::new(file))
            .with_context(|| format!("Reading {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("Opening {}", path.display())),
    }
}

pub fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    use io::Write;
    save_file(path, |file| {
        serde_json::to_writer_pretty(&mut *file, value)?;
        writeln!(file)?;
        Ok(())
    })
}

pub fn save_file(path: &Path, write: impl FnOnce(&mut fs::File) -> Result<()>) -> Result<()> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    write(temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}
