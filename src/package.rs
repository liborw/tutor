use anyhow::{Context, Result, ensure};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use walkdir::{DirEntry, WalkDir};

pub fn walk(root: &Path) -> impl Iterator<Item = walkdir::Result<DirEntry>> {
    WalkDir::new(root)
        .follow_root_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git")
}

// A source snapshot contains only regular files. Local links are never followed,
// but count as modifications (even when they are dangling).
pub fn digest(root: &Path, installed: bool) -> Result<String> {
    let mut hash = blake3::Hasher::new();
    for entry in walk(root).skip(1) {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type();
        if kind.is_file() || (installed && !kind.is_dir()) {
            for part in path.strip_prefix(root)?.components() {
                field(&mut hash, part.as_os_str().as_encoded_bytes());
            }
            field(&mut hash, b"");
            if kind.is_file() {
                let mut file = fs::File::open(path)?;
                let meta = file.metadata()?;
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                hash.update(&[b'f', u8::from(executable)]);
                hash.update(&meta.len().to_le_bytes());
                ensure!(
                    io::copy(&mut file, &mut hash)? == meta.len(),
                    "{} changed while reading it",
                    path.display()
                );
            } else if kind.is_symlink() {
                hash.update(b"l");
                field(
                    &mut hash,
                    fs::read_link(path)?.as_os_str().as_encoded_bytes(),
                );
            } else {
                hash.update(b"s");
            }
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}

fn field(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

pub fn copy(root: &Path, target: &Path) -> Result<()> {
    for entry in walk(root).skip(1) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let dest = target.join(entry.path().strip_prefix(root)?);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::copy(entry.path(), &dest)
                .with_context(|| format!("Copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

pub fn source_path(root: &Path, directory: &Path) -> Result<String> {
    let path = directory.strip_prefix(root)?;
    if path == Path::new("") {
        return Ok(".".into());
    }
    let mut parts = Vec::new();
    for part in path.components() {
        parts.push(
            part.as_os_str()
                .to_str()
                .context("Skill path is not UTF-8")?,
        );
    }
    Ok(parts.join("/"))
}

pub fn installed_text(directory: &Path) -> Option<String> {
    let path: PathBuf = directory.join("SKILL.md");
    if path.symlink_metadata().ok()?.is_file() {
        fs::read_to_string(path).ok()
    } else {
        None
    }
}
