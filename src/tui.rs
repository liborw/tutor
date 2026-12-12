use crate::manager::{Catalog, Installed, Manager, RepoAddition, matches, searchable, skill_ids};
use anyhow::{Context, Result, ensure};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, enable_raw_mode},
};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap},
};
use std::{
    env,
    io::{IsTerminal, stdin, stdout},
    path::{Path, PathBuf},
    process::Command,
    thread::{self, JoinHandle},
    time::Duration,
};

const SELECTION_MARKER: &str = "› ";

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Available,
    Installed,
    Repositories,
}

#[derive(Default)]
enum Input {
    #[default]
    Browse,
    Search,
    Add(String),
    Confirm {
        action: Confirmation,
        yes: bool,
    },
}

impl Input {
    fn confirm(action: Confirmation) -> Self {
        Self::Confirm { action, yes: false }
    }
}

enum Confirmation {
    Remove(String),
    Uninstall { names: Vec<String>, selected: usize },
}

enum RepoOperation {
    Add(RepoAddition),
    Synced,
}

struct Row {
    title: String,
    index: String,
    hidden: bool,
    installed_here: bool,
    installed_globally: bool,
}

struct App {
    manager: Manager,
    catalog: Catalog,
    installed: Vec<Installed>,
    view: View,
    show_hidden: bool,
    rows: Vec<Row>,
    visible: Vec<usize>,
    state: ListState,
    input: Input,
    query: String,
    scroll: u16,
    message: String,
    pending: Option<JoinHandle<Result<RepoOperation>>>,
}

pub fn run(manager: Manager) -> Result<()> {
    ensure!(
        stdin().is_terminal() && stdout().is_terminal(),
        "The TUI needs an interactive terminal; try `tutor --help` for CLI commands"
    );
    let mut app = App::new(manager)?;
    let mut terminal = ratatui::try_init()?;
    let result = app.run(&mut terminal);
    let restored = ratatui::try_restore();
    result?;
    restored?;
    Ok(())
}

