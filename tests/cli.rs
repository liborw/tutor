use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Fixture {
    root: tempfile::TempDir,
    project: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let repo = root.path().join("source repo");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&repo).unwrap();
        let this = Self {
            root,
            project,
            repo,
        };
        this.git(&["init", "-b", "main"]);
        this
    }

    fn git(&self, args: &[&str]) -> String {
        successful(
            Command::new("git")
                .current_dir(&self.repo)
                .args([
                    "-c",
                    "user.name=Tutor Test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=",
                ])
                .args(args)
                .output()
                .unwrap(),
        )
    }

    fn commit(&self) -> String {
        self.git(&["add", "."]);
        self.git(&["commit", "-m", "Test snapshot"]);
        self.git(&["rev-parse", "HEAD"]).trim().to_owned()
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.cli_in(&self.project, args)
    }

    fn cli_in(&self, project: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tutor"))
            .arg("--project")
            .arg(project)
            .arg("--data-dir")
            .arg(self.root.path().join("cache"))
            .args(args)
            .output()
            .unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        successful(self.cli(args))
    }

    fn register(&self) {
        self.run(&["repo", "add", "test", self.repo.to_str().unwrap()]);
    }

    fn lock(&self) -> toml::Value {
        toml::from_str(&fs::read_to_string(self.project.join(".skills.lock.toml")).unwrap())
            .unwrap()
    }
}

