mod library;
mod manager;
mod package;
mod sources;
mod tui;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use manager::{Manager, matches, searchable};
use std::{env, path::PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Browse and manage project agent skills from Git repositories"
)]
struct Cli {
    /// Existing project directory (defaults to the current directory).
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,
    /// Repository configuration/cache directory.
    #[arg(long, global = true, env = "TUTOR_DATA_DIR")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Open the terminal UI (also the default).
    Tui,
    /// Manage Git repository sources.
    #[command(subcommand)]
    Repo(RepoAction),
    /// Refresh cached repositories without changing installations.
    Sync { name: Option<String> },
    /// List available skills; optionally search all of SKILL.md.
    Search {
        #[arg(long)]
        show_hidden: bool,
        query: Vec<String>,
    },
    /// List the paths where a skill is currently installed.
    Locations { id: String },
    /// Hide a skill from browsing without affecting installations.
    Hide { id: String },
    /// Show a previously hidden skill in browsing again.
    Unhide { id: String },
    /// List installed skills and show local and cached upstream changes.
    Status,
    /// Copy an available skill into this project.
    Install {
        /// Skill ID from search, e.g. community:code-review.
        id: String,
        /// Override the name of the installed directory.
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
    },
    /// Update one tracked skill from the cache, preserving local modifications.
    Update { name: String },
    /// Remove one tracked skill if it has no local modifications.
    Uninstall { name: String },
}

#[derive(Subcommand)]
enum RepoAction {
    /// Clone a repository (URL or local Git path) and register it if it contains skills.
    Add { name: String, url: String },
    /// List registered repositories.
    List,
    /// Unregister a repository without touching installed skills.
    Remove { name: String },
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {}", tui::multiline(&format!("{error:#}")));
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let Cli {
        project,
        data_dir,
        command,
    } = Cli::parse();
    let data = data_dir
        .or_else(default_data_dir)
        .context("Cannot find a data directory; use --data-dir")?;
    let manager = Manager::new(project, data, env::home_dir())?;
    match command.unwrap_or(Action::Tui) {
        Action::Tui => tui::run(manager)?,
        Action::Repo(action) => match action {
            RepoAction::Add { name, url } => {
                let addition = manager.add_repo(&name, &url)?;
                println!("{}", addition.message());
                for id in addition.skill_ids {
                    println!("  {}", tui::safe(&id));
                }
                for warning in addition.warnings {
                    eprintln!("Warning: {}", tui::safe(&warning));
                }
            }
            RepoAction::List => {
                for repo in manager.sources.list()? {
                    println!("{}\t{}", repo.name, tui::safe(&repo.url));
                }
            }
            RepoAction::Remove { name } => {
                manager.sources.remove(&name)?;
                println!("Removed {name} (installed skills were not changed)");
            }
        },
        Action::Sync { name } => {
            let errors = manager.sync(name.as_deref())?;
            if !errors.is_empty() {
                bail!(
                    "Some repositories could not be synced:\n{}",
                    errors.join("\n")
                );
            }
            println!("Repository cache is up to date (installed skills were not changed)");
        }
        Action::Search { show_hidden, query } => {
            let catalog = open_catalog(&manager)?;
            let query = query.join(" ").to_lowercase();
            for skill in catalog
                .skills
                .into_iter()
                .filter(|skill| show_hidden || !skill.hidden)
            {
                let id = skill.pin.source.id();
                if matches(
                    &searchable(&[&id, &skill.pin.source.url, &skill.text]),
                    &query,
                ) {
                    println!("{}", tui::safe(&id));
                }
            }
        }
        Action::Locations { id } => {
            let catalog = open_catalog(&manager)?;
            for path in catalog.by_id(&id)?.installations.values().flatten() {
                println!("{}", tui::safe(&path.to_string_lossy()));
            }
        }
        ref action @ (Action::Hide { ref id } | Action::Unhide { ref id }) => {
            let catalog = open_catalog(&manager)?;
            let hidden = matches!(action, Action::Hide { .. });
            manager.set_hidden(catalog.by_id(id)?, hidden)?;
            let verb = if hidden { "Hidden" } else { "Unhidden" };
            println!("{verb} {}", tui::safe(id));
        }
        Action::Status => {
            let catalog = open_catalog(&manager)?;
            for row in manager.installed()? {
                print!("{}\t{}", tui::safe(&row.name), row.status(&catalog));
                if let Some(pin) = row.pin {
                    print!(
                        "\t{} @ {} ({})\tsource path: {}/SKILL.md",
                        tui::safe(&pin.source.id()),
                        tui::safe(&pin.revision),
                        tui::safe(&pin.source.url),
                        tui::safe(&pin.source.path)
                    );
                    if let Some(skill) = catalog.find(&pin.source) {
                        print!("\tcached: {}", skill.pin.revision);
                    }
                }
                println!();
            }
        }
        Action::Install { id, name } => {
            let catalog = open_catalog(&manager)?;
            let name = manager.install(catalog.by_id(&id)?, name.as_deref())?;
            println!("Installed {name}");
        }
        Action::Update { name } => {
            let catalog = open_catalog(&manager)?;
            if manager.update(&name, &catalog)? {
                println!("Updated {name}");
            } else {
                println!("{name} already matches its cached source");
            }
        }
        Action::Uninstall { name } => {
            manager.uninstall(&name)?;
            println!("Uninstalled {name}");
        }
    }
    Ok(())
}

fn open_catalog(manager: &Manager) -> Result<manager::Catalog> {
    let catalog = manager.catalog()?;
    for warning in &catalog.warnings {
        eprintln!("Warning: {}", tui::safe(warning));
    }
    Ok(catalog)
}

fn default_data_dir() -> Option<PathBuf> {
    env::var_os("XDG_DATA_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            if cfg!(windows) {
                env::var_os("LOCALAPPDATA").map(PathBuf::from)
            } else {
                env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            }
        })
        .map(|path| path.join("tutor"))
}