impl App {
    fn new(manager: Manager) -> Result<Self> {
        let catalog = manager.catalog()?;
        let installed = manager.installed()?;
        let mut app = Self {
            manager,
            catalog,
            installed,
            view: View::Available,
            show_hidden: false,
            rows: vec![],
            visible: vec![],
            state: ListState::default(),
            input: Input::default(),
            query: String::new(),
            scroll: 0,
            message: String::new(),
            pending: None,
        };
        app.rebuild();
        Ok(app)
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        loop {
            if self.pending.as_ref().is_some_and(JoinHandle::is_finished) {
                let worker = self.pending.take().unwrap();
                let result = worker.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("Repository operation stopped unexpectedly"))
                });
                match result {
                    Ok(RepoOperation::Add(addition)) => self.report_addition(addition),
                    Ok(RepoOperation::Synced) => self.report(Ok(
                        "Repositories synced; installed files were not changed".into(),
                    )),
                    Err(error) => self.report(Err(error)),
                }
            }
            terminal.draw(|frame| self.draw(frame))?;
            if self.pending.is_some() && !event::poll(Duration::from_millis(100))? {
                continue;
            }
            if let Event::Key(key) = event::read()?
                && key.kind != KeyEventKind::Release
            {
                if key.code == KeyCode::Enter && matches!(self.input, Input::Browse) {
                    if key.kind == KeyEventKind::Press && self.pending.is_none() {
                        self.open_editor(terminal)?;
                    }
                } else if !self.key(key) {
                    return Ok(());
                }
            }
        }
    }

    fn editor_path(&self) -> Result<Option<PathBuf>> {
        let Some(i) = self.selected() else {
            return Ok(None);
        };
        match self.view {
            View::Available => self.catalog.skills[i].manifest().map(Some),
            View::Installed => self.installed[i].manifest().map(Some),
            View::Repositories => Ok(None),
        }
    }

    fn open_editor(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let command = self.editor_path().and_then(|path| {
            let Some(path) = path else { return Ok(None) };
            let editor = ["VISUAL", "EDITOR"]
                .into_iter()
                .filter_map(|key| env::var(key).ok())
                .find(|value| !value.trim().is_empty())
                .unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.into());
            editor_command(&editor, &path).map(Some)
        });
        let mut command = match command {
            Ok(Some(command)) => command,
            Ok(None) => return Ok(()),
            Err(error) => {
                self.message = format!("{error:#}");
                return Ok(());
            }
        };
        let position = self.state.selected().unwrap();
        let offset = self.state.offset();
        ratatui::try_restore()?;
        let result = command
            .status()
            .with_context(|| {
                format!(
                    "Launching editor '{}'",
                    command.get_program().to_string_lossy()
                )
            })
            .and_then(|status| {
                ensure!(status.success(), "Editor exited with {status}");
                Ok("Returned from editor".into())
            });
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen)?;
        terminal.clear()?;
        self.report(result);
        self.restore_list_position(position, offset);
        Ok(())
    }

    fn reload(&mut self) -> Result<()> {
        let catalog = self.manager.catalog()?;
        let installed = self.manager.installed()?;
        self.catalog = catalog;
        self.installed = installed;
        self.rebuild();
        Ok(())
    }

    fn report(&mut self, result: Result<String>) {
        let reload = self.reload();
        self.message = match (result, reload) {
            (Ok(message), Ok(())) => message,
            (Err(error), Ok(())) => format!("{error:#}"),
            (Ok(message), Err(error)) => format!("{message}; reload failed: {error:#}"),
            (Err(error), Err(reload)) => format!("{error:#}; reload failed: {reload:#}"),
        };
    }

    fn report_addition(&mut self, addition: RepoAddition) {
        let mut message = addition.message();
        if let Some(warning) = addition.warnings.first() {
            message.push_str(&format!("; warning: {warning}"));
        }
        if addition.skill_ids.is_empty() {
            self.message = message;
            return;
        }
        self.report(Ok(message));
        if self.view == View::Repositories {
            self.query.clear();
            self.filter();
            self.state.select(
                self.visible
                    .iter()
                    .position(|&i| self.catalog.repos[i].name == addition.name),
            );
        }
    }

    fn rebuild(&mut self) {
        let home = self.manager.global_home();
        self.rows = match self.view {
            View::Available => self
                .catalog
                .skills
                .iter()
                .map(|skill| {
                    let title = skill.pin.source.id();
                    let index = searchable(&[&title, &skill.pin.source.url, &skill.text]);
                    let installed_here = !self.manager.installation_paths_here(skill).is_empty();
                    Row {
                        title: format!(
                            "{}{}",
                            safe(&title),
                            if skill.hidden { " [hidden]" } else { "" }
                        ),
                        index,
                        hidden: skill.hidden,
                        installed_here,
                        installed_globally: home
                            .as_ref()
                            .is_some_and(|home| skill.installations.contains_key(home)),
                    }
                })
                .collect(),
            View::Installed => self
                .installed
                .iter()
                .map(|installed| {
                    let status = installed.status(&self.catalog);
                    let source = installed
                        .pin
                        .as_ref()
                        .map(|pin| pin.source.id())
                        .unwrap_or_default();
                    let url = installed
                        .pin
                        .as_ref()
                        .map_or("", |pin| pin.source.url.as_str());
                    let index =
                        searchable(&[&installed.name, &status, &installed.text, &source, url]);
                    Row {
                        title: format!("{}  [{status}]", safe(&installed.name)),
                        index,
                        hidden: false,
                        installed_here: false,
                        installed_globally: false,
                    }
                })
                .collect(),
            View::Repositories => self
                .catalog
                .repos
                .iter()
                .map(|repo| Row {
                    title: format!("{}  {}", repo.name, safe(&repo.url)),
                    index: searchable(&[&repo.name, &repo.url]),
                    hidden: false,
                    installed_here: false,
                    installed_globally: false,
                })
                .collect(),
        };
        self.filter();
    }

    fn filter(&mut self) {
        self.visible = visible_rows(&self.rows, &self.query, self.show_hidden);
        self.state = ListState::default().with_selected((!self.visible.is_empty()).then_some(0));
        self.scroll = 0;
    }

    fn switch(&mut self, view: View) {
        self.view = view;
        self.query.clear();
        self.rebuild();
    }

    fn selected(&self) -> Option<usize> {
        self.state
            .selected()
            .and_then(|i| self.visible.get(i))
            .copied()
    }

    fn key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        match &mut self.input {
            Input::Add(buffer) => {
                match key.code {
                    KeyCode::Esc => self.input = Input::Browse,
                    KeyCode::Backspace => {
                        buffer.pop();
                    }
                    KeyCode::Char(ch) if !ch.is_control() => buffer.push(ch),
                    KeyCode::Enter => {
                        let value = buffer.trim();
                        if let Some((name, url)) = value.split_once(char::is_whitespace)
                            && !url.trim().is_empty()
                        {
                            let (name, url) = (name.to_owned(), url.trim().to_owned());
                            let manager = self.manager.clone();
                            self.pending = Some(thread::spawn(move || {
                                manager.add_repo(&name, &url).map(RepoOperation::Add)
                            }));
                            self.message = "Cloning repository…".into();
                            self.input = Input::Browse;
                        } else {
                            self.message =
                                "Enter a repository name followed by a URL or Git path".into();
                        }
                    }
                    _ => (),
                }
                return true;
            }
            Input::Confirm { action, yes } => {
                let decision = match key.code {
                    KeyCode::Char('y') => Some(true),
                    KeyCode::Esc | KeyCode::Char('n') => Some(false),
                    KeyCode::Enter => Some(*yes),
                    KeyCode::Left => {
                        *yes = true;
                        None
                    }
                    KeyCode::Right => {
                        *yes = false;
                        None
                    }
                    KeyCode::Up | KeyCode::Down => {
                        if let Confirmation::Uninstall { names, selected } = action {
                            *selected = if key.code == KeyCode::Up {
                                selected.saturating_sub(1)
                            } else {
                                (*selected + 1).min(names.len() - 1)
                            };
                        }
                        None
                    }
                    _ => None,
                };
                if let Some(confirmed) = decision {
                    let result = confirmed.then(|| match action {
                        Confirmation::Remove(name) => self
                            .manager
                            .sources
                            .remove(name)
                            .map(|()| format!("Removed {name}; installations were not changed")),
                        Confirmation::Uninstall { names, selected } => {
                            let name = &names[*selected];
                            self.manager
                                .uninstall(name)
                                .map(|()| format!("Uninstalled {name}"))
                        }
                    });
                    self.input = Input::Browse;
                    if let Some(result) = result {
                        self.report(result);
                    }
                }
                return true;
            }
            Input::Search => {
                match key.code {
                    KeyCode::Enter => self.input = Input::Browse,
                    KeyCode::Esc => {
                        self.input = Input::Browse;
                        self.query.clear();
                        self.filter();
                    }
                    KeyCode::Backspace => {
                        self.query.pop();
                        self.filter();
                    }
                    KeyCode::Char(ch) if !ch.is_control() => {
                        self.query.push(ch);
                        self.filter();
                    }
                    _ => self.navigate(key.code),
                }
                return true;
            }
            Input::Browse => (),
        }
        match key.code {
            KeyCode::Char('q') => return false,
            KeyCode::Tab | KeyCode::Right => self.switch(match self.view {
                View::Available => View::Installed,
                View::Installed => View::Repositories,
                View::Repositories => View::Available,
            }),
            KeyCode::BackTab | KeyCode::Left => self.switch(match self.view {
                View::Available => View::Repositories,
                View::Installed => View::Available,
                View::Repositories => View::Installed,
            }),
            KeyCode::Char('/') => self.input = Input::Search,
            KeyCode::Esc => {
                self.query.clear();
                self.filter();
            }
            KeyCode::Char('r') if self.pending.is_none() => {
                self.report(Ok("Reloaded local files and repository cache".into()))
            }
            KeyCode::Char('s') if self.pending.is_none() => {
                let repos = self.catalog.repos.clone();
                let sources = self.manager.sources.clone();
                self.message = "Syncing registered repositories…".into();
                self.pending = Some(thread::spawn(move || {
                    let errors: Vec<_> = repos
                        .iter()
                        .filter_map(|repo| {
                            sources.sync(repo).err().map(|error| format!("{error:#}"))
                        })
                        .collect();
                    ensure!(errors.is_empty(), "{}", errors.join("; "));
                    Ok(RepoOperation::Synced)
                }));
            }
            KeyCode::Char('a') if self.view == View::Repositories && self.pending.is_none() => {
                self.input = Input::Add(String::new())
            }
            KeyCode::Char('d') if self.view == View::Repositories && self.pending.is_none() => {
                if let Some(i) = self.selected() {
                    self.input =
                        Input::confirm(Confirmation::Remove(self.catalog.repos[i].name.clone()));
                }
            }
            KeyCode::Char('d') if self.view == View::Available && self.pending.is_none() => {
                if let Some(i) = self.selected() {
                    let skill = &self.catalog.skills[i];
                    let names = self
                        .manager
                        .installation_paths_here(skill)
                        .iter()
                        .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
                        .collect::<Vec<_>>();
                    if names.is_empty() {
                        self.message = format!("{} is not installed here", skill.pin.source.id());
                    } else {
                        self.input = Input::confirm(Confirmation::Uninstall { names, selected: 0 });
                    }
                }
            }
            KeyCode::Char('d') if self.view == View::Installed && self.pending.is_none() => {
                if let Some(i) = self.selected() {
                    let skill = &self.installed[i];
                    if skill.pin.is_some() {
                        self.input = Input::confirm(Confirmation::Uninstall {
                            names: vec![skill.name.clone()],
                            selected: 0,
                        });
                    } else {
                        self.message = format!("'{}' is not tracked by tutor", skill.name);
                    }
                }
            }
            KeyCode::Char('H') if self.view == View::Available => {
                self.show_hidden = !self.show_hidden;
                self.filter();
            }
            KeyCode::Char('h') if self.view == View::Available && self.pending.is_none() => {
                if let Some(position) = self.state.selected()
                    && let Some(i) = self.selected()
                {
                    let offset = self.state.offset();
                    let skill = &self.catalog.skills[i];
                    let hidden = !skill.hidden;
                    let result = self.manager.set_hidden(skill, hidden).map(|()| {
                        let id = skill.pin.source.id();
                        if hidden {
                            format!("Hidden {id}; press H to include hidden skills")
                        } else {
                            format!("Unhidden {id}")
                        }
                    });
                    let position = if result.is_ok() && hidden && !self.show_hidden {
                        position.saturating_sub(1)
                    } else {
                        position
                    };
                    self.report(result);
                    self.restore_list_position(position, offset);
                }
            }
            KeyCode::Char('i') if self.view == View::Available && self.pending.is_none() => {
                if let Some(i) = self.selected() {
                    let result = self
                        .manager
                        .install(&self.catalog.skills[i], None)
                        .map(|name| format!("Installed {name}"));
                    self.report(result);
                }
            }
            KeyCode::Char('I') if self.view == View::Available && self.pending.is_none() => {
                if let Some(i) = self.selected() {
                    let result = self
                        .manager
                        .install_global(&self.catalog.skills[i])
                        .map(|name| format!("Installed {name} globally"));
                    self.report(result);
                }
            }
            KeyCode::Char('u') if self.view == View::Installed && self.pending.is_none() => {
                if let Some(i) = self.selected() {
                    let name = &self.installed[i].name;
                    let result = self.manager.update(name, &self.catalog).map(|updated| {
                        if updated {
                            format!("Updated {name}")
                        } else {
                            format!("{name} already matches its cached source")
                        }
                    });
                    self.report(result);
                }
            }
            _ => self.navigate(key.code),
        }
        true
    }

    fn restore_list_position(&mut self, position: usize, offset: usize) {
        if let Some(last) = self.visible.len().checked_sub(1) {
            let position = position.min(last);
            self.state.select(Some(position));
            *self.state.offset_mut() = offset.min(position);
        }
    }

    fn navigate(&mut self, key: KeyCode) {
        let Some(i) = self.state.selected() else {
            return;
        };
        let last = self.visible.len() - 1;
        let next = match key {
            KeyCode::Up => i.saturating_sub(1),
            KeyCode::Down => (i + 1).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(10);
                return;
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(10);
                return;
            }
            _ => return,
        };
        if next != i {
            self.state.select(Some(next));
            self.scroll = 0;
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [header, prompt, body, message, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(2),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let [list_area, detail_area] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(body);
        let available = self
            .catalog
            .skills
            .iter()
            .filter(|skill| self.show_hidden || !skill.hidden)
            .count();
        let tabs = Tabs::new([
            format!("Available ({available})"),
            format!("Installed ({})", self.installed.len()),
            format!("Repositories ({})", self.catalog.repos.len()),
        ])
        .style(Style::new().fg(Color::White).bg(Color::Blue))
        .select(self.view as usize)
        .highlight_style(
            Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
        frame.render_widget(tabs, header);
        let input = match &self.input {
            Input::Browse | Input::Confirm { .. } => {
                format!("/ Search: {}", safe(&self.query))
            }
            Input::Search => format!(
                "/ Search: {}▏  (Enter: keep, Esc: clear)",
                safe(&self.query)
            ),
            Input::Add(buffer) => format!("Add <name> <URL or Git path>: {}▏", safe(buffer)),
        };
        frame.render_widget(Paragraph::new(input), prompt);
        let list_block = Block::new()
            .borders(Borders::TOP | Borders::BOTTOM | Borders::LEFT)
            .title(format!(" {} matches ", self.visible.len()));
        let marker_width = if self.state.selected().is_some() {
            Span::raw(SELECTION_MARKER).width()
        } else {
            0
        };
        let row_width = usize::from(list_block.inner(list_area).width).saturating_sub(marker_width);
        let mut items: Vec<_> = self
            .visible
            .iter()
            .map(|&i| {
                let title = self.rows[i].title.as_str();
                if self.view == View::Available {
                    let count = self.catalog.skills[i].installations.len();
                    ListItem::new(available_row(
                        title,
                        self.rows[i].installed_here,
                        self.rows[i].installed_globally,
                        count,
                        row_width,
                    ))
                } else {
                    ListItem::new(title)
                }
            })
            .collect();
        if items.is_empty() {
            items.push(ListItem::new(if self.query.is_empty() {
                "No entries yet"
            } else {
                "No matches"
            }));
        }
        let list = List::new(items)
            .block(list_block)
            .highlight_symbol(SELECTION_MARKER)
            .highlight_style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
        frame.render_stateful_widget(list, list_area, &mut self.state);
        let block = Block::bordered()
            .border_set(border::Set {
                top_left: "┬",
                bottom_left: "┴",
                ..border::PLAIN
            })
            .title(" Details · PgUp/PgDn ");
        let content = block.inner(detail_area);
        let preview = Paragraph::new(self.preview()).wrap(Wrap { trim: false });
        if self.scroll > 0 {
            let max_scroll = preview
                .line_count(content.width)
                .saturating_sub(usize::from(content.height))
                .min(usize::from(u16::MAX)) as u16;
            self.scroll = self.scroll.min(max_scroll);
        }
        frame.render_widget(block, detail_area);
        frame.render_widget(preview.scroll((self.scroll, 0)), content);
        let hint = if !self.message.is_empty() {
            safe(&self.message)
        } else if let Some(warning) = self.catalog.warnings.first() {
            format!("Catalog warning: {}", safe(warning))
        } else if self.catalog.repos.is_empty() {
            "To get started, open Repositories and press a to add a Git source.".into()
        } else {
            "Upstream status compares against the last synced cache.".into()
        };
        frame.render_widget(Paragraph::new(hint).wrap(Wrap { trim: true }), message);
        let action = match self.view {
            View::Available if self.show_hidden => {
                "Enter edit · i install · I global install · d uninstall · h hide/unhide · H exclude hidden"
            }
            View::Available => {
                "Enter edit · i install · I global install · d uninstall · h hide · H show hidden"
            }
            View::Installed => "Enter edit · u update · d uninstall",
            View::Repositories => "a add · d remove",
        };
        frame.render_widget(
            Paragraph::new(format!(
                "Tab switch · ↑↓ select · / search · {action} · s sync · r reload · q quit"
            ))
            .style(Style::new().fg(Color::White).bg(Color::DarkGray)),
            keys,
        );
        self.draw_confirmation(frame);
    }

    fn draw_confirmation(&self, frame: &mut Frame) {
        let Input::Confirm { action, yes } = &self.input else {
            return;
        };
        let (title, question, extra) = match action {
            Confirmation::Uninstall { names, selected } => (
                " Confirm uninstall ",
                format!(
                    "Really uninstall '{}' from this project?",
                    safe(&names[*selected])
                ),
                if names.len() > 1 {
                    format!("\n↑ Copy {} of {} ↓", selected + 1, names.len())
                } else {
                    String::new()
                },
            ),
            Confirmation::Remove(name) => (
                " Confirm unregister ",
                format!("Really unregister '{}' from the library?", safe(name)),
                "\nInstalled files will be kept.".into(),
            ),
        };
        let screen = frame.area();
        let width = screen.width.min(56);
        if width < 3 || screen.height < 3 {
            return;
        }
        let mut lines: Vec<_> = format!("{question}{extra}")
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect();
        let button_style = |selected| {
            if selected {
                Style::new().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::new()
            }
        };
        let hotkey = |style: Style| style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        let yes_style = button_style(*yes);
        let no_style = button_style(!yes);
        lines.extend([
            Line::default(),
            Line::from(vec![
                Span::styled("[", yes_style),
                Span::styled("y", hotkey(yes_style)),
                Span::styled("es]", yes_style),
                Span::raw("  "),
                Span::styled("[", no_style),
                Span::styled("n", hotkey(no_style)),
                Span::styled("o]", no_style),
            ]),
        ]);
        let dialog = Paragraph::new(lines).centered().wrap(Wrap { trim: true });
        let height = (dialog.line_count(width - 2) + 2).min(usize::from(screen.height)) as u16;
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, area);
        frame.render_widget(
            dialog
                .block(Block::bordered().title(title).border_style(Color::Yellow))
                .style(Style::new().fg(Color::White).bg(Color::DarkGray)),
            area,
        );
    }

    fn preview(&self) -> String {
        let Some(i) = self.selected() else {
            return String::new();
        };
        match self.view {
            View::Available => {
                let skill = &self.catalog.skills[i];
                use std::fmt::Write;
                let mut details = format!(
                    "{}\n{}\nSource path: {}/SKILL.md\nCommit: {}\nInstalled in {} tracked projects\n",
                    safe(&skill.pin.source.id()),
                    safe(&skill.pin.source.url),
                    safe(&skill.pin.source.path),
                    skill.pin.revision,
                    skill.installations.len()
                );
                for path in skill.installations.values().flatten() {
                    let _ = writeln!(details, "  {}", safe(&path.to_string_lossy()));
                }
                format!("{details}\n{}", multiline(&skill.text))
            }
            View::Installed => {
                let row = &self.installed[i];
                let mut details = format!("{}\n{}\n", safe(&row.name), row.status(&self.catalog));
                if let Some(pin) = &row.pin {
                    use std::fmt::Write;
                    let _ = write!(
                        details,
                        "Source: {}\n{}\nSource path: {}/SKILL.md\nInstalled commit: {}\n",
                        safe(&pin.source.id()),
                        safe(&pin.source.url),
                        safe(&pin.source.path),
                        safe(&pin.revision)
                    );
                    if let Some(skill) = self.catalog.find(&pin.source) {
                        let _ = writeln!(details, "Cached commit: {}", skill.pin.revision);
                    }
                }
                format!("{details}\n{}", multiline(&row.text))
            }
            View::Repositories => {
                let repo = &self.catalog.repos[i];
                let ids = skill_ids(
                    self.catalog
                        .skills
                        .iter()
                        .filter(|skill| skill.pin.source.repo == repo.name),
                );
                let count = ids.len();
                let label = if count == 1 { "skill" } else { "skills" };
                let mut details = format!(
                    "{}\n{}\n{count} {label} in the cache",
                    repo.name,
                    safe(&repo.url)
                );
                for id in ids {
                    details.push_str("\n  ");
                    details.push_str(&safe(&id));
                }
                details
            }
        }
    }
}