fn successful(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn write(path: impl AsRef<Path>, content: &str) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[test]
fn repo_add_reports_only_the_new_repos_skills() {
    let f = Fixture::new();
    write(f.repo.join("README.md"), "No skills yet");
    f.commit();
    let repo = f.repo.to_str().unwrap();
    assert_eq!(
        f.run(&["repo", "add", "test", repo]),
        "No skills found in test; repository not added\n"
    );
    assert!(f.run(&["repo", "list"]).is_empty());
    assert!(!f.root.path().join("cache/repos.json").exists());
    assert_eq!(
        fs::read_dir(f.root.path().join("cache/repos"))
            .unwrap()
            .count(),
        0
    );

    write(f.repo.join("SKILL.md"), "Root skill");
    f.commit();
    assert_eq!(
        f.run(&["repo", "add", "test", repo]),
        "Added test (1 skill)\n  test:test\n"
    );
    assert!(f.run(&["repo", "list"]).starts_with("test\t"));

    write(f.repo.join("review/SKILL.md"), "Flat skill");
    write(f.repo.join("skills/review/SKILL.md"), "Nested skill");
    f.commit();
    assert_eq!(
        f.run(&["repo", "add", "other", repo]),
        "Added other (3 skills)\n  other:./review\n  other:./skills/review\n  other:other\n"
    );
}

#[test]
fn tracks_local_and_upstream_changes_independently() {
    let f = Fixture::new();
    let manifest = f.repo.join("nested/example/SKILL.md");
    let asset = f.repo.join("nested/example/scripts/example.txt");
    write(
        &manifest,
        "# Example\n\nInstructions for a Purple Wombat.\n",
    );
    write(&asset, "old asset");
    write(f.repo.join("other/SKILL.md"), "No match");
    let initial = f.commit();
    f.register();
    assert!(f.run(&["repo", "list"]).contains("test\t"));
    assert_eq!(f.run(&["search", "WOMBAT", "purple"]), "test:example\n");
    assert!(f.run(&["search", "wombat", "xyz"]).is_empty());

    f.run(&["install", "test:example", "--as", "custom"]);
    let dest = f.project.join(".agents/skills/custom");
    let local_asset = dest.join("scripts/example.txt");
    assert_eq!(fs::read_to_string(&local_asset).unwrap(), "old asset");
    assert_eq!(
        f.lock()["skills"]["custom"]["revision"].as_str(),
        Some(initial.as_str())
    );
    assert_eq!(
        f.lock()["skills"]["custom"]["source"]["path"].as_str(),
        Some("nested/example")
    );
    let status = f.run(&["status"]);
    assert!(status.contains("clean · upstream unchanged"));
    assert!(status.contains("source path: nested/example/SKILL.md"));

    write(f.repo.join("unrelated.txt"), "Does not touch the skill");
    let unrelated = f.commit();
    f.run(&["sync", "test"]);
    let status = f.run(&["status"]);
    assert!(status.contains("clean · upstream unchanged"));
    assert!(status.contains(&format!("cached: {unrelated}")));

    write(&asset, "new asset");
    let updated = f.commit();
    write(&local_asset, "local edit");
    assert!(
        f.run(&["status"])
            .contains("local changes · upstream unchanged")
    );
    f.run(&["sync"]);
    assert!(
        f.run(&["status"])
            .contains("local changes · upstream changed")
    );
    assert!(!f.cli(&["update", "custom"]).status.success());
    assert!(!f.cli(&["uninstall", "custom"]).status.success());
    assert_eq!(fs::read_to_string(&local_asset).unwrap(), "local edit");
    assert_eq!(
        f.lock()["skills"]["custom"]["revision"].as_str(),
        Some(initial.as_str())
    );

    write(&local_asset, "old asset");
    f.run(&["update", "custom"]);
    assert_eq!(fs::read_to_string(&local_asset).unwrap(), "new asset");
    assert_eq!(
        f.lock()["skills"]["custom"]["revision"].as_str(),
        Some(updated.as_str())
    );
    assert!(f.run(&["status"]).contains("clean · upstream unchanged"));

    f.git(&["reset", "--hard", &initial]);
    f.run(&["sync"]);
    assert!(f.run(&["status"]).contains("clean · upstream changed"));
    fs::remove_dir_all(&dest).unwrap();
    assert!(
        f.run(&["status"])
            .contains("missing locally · upstream changed")
    );
    f.run(&["update", "custom"]);
    assert_eq!(fs::read_to_string(&local_asset).unwrap(), "old asset");

    f.run(&["repo", "remove", "test"]);
    assert!(f.run(&["status"]).contains("clean · source unavailable"));
    assert!(dest.exists());
    f.run(&["uninstall", "custom"]);
    assert!(!dest.exists());
    assert!(!f.project.join(".skills.lock.toml").exists());
    assert!(f.run(&["status"]).is_empty());
}

#[test]
fn migrates_legacy_lock_and_removes_it_after_uninstalling_the_last_missing_skill() {
    let f = Fixture::new();
    write(f.repo.join("SKILL.md"), "Root skill");
    f.commit();
    f.register();
    f.run(&["install", "test:test"]);
    let original = f.lock();
    let current = f.project.join(".skills.lock.toml");
    let legacy = f.project.join("skills.lock.json");
    assert!(!legacy.exists());
    fs::remove_file(&current).unwrap();
    fs::write(&legacy, serde_json::to_vec(&original).unwrap()).unwrap();

    assert!(f.run(&["status"]).contains("test\tclean"));
    assert_eq!(f.lock(), original);
    assert!(!legacy.exists());

    fs::remove_dir_all(f.project.join(".agents/skills/test")).unwrap();
    f.run(&["uninstall", "test"]);
    assert!(!current.exists());
    assert!(!legacy.exists());
}

#[test]
fn discovers_root_skill_and_never_overwrites_an_untracked_install() {
    let f = Fixture::new();
    write(f.repo.join("SKILL.md"), "Root skill");
    f.commit();
    f.register();
    assert_eq!(f.run(&["search"]), "test:test\n");

    let preexisting = f.project.join(".agents/skills/test/SKILL.md");
    write(&preexisting, "My own skill");
    assert!(f.run(&["status"]).contains("test\tuntracked"));
    assert!(!f.cli(&["install", "test:test"]).status.success());
    assert!(
        !f.cli(&["install", "test:test", "--as", "../escaped"])
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(&preexisting).unwrap(), "My own skill");
    assert!(!f.project.join(".skills.lock.toml").exists());
}

#[test]
fn disambiguates_duplicate_short_ids_without_guessing() {
    let f = Fixture::new();
    write(f.repo.join("review/SKILL.md"), "Flat skill");
    write(f.repo.join("skills/review/SKILL.md"), "Nested skill");
    f.commit();
    f.register();
    assert_eq!(f.run(&["search"]), "test:review\ntest:review\n");

    let failed = f.cli(&["install", "test:review"]);
    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("ambiguous"));
    assert!(stderr.contains("test:./review"));
    assert!(stderr.contains("test:./skills/review"));
    assert!(!f.project.join(".skills.lock.toml").exists());

    f.run(&["install", "test:./review", "--as", "flat"]);
    f.run(&["install", "test:skills/review"]);
    let lock = f.lock();
    assert_eq!(
        lock["skills"]["flat"]["source"]["path"].as_str(),
        Some("review")
    );
    assert_eq!(
        lock["skills"]["review"]["source"]["path"].as_str(),
        Some("skills/review")
    );
}

