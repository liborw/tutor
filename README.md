# tutor

`tutor` is a terminal UI and command-line tool for managing project agent skills from Git repositories. It discovers directories containing `SKILL.md`, previews the instructions, and searches the entire document (not just the title or front matter).

## Quick start

Build with `cargo build` or install with `cargo install --path .`. Git must be on your `PATH`.

```sh
tutor repo add community https://github.com/owner/skills.git  # substitute a real URL or local Git path
tutor search review checklist
tutor install community:code-review                          # use an ID printed by search
tutor                                                         # open the TUI
```

`tutor repo add` prints the number of skills discovered in the new repository and lists their IDs. In the TUI, the Repositories tab shows the same information in the selected repository's details pane. If no skills are found, the repository is not registered or cached.

By default, the current directory is the project. Use `--project PATH` to manage another project.

## Repository storage

Tutor stores repository names and URLs in `repos.json` and clones repositories into `repos/<name>-<url-hash>/` under its shared data directory. On Linux and macOS, the default checkout location is `~/.local/share/tutor/repos/`; on Windows, it is `%LOCALAPPDATA%\tutor\repos\`. If `XDG_DATA_HOME` is set, the data directory is `$XDG_DATA_HOME/tutor` instead. Use `--data-dir PATH` or set `TUTOR_DATA_DIR` to override it.

The repository cache is shared across projects. Installed skills are separate copies in the project's `.agents/skills/` or, for global installs, `~/.agents/skills/`.

## Terminal UI

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Switch between Available, Installed, and Repositories |
| `↑` / `↓`, `PgUp` / `PgDn` | Select a row; scroll its preview |
| `/` | Search as you type; `Enter` keeps the filter, `Esc` clears it |
| `Enter` (Available or Installed) | Open the selected `SKILL.md` in your editor |
| `i` / `I` (Available) | Install into the current project / install globally into `~/.agents/skills/` |
| `u` (Installed) | Update the selected installed skill |
| `h` / `H` (Available) | Hide or unhide the selected skill / toggle whether hidden skills are shown |
| `d` (Available or Installed) | Uninstall a tracked copy from the current project; use `↑` / `↓` to choose between multiple copies |
| `a` / `d` (Repositories) | Register a repository (`name URL-or-path`) / unregister the selected repository |
| `s` | Sync all registered repository caches in the background |
| `r` | Reload local files and the existing cache without fetching |
| `q` | Quit |

Tutor uses `VISUAL`, then `EDITOR`, then `vi` (`notepad` on Windows). The Installed tab opens the project's copy. The Available tab opens the cached repository copy; syncing the repository can discard edits made there.

Uninstalling a skill or unregistering a repository opens a confirmation dialog with `[no]` selected by default.

Search is case-insensitive, and all whitespace-separated terms must appear somewhere in the row's searchable text. For skills this includes the full `SKILL.md`. The TUI indexes that text in memory so typing does not rescan files or contact Git.

## Popularity and hidden skills

The Available tab uses `✓` for skills installed in the current project and `◎` for skills installed globally. Skills installed in the current project appear first. Within each group, skills rank by how many distinct tracked projects have them installed, with ties sorted by skill ID. `tutor search` uses the same popularity ranking without moving local installs to the top. The Available preview shows the installation directories; `tutor locations ID` prints them on the command line. Multiple copies in one project count as one project. This measures installations, not how often an agent invokes a skill.

Projects are registered when you install a skill or open a project with an existing lock file. Tutor checks those projects' lock files and installation directories on reload, so missing and uninstalled copies no longer count. Project paths and hidden-skill preferences are stored in `library.json` in your data directory, not in the project lock file.

Hiding a skill removes it from Available and normal search across projects that share the data directory. It does not uninstall it, block updates, or prevent an explicit install by ID. Press `H` to show hidden skills, then `h` on a hidden skill to restore it. The CLI equivalents are `tutor hide ID`, `tutor search --show-hidden`, and `tutor unhide ID`.

## Installs and change detection

- A skill ID uses your repository alias and the skill's directory name: `community:code-review` for `skills/code-review/SKILL.md`. A root-level skill uses the repository alias as its name (for example, `community:community`). The details pane shows the full repository-relative path. If two skills share a short ID, the CLI lists the exact paths you can use, such as `community:./skills/code-review`.
- Installs copy the skill's directory and its supporting regular files into `.agents/skills/<name>/`. Git metadata and symlinks are not copied; submodules are not fetched. Use `tutor install ID --as NAME` to pick a different directory name. In the Available tab, uppercase `I` installs into `~/.agents/skills/<name>/`, with a separate lock file in your home directory. Open `tutor --project ~` to manage those copies.
- The project-level `.skills.lock.toml` records each managed installation's source URL, repository name, relative directory, Git commit, and content fingerprint. Tutor migrates the old `skills.lock.json` when it reads the current project's lock and removes the lock file when the last tracked skill is uninstalled. Use credential helpers or SSH keys rather than embedding secrets in repository URLs recorded in the lock file.
- `tutor status` and the Installed tab report local and upstream changes independently. The content fingerprint covers the whole copied package, so changes to a supporting file count, but an unrelated repository commit does not. Existing `.agents/skills/` directories with a `SKILL.md` but no lock entry are shown as **untracked**.
- Upstream status is relative to the **last synced cache**. Run `tutor sync` (or `tutor sync REPO`) to fetch the current default branch. Sync and `tutor repo remove REPO` never change installed skills.
- Run `tutor update NAME` to apply the cached version to a clean installation or restore a missing one. Updates and `tutor uninstall NAME` refuse to overwrite or delete local edits. To accept an update while keeping those edits, move the edited directory aside first, then update and reapply the changes you want.

Run `tutor --help` for all commands.