fn editor_command(editor: &str, path: &Path) -> Result<Command> {
    let mut command = if Path::new(editor).is_file() {
        Command::new(editor)
    } else {
        let parts = shell_words::split(editor).context("Invalid editor command")?;
        let (program, args) = parts.split_first().context("No editor configured")?;
        let mut command = Command::new(program);
        command.args(args);
        command
    };
    command.arg(path);
    Ok(command)
}

fn visible_rows(rows: &[Row], query: &str, show_hidden: bool) -> Vec<usize> {
    let query = query.to_lowercase();
    let mut visible: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| (show_hidden || !row.hidden) && matches(&row.index, &query))
        .map(|(i, _)| i)
        .collect();
    // Keep the catalog's popularity order within each group.
    visible.sort_by_key(|&i| !rows[i].installed_here);
    visible
}

fn available_row(
    title: &str,
    installed_here: bool,
    installed_globally: bool,
    count: usize,
    width: usize,
) -> Line<'_> {
    let marker = Span::raw(match (installed_here, installed_globally) {
        (true, true) => "✓◎ ",
        (true, false) => "✓  ",
        (false, true) => " ◎ ",
        (false, false) => "   ",
    });
    let title = Span::raw(title);
    let badge = Span::raw(format!("↓ {count}"));
    let content_width = width.saturating_sub(marker.width());
    let badge_width = badge.width();
    if content_width < badge_width + 2 {
        return Line::from(vec![marker, title]);
    }

    let title_budget = content_width - badge_width - 1;
    let mut clipped = String::new();
    let mut used = 0;
    for grapheme in title.styled_graphemes(Style::default()) {
        let size = Span::raw(grapheme.symbol).width();
        if used + size > title_budget {
            break;
        }
        clipped.push_str(grapheme.symbol);
        used += size;
    }
    Line::from(vec![
        marker,
        Span::raw(clipped),
        Span::raw(" ".repeat(content_width - badge_width - used)),
        badge,
    ])
}