#[test]
fn ranks_by_distinct_projects_and_lists_live_installation_paths() {
    let f = Fixture::new();
    write(f.repo.join("alpha/SKILL.md"), "Example alpha");
    write(f.repo.join("zulu/SKILL.md"), "Example zulu");
    f.commit();
    f.register();
    f.run(&["install", "test:alpha"]);
    f.run(&["install", "test:zulu"]);
    f.run(&["install", "test:zulu", "--as", "alternative"]);
    assert_eq!(f.run(&["search"]), "test:alpha\ntest:zulu\n");

    let other = f.root.path().join("other-project");
    fs::create_dir(&other).unwrap();
    successful(f.cli_in(&other, &["install", "test:zulu"]));
    assert_eq!(f.run(&["search", "example"]), "test:zulu\ntest:alpha\n");
    let locations = f.run(&["locations", "test:zulu"]);
    assert_eq!(locations.lines().count(), 3);
    for (project, name) in [
        (&f.project, "zulu"),
        (&f.project, "alternative"),
        (&other, "zulu"),
    ] {
        let path = project
            .canonicalize()
            .unwrap()
            .join(".agents/skills")
            .join(name);
        assert!(locations.lines().any(|line| Path::new(line) == path));
    }

    let other_skill = other.join(".agents/skills/zulu");
    fs::remove_dir_all(&other_skill).unwrap();
    assert_eq!(f.run(&["search"]), "test:alpha\ntest:zulu\n");
    assert_eq!(f.run(&["locations", "test:zulu"]).lines().count(), 2);
    f.run(&["uninstall", "alternative"]);
    assert_eq!(f.run(&["locations", "test:zulu"]).lines().count(), 1);
}

#[test]
fn hidden_skills_stay_installed_and_can_still_be_updated() {
    let f = Fixture::new();
    let manifest = f.repo.join("example/SKILL.md");
    write(&manifest, "Searchable text");
    write(f.repo.join("other/SKILL.md"), "Visible skill");
    f.commit();
    f.register();
    f.run(&["install", "test:example"]);
    // Existing projects are picked up when opened, even without a registry file.
    fs::remove_file(f.root.path().join("cache/library.json")).unwrap();
    f.run(&["status"]);
    let other = f.root.path().join("other-project");
    fs::create_dir(&other).unwrap();
    let locations = successful(f.cli_in(&other, &["locations", "test:example"]));
    assert_eq!(locations.lines().count(), 1);

    successful(f.cli_in(&other, &["hide", "test:example"]));
    assert_eq!(f.run(&["search"]), "test:other\n");
    assert_eq!(
        f.run(&["search", "--show-hidden", "searchable"]),
        "test:example\n"
    );
    assert!(f.run(&["status"]).contains("clean · upstream unchanged"));

    write(&manifest, "Updated text");
    f.commit();
    f.run(&["sync"]);
    assert_eq!(f.run(&["search"]), "test:other\n");
    assert!(f.run(&["status"]).contains("upstream changed"));
    f.run(&["update", "example"]);
    let installed = f.project.join(".agents/skills/example/SKILL.md");
    assert_eq!(fs::read_to_string(installed).unwrap(), "Updated text");
    f.run(&["unhide", "test:example"]);
    assert_eq!(f.run(&["search", "updated"]), "test:example\n");
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_install_paths_and_detects_added_links() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    write(f.repo.join("SKILL.md"), "Root skill");
    symlink("SKILL.md", f.repo.join("link")).unwrap();
    f.commit();
    f.register();

    let agents = f.project.join(".agents");
    symlink(&f.repo, &agents).unwrap();
    assert!(!f.cli(&["install", "test:."]).status.success());
    assert!(!f.repo.join("skills").exists());
    fs::remove_file(agents).unwrap();

    f.run(&["install", "test:."]);
    let link = f.project.join(".agents/skills/test/link");
    assert!(link.symlink_metadata().is_err());
    symlink("absent", link).unwrap();
    assert!(
        f.run(&["status"])
            .contains("local changes · upstream unchanged")
    );
}