pub fn safe(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub fn multiline(text: &str) -> String {
    text.lines().map(safe).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn test_manager(temp: &tempfile::TempDir, extra_skills: &[&str]) -> Result<Manager> {
        let repo = temp.path().join("source");
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        std::fs::create_dir(&repo)?;
        std::fs::create_dir(&project)?;
        std::fs::create_dir(&home)?;
        std::fs::write(repo.join("SKILL.md"), "Example skill\n")?;
        for name in extra_skills {
            let directory = repo.join(name);
            std::fs::create_dir(&directory)?;
            std::fs::write(directory.join("SKILL.md"), "Example skill\n")?;
        }
        for args in [
            &["init", "-b", "main"][..],
            &["add", "."],
            &["commit", "-m", "Add skill"],
        ] {
            let output = std::process::Command::new("git")
                .current_dir(&repo)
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
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let manager = Manager::new(project, temp.path().join("data"), Some(home))?;
        manager.add_repo("example", repo.to_str().unwrap())?;
        Ok(manager)
    }

    #[test]
    fn editor_uses_the_manifest_from_the_selected_tab() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let manager = test_manager(&temp, &[])?;
        let catalog = manager.catalog()?;
        manager.install(&catalog.skills[0], Some("custom"))?;
        let mut app = App::new(manager)?;
        let cached = app.editor_path()?.unwrap();
        assert!(cached.starts_with(temp.path().join("data/repos").canonicalize()?));
        assert_eq!(cached.file_name().unwrap(), "SKILL.md");

        app.switch(View::Installed);
        let installed = temp
            .path()
            .canonicalize()?
            .join("project/.agents/skills/custom/SKILL.md");
        assert_eq!(app.editor_path()?, Some(installed.clone()));
        std::fs::remove_file(installed)?;
        assert!(app.editor_path().is_err());

        app.switch(View::Repositories);
        assert_eq!(app.editor_path()?, None);
        Ok(())
    }

    #[test]
    fn editor_command_preserves_quoted_arguments_and_skill_path() -> Result<()> {
        let path = Path::new("a skill/SKILL.md");
        let command = editor_command("code --wait --flag 'two words'", path)?;
        assert_eq!(command.get_program(), "code");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--wait", "--flag", "two words", "a skill/SKILL.md"]
        );
        Ok(())
    }

    #[test]
    fn uppercase_i_installs_to_home_without_touching_the_project() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut app = App::new(test_manager(&temp, &[])?)?;
        let home = temp.path().join("home");
        let project = temp.path().join("project");
        let key = KeyEvent::new(KeyCode::Char('I'), KeyModifiers::SHIFT);
        app.key(key);
        assert_eq!(app.message, "Installed example globally");
        let installed = home.join(".agents/skills/example/SKILL.md");
        assert_eq!(std::fs::read_to_string(&installed)?, "Example skill\n");
        assert!(home.join(".skills.lock.toml").is_file());
        assert!(!project.join(".agents").exists());
        assert!(!project.join(".skills.lock.toml").exists());
        assert!(!app.rows[0].installed_here);
        assert!(app.rows[0].installed_globally);

        std::fs::write(&installed, "Local edit\n")?;
        app.key(key);
        assert!(app.message.contains("already tracked"));
        assert_eq!(std::fs::read_to_string(&installed)?, "Local edit\n");
        std::fs::remove_file(installed)?;
        app.reload()?;
        assert!(!app.rows[0].installed_globally);
        Ok(())
    }

    #[test]
    fn available_tab_uninstalls_only_the_confirmed_local_copy() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let manager = test_manager(&temp, &[])?;
        let project = temp.path().join("project");
        let catalog = manager.catalog()?;
        let skill = &catalog.skills[0];
        for name in ["first", "second"] {
            manager.install(skill, Some(name))?;
        }
        let installs = project.join(".agents/skills");
        std::fs::write(installs.join("first/SKILL.md"), "Local edit\n")?;
        let mut app = App::new(manager)?;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.key(key(KeyCode::Char('d')));
        app.key(key(KeyCode::Esc));
        assert!(installs.join("second/SKILL.md").is_file());

        app.key(key(KeyCode::Char('d')));
        app.key(key(KeyCode::Char('y')));
        assert!(app.message.contains("local changes"));

        app.key(key(KeyCode::Char('d')));
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Enter));
        assert!(matches!(app.input, Input::Browse));
        assert!(installs.join("second/SKILL.md").is_file());

        app.key(key(KeyCode::Char('d')));
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Left));
        app.key(key(KeyCode::Right));
        let mut terminal = Terminal::new(TestBackend::new(80, 20))?;
        terminal.draw(|frame| app.draw(frame))?;
        let buffer = terminal.backend().buffer();
        let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(1).starts_with("/ Search:"));
        assert!((2..19).any(|y| row(y).contains("Really uninstall 'second' from this project?")));
        assert!((2..19).any(|y| row(y).contains("↑ Copy 2 of 2 ↓")));
        let buttons = (2..19).find(|&y| row(y).contains("[yes]  [no]")).unwrap();
        let yes = (0..80)
            .find(|&x| buffer[(x, buttons)].symbol() == "y")
            .unwrap();
        let no = (0..80)
            .find(|&x| buffer[(x, buttons)].symbol() == "n")
            .unwrap();
        assert!(
            buffer[(yes, buttons)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        assert!(
            buffer[(no, buttons)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
        assert_eq!(buffer[(no, buttons)].bg, Color::Cyan);
        app.key(key(KeyCode::Left));
        app.key(key(KeyCode::Enter));
        assert_eq!(app.message, "Uninstalled second");
        assert!(installs.join("first/SKILL.md").is_file());
        assert!(!installs.join("second").exists());
        Ok(())
    }

    #[test]
    fn hiding_a_skill_selects_the_previous_visible_row() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut app = App::new(test_manager(&temp, &["first", "second", "third"])?)?;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.state.select(Some(3));
        *app.state.offset_mut() = 1;
        app.key(key(KeyCode::Char('h')));
        assert_eq!(app.state.selected(), Some(2));
        assert_eq!(app.state.offset(), 1);
        assert_eq!(app.rows[app.selected().unwrap()].title, "example:second");

        app.state.select(Some(0));
        app.key(key(KeyCode::Char('h')));
        assert_eq!(app.rows[app.selected().unwrap()].title, "example:first");

        app.key(key(KeyCode::Char('H')));
        app.state.select(Some(1));
        app.key(key(KeyCode::Char('h')));
        assert_eq!(app.state.selected(), Some(1));
        assert!(app.rows[app.selected().unwrap()].hidden);
        Ok(())
    }

    #[test]
    fn installed_skills_come_first_without_bypassing_filters() {
        let row = |index: &str, installed_here, hidden| Row {
            title: index.into(),
            index: index.into(),
            hidden,
            installed_here,
            installed_globally: false,
        };
        let rows = [
            row("match one", false, false),
            row("match two", false, false),
            row("match three", true, false),
            row("match four", true, false),
            row("match five", true, true),
            row("excluded", true, false),
        ];
        assert_eq!(visible_rows(&rows, "MATCH", false), [2, 3, 0, 1]);
        assert_eq!(visible_rows(&rows, "MATCH", true), [2, 3, 4, 0, 1]);
    }

    #[test]
    fn skill_names_and_install_counts_align_across_rows() -> Result<()> {
        let mut terminal = Terminal::new(TestBackend::new(16, 4))?;
        let mut state = ListState::default().with_selected(Some(0));
        terminal.draw(|frame| {
            let list = List::new([
                available_row("repo:a", true, true, 1, 12),
                available_row("repo:界界界", false, false, 12, 12),
            ])
            .block(Block::bordered())
            .highlight_symbol(SELECTION_MARKER);
            frame.render_stateful_widget(list, frame.area(), &mut state);
        })?;
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(1, 1)].symbol(), "›");
        assert_eq!(buffer[(3, 1)].symbol(), "✓");
        assert_eq!(buffer[(3, 2)].symbol(), " ");
        assert_eq!(buffer[(4, 1)].symbol(), "◎");
        assert_eq!(buffer[(4, 2)].symbol(), " ");
        assert_eq!(buffer[(6, 1)].symbol(), "r");
        assert_eq!(buffer[(6, 2)].symbol(), "r");
        assert_eq!(buffer[(12, 1)].symbol(), "↓");
        assert_eq!(buffer[(14, 1)].symbol(), "1");
        assert_eq!(buffer[(11, 2)].symbol(), "↓");
        assert_eq!(buffer[(13, 2)].symbol(), "1");
        assert_eq!(buffer[(14, 2)].symbol(), "2");
        Ok(())
    }

    #[test]
    fn a_badge_that_cannot_fit_does_not_replace_the_title() {
        assert_eq!(
            available_row("repo:a", true, false, 12, 4),
            Line::from(vec![Span::raw("✓  "), Span::raw("repo:a")])
        );
    }
}
