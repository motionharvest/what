mod cli;
mod tasks;

use std::{
    env, fs,
    io::{self, Stdout, Write},
    path::Path,
    process::{self, Command},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, MouseEvent, MouseEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    prelude::*,
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Terminal,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Settings {
    prompt: String,
}

#[derive(Clone)]
struct BlockedDependency {
    id: String,
    title: String,
    status: tasks::Status,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryField {
    Title,
    Status,
    DependsOn,
    Notes,
}

struct EntryForm {
    title: String,
    title_cursor: usize,
    status: tasks::Status,
    depends_on: String,
    depends_on_cursor: usize,
    notes: String,
    notes_cursor: usize,
    field: EntryField,
}

/// Which list-lifecycle operation the list form is collecting input for.
#[derive(Clone, PartialEq, Eq)]
enum ListFormMode {
    Create,
    Rename {
        key: String,
    },
    Delete {
        key: String,
        display_name: String,
        task_count: usize,
    },
}

struct ListForm {
    mode: ListFormMode,
    /// Display name being typed. Unused by Delete, which takes no text.
    name: String,
    name_cursor: usize,
    /// Display names a delete can move orphaned tasks to; empty when the list
    /// being deleted has no tasks.
    reassign: Vec<String>,
    reassign_idx: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EnterAction {
    Submit,
    TaskActionMode,
}

struct EnterContext<'a> {
    task: &'a str,
    focused_task: bool,
}

fn enter_action(ctx: EnterContext<'_>) -> EnterAction {
    if !ctx.task.trim().is_empty() {
        EnterAction::Submit
    } else if ctx.focused_task {
        EnterAction::TaskActionMode
    } else {
        EnterAction::Submit
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KeyOutcome {
    Handled,
    EditTask,
    EditEntryNotes,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MouseOutcome {
    Handled,
    EditTask,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FocusLevel {
    Entry,
    Lists,
    Status,
}

fn command_in_path(name: &str) -> bool {
    if Path::new(name).is_file() {
        return true;
    }
    env::var_os("PATH")
        .map(|paths| env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

fn default_editor() -> String {
    if command_in_path("micro") {
        "micro".to_string()
    } else {
        "nano".to_string()
    }
}

fn preferred_editor() -> String {
    env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(default_editor)
}

fn run_editor_on_path(path: &Path) -> Result<std::process::ExitStatus> {
    let editor = preferred_editor();
    let mut parts = editor.split_whitespace();
    let Some(cmd) = parts.next() else {
        anyhow::bail!("Invalid EDITOR setting");
    };

    let mut command = Command::new(cmd);
    command.args(parts);
    command.arg(path);
    Ok(command.status()?)
}

fn suspend_for_external_editor(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    Write::flush(terminal.backend_mut())?;
    Ok(())
}

fn resume_after_external_editor(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    enable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        EnterAlternateScreen,
        crossterm::event::EnableMouseCapture
    )?;
    let size = terminal.size()?;
    terminal.resize(size)?;
    terminal.clear()?;
    terminal.hide_cursor()?;
    drain_pending_input()?;
    Ok(())
}

fn with_external_editor(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    edit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    suspend_for_external_editor(terminal)?;
    let result = edit();
    resume_after_external_editor(terminal)?;
    result
}

struct App {
    prompt: String,
    task: String,
    task_cursor: usize,
    sent_at: Option<Instant>,
    tasks: Vec<tasks::TaskDocument>,
    lists: Vec<tasks::ListEntry>,
    active_list: String,
    list_load_warnings: Vec<String>,
    status_line: Option<String>,
    tasks_dir: &'static Path,
    focused_task: Option<String>,
    task_action_mode: bool,
    blocked_modal: Option<Vec<BlockedDependency>>,
    detail_task_id: Option<String>,
    entry_form: Option<EntryForm>,
    list_form: Option<ListForm>,
    active_tab: tasks::Status,
    focus_level: FocusLevel,
    task_scroll_offset: usize,
}

impl App {
    fn load() -> Self {
        let settings_path = ".what.json";
        let prompt = fs::read_to_string(settings_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Settings>(&s).ok())
            .map(|s| s.prompt)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Task:".to_string());

        let mut app = Self {
            prompt,
            task: String::new(),
            task_cursor: 0,
            sent_at: None,
            tasks: Vec::new(),
            lists: Vec::new(),
            active_list: tasks::DEFAULT_LIST_NAME.to_string(),
            list_load_warnings: Vec::new(),
            status_line: None,
            tasks_dir: Path::new(tasks::WHAT_DIR),
            focused_task: None,
            task_action_mode: false,
            blocked_modal: None,
            detail_task_id: None,
            entry_form: None,
            list_form: None,
            active_tab: tasks::Status::Backlog,
            focus_level: FocusLevel::Entry,
            task_scroll_offset: 0,
        };
        app.refresh_list();
        if !app.list_load_warnings.is_empty() {
            app.status_line = Some(app.list_load_warnings.join("; "));
        }
        app
    }

    fn refresh_list(&mut self) {
        match tasks::load_tasks_with_registry(
            self.tasks_dir,
            &tasks::list_registry_path(self.tasks_dir),
        ) {
            Ok((tasks, lists, warnings)) => {
                self.tasks = tasks;
                self.lists = lists;
                if !self.lists.iter().any(|entry| entry.display_name == self.active_list) {
                    self.active_list = tasks::DEFAULT_LIST_NAME.to_string();
                }
                self.list_load_warnings = warnings;
                if self.list_load_warnings.is_empty() {
                    self.status_line = None;
                }
            }
            Err(err) => {
                self.tasks.clear();
                self.status_line = Some(format!("Failed to load tasks: {err}"));
            }
        }
    }

    fn reconcile_focus_after_external_change(&mut self) {
        let task_exists = |id: &str| self.tasks.iter().any(|t| t.frontmatter.id == id);

        if let Some(id) = &self.focused_task {
            if !task_exists(id) {
                self.focused_task = None;
                self.task_action_mode = false;
            }
        }

        if let Some(id) = &self.detail_task_id {
            if !task_exists(id) {
                self.detail_task_id = None;
            }
        }
    }

    fn set_active_list(&mut self, name: String) {
        if self.active_list != name {
            self.active_list = name;
            self.active_tab = tasks::Status::Backlog;
            self.focused_task = None;
            self.task_action_mode = false;
            self.task_scroll_offset = 0;
        }
    }

    fn reset_task_scroll(&mut self) {
        self.task_scroll_offset = 0;
    }

    fn next_list_name(&self) -> String {
        if self.lists.is_empty() {
            return self.active_list.clone();
        }
        let idx = self
            .lists
            .iter()
            .position(|entry| entry.display_name == self.active_list)
            .unwrap_or(0);
        let next = (idx + 1) % self.lists.len();
        self.lists[next].display_name.clone()
    }

    fn prev_list_name(&self) -> String {
        if self.lists.is_empty() {
            return self.active_list.clone();
        }
        let idx = self
            .lists
            .iter()
            .position(|entry| entry.display_name == self.active_list)
            .unwrap_or(0);
        let prev = if idx == 0 {
            self.lists.len() - 1
        } else {
            idx - 1
        };
        self.lists[prev].display_name.clone()
    }

    fn cycle_list(&mut self, forward: bool) {
        let name = if forward {
            self.next_list_name()
        } else {
            self.prev_list_name()
        };
        self.set_active_list(name);
    }

    fn submit(&mut self) {
        let task = self.task.trim();
        if task.is_empty() {
            return;
        }

        if tasks::create_task_with_fields(
            self.tasks_dir,
            task,
            self.active_tab,
            &self.active_list,
            Vec::new(),
            "",
        )
        .is_ok()
        {
            self.refresh_list();
        } else {
            self.status_line = Some("Failed to create task".to_string());
        }

        self.task.clear();
        self.task_cursor = 0;
        self.sent_at = Some(Instant::now());
    }

    fn open_entry_form(&mut self) {
        self.entry_form = Some(EntryForm {
            title: self.task.trim().to_string(),
            title_cursor: self.task.trim().len(),
            status: self.active_tab,
            depends_on: String::new(),
            depends_on_cursor: 0,
            notes: String::new(),
            notes_cursor: 0,
            field: EntryField::Title,
        });
    }

    fn submit_entry_form(&mut self) {
        let Some(form) = self.entry_form.take() else {
            return;
        };

        let depends_on = parse_depends_on_input(&form.depends_on);
        match tasks::create_task_with_fields(
            self.tasks_dir,
            &form.title,
            form.status,
            &self.active_list,
            depends_on,
            &form.notes,
        ) {
            Ok(_) => {
                self.refresh_list();
                self.task.clear();
                self.task_cursor = 0;
                self.sent_at = Some(Instant::now());
                self.status_line = Some("Created task from entry form".to_string());
            }
            Err(err) => {
                self.entry_form = Some(form);
                self.status_line = Some(format!("Failed to create task: {err}"));
            }
        }
    }

    fn active_list_entry(&self) -> Option<&tasks::ListEntry> {
        self.lists
            .iter()
            .find(|entry| entry.display_name == self.active_list)
    }

    fn open_list_create_form(&mut self) {
        self.list_form = Some(ListForm {
            mode: ListFormMode::Create,
            name: String::new(),
            name_cursor: 0,
            reassign: Vec::new(),
            reassign_idx: 0,
        });
    }

    fn open_list_rename_form(&mut self) {
        let Some(entry) = self.active_list_entry() else {
            self.status_line = Some("No list selected to rename".to_string());
            return;
        };
        let name = entry.display_name.clone();
        self.list_form = Some(ListForm {
            mode: ListFormMode::Rename {
                key: entry.slug.clone(),
            },
            name_cursor: name.len(),
            name,
            reassign: Vec::new(),
            reassign_idx: 0,
        });
    }

    fn open_list_delete_form(&mut self) {
        let Some(entry) = self.active_list_entry() else {
            self.status_line = Some("No list selected to delete".to_string());
            return;
        };

        // Mirror the guards in tasks::remove_list so the form is never opened
        // for a delete that cannot succeed.
        if entry.slug == "default" {
            self.status_line = Some("Cannot delete the default Inbox list".to_string());
            return;
        }
        if self.lists.len() == 1 {
            self.status_line = Some("Cannot delete the last list".to_string());
            return;
        }

        let display_name = entry.display_name.clone();
        let key = entry.slug.clone();
        let task_count = tasks::count_tasks_in_list(&self.tasks, &display_name);
        let reassign: Vec<String> = if task_count > 0 {
            self.lists
                .iter()
                .filter(|other| other.display_name != display_name)
                .map(|other| other.display_name.clone())
                .collect()
        } else {
            Vec::new()
        };

        self.list_form = Some(ListForm {
            mode: ListFormMode::Delete {
                key,
                display_name,
                task_count,
            },
            name: String::new(),
            name_cursor: 0,
            reassign,
            reassign_idx: 0,
        });
    }

    fn submit_list_form(&mut self) {
        let Some(form) = self.list_form.take() else {
            return;
        };

        let name = form.name.trim().to_string();
        let result = match &form.mode {
            ListFormMode::Create => {
                tasks::add_list(self.tasks_dir, None, &name).map(|entry| {
                    (
                        entry.display_name.clone(),
                        format!("Created list {}", entry.display_name),
                    )
                })
            }
            ListFormMode::Rename { key } => tasks::rename_list(self.tasks_dir, key, &name)
                .map(|entry| {
                    (
                        entry.display_name.clone(),
                        format!("Renamed list to {}", entry.display_name),
                    )
                }),
            ListFormMode::Delete {
                key,
                display_name,
                task_count,
            } => {
                let target = form.reassign.get(form.reassign_idx).cloned();
                tasks::remove_list(self.tasks_dir, key, target.as_deref()).map(|_| {
                    let moved = match (*task_count, target.as_deref()) {
                        (0, _) => String::new(),
                        (n, Some(to)) => format!(" ({n} task(s) moved to {to})"),
                        (n, None) => format!(" ({n} task(s) moved to Inbox)"),
                    };
                    (
                        target.unwrap_or_else(|| tasks::DEFAULT_LIST_NAME.to_string()),
                        format!("Deleted list {display_name}{moved}"),
                    )
                })
            }
        };

        match result {
            Ok((active_list, message)) => {
                self.refresh_list();
                // Follow the list the operation landed on: the new one on
                // create, the renamed one on rename, the reassign target on
                // delete.
                if self
                    .lists
                    .iter()
                    .any(|entry| entry.display_name == active_list)
                {
                    self.set_active_list(active_list);
                }
                self.focus_lists();
                self.status_line = Some(message);
            }
            Err(err) => {
                self.list_form = Some(form);
                self.status_line = Some(err.to_string());
            }
        }
    }

    fn handle_list_form_key(&mut self, key: KeyEvent) -> KeyOutcome {
        if matches!(key.code, KeyCode::Esc) {
            self.list_form = None;
            return KeyOutcome::Handled;
        }
        if matches!(key.code, KeyCode::Enter) {
            self.submit_list_form();
            return KeyOutcome::Handled;
        }

        let Some(form) = self.list_form.as_mut() else {
            return KeyOutcome::Handled;
        };

        // Delete has no text field; its arrows pick the reassign target.
        if matches!(form.mode, ListFormMode::Delete { .. }) {
            if !form.reassign.is_empty() {
                match key.code {
                    KeyCode::Left | KeyCode::Up | KeyCode::BackTab => {
                        form.reassign_idx = if form.reassign_idx == 0 {
                            form.reassign.len() - 1
                        } else {
                            form.reassign_idx - 1
                        };
                    }
                    KeyCode::Right | KeyCode::Down | KeyCode::Tab => {
                        form.reassign_idx = (form.reassign_idx + 1) % form.reassign.len();
                    }
                    _ => {}
                }
            }
            return KeyOutcome::Handled;
        }

        match key.code {
            KeyCode::Left => {
                form.name_cursor = prev_char_boundary(&form.name, form.name_cursor);
            }
            KeyCode::Right => {
                form.name_cursor = next_char_boundary(&form.name, form.name_cursor);
            }
            KeyCode::Home => form.name_cursor = 0,
            KeyCode::End => form.name_cursor = form.name.len(),
            KeyCode::Backspace if form.name_cursor > 0 => {
                let prev = prev_char_boundary(&form.name, form.name_cursor);
                form.name.drain(prev..form.name_cursor);
                form.name_cursor = prev;
            }
            KeyCode::Delete if form.name_cursor < form.name.len() => {
                let next = next_char_boundary(&form.name, form.name_cursor);
                form.name.drain(form.name_cursor..next);
            }
            KeyCode::Char(c) => {
                form.name.insert(form.name_cursor, c);
                form.name_cursor += c.len_utf8();
            }
            _ => {}
        }
        KeyOutcome::Handled
    }

    fn handle_entry_form_key(&mut self, key: KeyEvent) -> KeyOutcome {
        if matches!(key.code, KeyCode::Esc) {
            self.entry_form = None;
            return KeyOutcome::Handled;
        }

        if matches!(key.code, KeyCode::F(3)) {
            self.submit_entry_form();
            return KeyOutcome::Handled;
        }

        let Some(form) = self.entry_form.as_mut() else {
            return KeyOutcome::Handled;
        };

        match key.code {
            KeyCode::Tab => {
                form.field = next_entry_field(form.field);
            }
            KeyCode::BackTab => {
                form.field = prev_entry_field(form.field);
            }
            KeyCode::Enter => {
                if form.field == EntryField::Status {
                    form.status = next_status(form.status);
                } else if form.field == EntryField::Notes {
                    return KeyOutcome::EditEntryNotes;
                } else {
                    form.field = next_entry_field(form.field);
                }
            }
            KeyCode::Left => {
                if form.field == EntryField::Status {
                    form.status = prev_status(form.status);
                } else {
                    let (text, cursor) = entry_field_text_and_cursor_mut(form);
                    *cursor = prev_char_boundary(text, *cursor);
                }
            }
            KeyCode::Right => {
                if form.field == EntryField::Status {
                    form.status = next_status(form.status);
                } else {
                    let (text, cursor) = entry_field_text_and_cursor_mut(form);
                    *cursor = next_char_boundary(text, *cursor);
                }
            }
            KeyCode::Home => {
                if form.field != EntryField::Status {
                    let (_, cursor) = entry_field_text_and_cursor_mut(form);
                    *cursor = 0;
                }
            }
            KeyCode::End => {
                if form.field != EntryField::Status {
                    let (text, cursor) = entry_field_text_and_cursor_mut(form);
                    *cursor = text.len();
                }
            }
            KeyCode::Backspace => {
                if form.field != EntryField::Status {
                    let (text, cursor) = entry_field_text_and_cursor_mut(form);
                    if *cursor > 0 {
                        let prev = prev_char_boundary(text, *cursor);
                        text.drain(prev..*cursor);
                        *cursor = prev;
                    }
                }
            }
            KeyCode::Delete => {
                if form.field != EntryField::Status {
                    let (text, cursor) = entry_field_text_and_cursor_mut(form);
                    if *cursor < text.len() {
                        let next = next_char_boundary(text, *cursor);
                        text.drain(*cursor..next);
                    }
                }
            }
            KeyCode::Char(c) => match form.field {
                EntryField::Status => {
                    form.status = match c {
                        'b' | 'B' => tasks::Status::Backlog,
                        'r' | 'R' => tasks::Status::Ready,
                        'i' | 'I' => tasks::Status::InProgress,
                        's' | 'S' => tasks::Status::Stopped,
                        'd' | 'D' => tasks::Status::Done,
                        _ => form.status,
                    };
                }
                _ => {
                    let (text, cursor) = entry_field_text_and_cursor_mut(form);
                    text.insert(*cursor, c);
                    *cursor += c.len_utf8();
                }
            },
            _ => {}
        }
        KeyOutcome::Handled
    }

    fn edit_entry_notes_in_editor(&mut self) -> Result<()> {
        let Some(form) = self.entry_form.as_mut() else {
            return Ok(());
        };

        let mut tmp = env::temp_dir();
        tmp.push(format!(
            "what-notes-{:06x}.md",
            rand::random::<u32>() & 0xFFFFFF
        ));
        fs::write(&tmp, &form.notes)?;

        match run_editor_on_path(&tmp) {
            Ok(status) if status.success() => {
                let updated = fs::read_to_string(&tmp).unwrap_or_else(|_| form.notes.clone());
                form.notes = updated;
                form.notes_cursor = form.notes.len();
                self.status_line = Some("Updated notes in editor".to_string());
            }
            Ok(status) => {
                self.status_line = Some(format!("Editor exited with status {status}"));
            }
            Err(err) => {
                self.status_line = Some(format!("Failed to launch editor: {err}"));
            }
        }

        let _ = fs::remove_file(&tmp);
        Ok(())
    }

    fn tick(&mut self) {
        if matches!(self.sent_at, Some(t) if t.elapsed() >= Duration::from_secs(1)) {
            self.sent_at = None;
        }
    }

    fn handle_key(&mut self, key: KeyEvent, area: Rect) -> KeyOutcome {
        if self.detail_task_id.is_some() {
            return KeyOutcome::Handled;
        }

        if self.entry_form.is_some() {
            return self.handle_entry_form_key(key);
        }

        if self.list_form.is_some() {
            return self.handle_list_form_key(key);
        }

        if self.task_action_mode {
            self.focus_status();
            match key.code {
                KeyCode::Enter => {
                    return KeyOutcome::EditTask;
                }
                KeyCode::Esc => {
                    self.task_action_mode = false;
                }
                KeyCode::Delete => self.delete_focused_task(),
                KeyCode::Char('b') => self.move_focused_task(tasks::Status::Backlog),
                KeyCode::Char('r') => self.move_focused_task(tasks::Status::Ready),
                KeyCode::Char('i') => self.move_focused_task(tasks::Status::InProgress),
                KeyCode::Char('s') => self.move_focused_task(tasks::Status::Stopped),
                KeyCode::Char('d') => self.move_focused_task(tasks::Status::Done),
                KeyCode::Left => self.move_focused_task_by_step(false),
                KeyCode::Right => self.move_focused_task_by_step(true),
                KeyCode::Up => {
                    self.reorder_focused_task(true, area);
                }
                KeyCode::Down => {
                    self.reorder_focused_task(false, area);
                }
                _ => {}
            }
            return KeyOutcome::Handled;
        }

        match key.code {
            KeyCode::Char(c) if self.focus_level == FocusLevel::Lists => match c {
                'n' | 'N' => self.open_list_create_form(),
                'r' | 'R' => self.open_list_rename_form(),
                'd' | 'D' => self.open_list_delete_form(),
                _ => {}
            },
            KeyCode::Char(c) => {
                if (c == 'a' || c == 'A') && self.focused_task.is_some() && self.task.is_empty() {
                    self.focus_status();
                    self.task_action_mode = true;
                } else if (c == 'v' || c == 'V') && self.focused_task.is_some() && self.task.is_empty() {
                    self.focus_status();
                    self.detail_task_id = self.focused_task.clone();
                } else if self.focus_level == FocusLevel::Entry {
                    self.begin_input_edit();
                    self.task.insert(self.task_cursor, c);
                    self.task_cursor += c.len_utf8();
                }
            }
            KeyCode::Backspace => {
                if self.focus_level == FocusLevel::Entry && self.task_cursor > 0 {
                    let prev = prev_char_boundary(&self.task, self.task_cursor);
                    self.task.drain(prev..self.task_cursor);
                    self.task_cursor = prev;
                }
            }
            KeyCode::Delete => {
                if self.focused_task.is_some() && self.focus_level == FocusLevel::Status {
                    self.delete_focused_task();
                } else if self.focus_level == FocusLevel::Entry {
                    self.begin_input_edit();
                    if self.task_cursor < self.task.len() {
                        let next = next_char_boundary(&self.task, self.task_cursor);
                        self.task.drain(self.task_cursor..next);
                    }
                }
            }
            KeyCode::Left => match self.focus_level {
                FocusLevel::Entry => {
                    self.task_cursor = prev_char_boundary(&self.task, self.task_cursor);
                }
                FocusLevel::Lists => self.cycle_list(false),
                FocusLevel::Status if !self.task_action_mode => {
                    self.active_tab = prev_status(self.active_tab);
                    self.reset_task_scroll();
                }
                _ => {}
            },
            KeyCode::Right => match self.focus_level {
                FocusLevel::Entry => {
                    self.task_cursor = next_char_boundary(&self.task, self.task_cursor);
                }
                FocusLevel::Lists => self.cycle_list(true),
                FocusLevel::Status if !self.task_action_mode => {
                    self.active_tab = next_status(self.active_tab);
                    self.reset_task_scroll();
                }
                _ => {}
            },
            KeyCode::Home => {
                if self.focus_level == FocusLevel::Entry {
                    self.task_cursor = 0;
                }
            }
            KeyCode::End => {
                if self.focus_level == FocusLevel::Entry {
                    self.task_cursor = self.task.len();
                }
            }
            KeyCode::Tab => match self.focus_level {
                FocusLevel::Lists => self.cycle_list(true),
                FocusLevel::Status => {
                    self.active_tab = next_status(self.active_tab);
                    self.reset_task_scroll();
                }
                _ => {}
            },
            KeyCode::BackTab => match self.focus_level {
                FocusLevel::Lists => self.cycle_list(false),
                FocusLevel::Status => {
                    self.active_tab = prev_status(self.active_tab);
                    self.reset_task_scroll();
                }
                _ => {}
            },
            KeyCode::F(2) => {
                if self.focused_task.is_none() || !self.task.trim().is_empty() {
                    self.begin_input_edit();
                    self.open_entry_form();
                }
            }
            KeyCode::Enter => match enter_action(EnterContext {
                task: &self.task,
                focused_task: self.focused_task.is_some(),
            }) {
                EnterAction::Submit => self.submit(),
                EnterAction::TaskActionMode => {
                    self.focus_status();
                    self.task_action_mode = true;
                }
            },
            KeyCode::Up => {
                if self.task.is_empty() && self.focus_level == FocusLevel::Status {
                    self.focus_prev_task(area);
                }
            }
            KeyCode::Down => match self.focus_level {
                FocusLevel::Entry if self.task.is_empty() => self.focus_lists(),
                FocusLevel::Lists => self.focus_status(),
                FocusLevel::Status if self.task.is_empty() => self.focus_next_task(area),
                _ => {}
            },
            _ => {}
        }
        KeyOutcome::Handled
    }

    fn move_focused_task(&mut self, status: tasks::Status) {
        let Some(id) = self.focused_task.clone() else {
            return;
        };

        match tasks::move_task(self.tasks_dir, &id, status) {
            Ok(()) => {
                self.status_line = Some(format!("Moved {id} to {}", status.as_header()));
                self.refresh_list();
                self.active_tab = status;
                self.reset_task_scroll();
                self.focused_task = Some(id);
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.starts_with("Blocked by unmet dependencies:") {
                    let ids = msg
                        .trim_start_matches("Blocked by unmet dependencies:")
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>();
                    let deps = ids
                        .into_iter()
                        .map(|dep_id| {
                            let (title, dep_status) = self
                                .tasks
                                .iter()
                                .find(|t| t.frontmatter.id == dep_id)
                                .map(|t| (t.frontmatter.title.clone(), t.frontmatter.status))
                                .unwrap_or_else(|| ("(missing)".to_string(), tasks::Status::Backlog));
                            BlockedDependency {
                                id: dep_id,
                                title,
                                status: dep_status,
                            }
                        })
                        .collect::<Vec<_>>();
                    self.blocked_modal = Some(deps);
                }
                self.status_line = Some(msg);
            }
        }
    }

    fn move_focused_task_by_step(&mut self, forward: bool) {
        let Some(id) = self.focused_task.clone() else {
            return;
        };

        let Some(current) = self
            .tasks
            .iter()
            .find(|t| t.frontmatter.id == id)
            .map(|t| t.frontmatter.status)
        else {
            return;
        };

        let status = if forward {
            next_status(current)
        } else {
            prev_status(current)
        };
        self.move_focused_task(status);
    }

    fn reorder_focused_task(&mut self, up: bool, area: Rect) {
        let Some(id) = self.focused_task.clone() else {
            return;
        };

        match tasks::reorder_task_in_column(self.tasks_dir, &id, up) {
            Ok(()) => {
                self.refresh_list();
                self.focused_task = Some(id);
                self.ensure_focused_task_visible(area, ScrollDirection::Reveal);
            }
            Err(err) => {
                self.status_line = Some(format!("Failed to reorder task: {err}"));
            }
        }
    }

    fn delete_focused_task(&mut self) {
        let Some(id) = self.focused_task.clone() else {
            return;
        };

        let visible_ids: Vec<String> = self
            .visible_tasks()
            .into_iter()
            .map(|task| task.frontmatter.id.clone())
            .collect();
        let next_focus = visible_ids
            .iter()
            .position(|task_id| task_id == &id)
            .and_then(|idx| {
                if idx > 0 {
                    Some(visible_ids[idx - 1].clone())
                } else {
                    visible_ids.get(1).cloned()
                }
            });

        match tasks::delete_task(self.tasks_dir, &id) {
            Ok(updated) => {
                self.refresh_list();
                self.focused_task = next_focus;
                if updated.is_empty() {
                    self.status_line = Some(format!("Deleted task"));
                } else {
                    self.status_line = Some(format!(
                        "Deleted task (updated {} dependent tasks)",
                        updated.len()
                    ));
                }
            }
            Err(err) => {
                self.status_line = Some(format!("Failed to delete task: {err}"));
            }
        }
    }

    fn begin_input_edit(&mut self) {
        self.focused_task = None;
        self.task_action_mode = false;
        self.focus_level = FocusLevel::Entry;
    }

    fn focus_entry(&mut self) {
        self.task_action_mode = false;
        self.focused_task = None;
        self.focus_level = FocusLevel::Entry;
    }

    fn focus_lists(&mut self) {
        self.task_action_mode = false;
        self.focused_task = None;
        self.focus_level = FocusLevel::Lists;
    }

    fn focus_status(&mut self) {
        self.focus_level = FocusLevel::Status;
    }

    fn insert_text(&mut self, text: &str) {
        self.begin_input_edit();
        self.task.insert_str(self.task_cursor, text);
        self.task_cursor += text.len();
    }

    fn visible_tasks(&self) -> Vec<&tasks::TaskDocument> {
        tasks::tasks_for_list_and_status(&self.tasks, &self.active_list, self.active_tab)
    }

    fn focus_next_task(&mut self, area: Rect) {
        self.focus_status();
        let tasks = self.visible_tasks();
        if tasks.is_empty() {
            self.focused_task = None;
            return;
        }
        let next_idx = self
            .focused_task
            .as_deref()
            .and_then(|id| tasks.iter().position(|t| t.frontmatter.id == id))
            .map(|idx| (idx + 1).min(tasks.len() - 1))
            .unwrap_or(0);
        self.focused_task = Some(tasks[next_idx].frontmatter.id.clone());
        self.ensure_focused_task_visible(area, ScrollDirection::Down);
    }

    fn focus_prev_task(&mut self, area: Rect) {
        self.focus_status();
        let tasks = self.visible_tasks();
        if tasks.is_empty() {
            self.focused_task = None;
            return;
        }
        let prev_idx = self
            .focused_task
            .as_deref()
            .and_then(|id| tasks.iter().position(|t| t.frontmatter.id == id))
            .map(|idx| idx.saturating_sub(1))
            .unwrap_or(0);
        self.focused_task = Some(tasks[prev_idx].frontmatter.id.clone());
        self.ensure_focused_task_visible(area, ScrollDirection::Up);
    }

    /// Visible board rows and the largest scroll offset that still keeps the
    /// last task line on screen.
    fn board_scroll_bounds(&self, area: Rect) -> (usize, usize) {
        let metrics = ui_metrics(area, self.prompt.len(), &self.task);
        let board_height = content_bottom(area).saturating_sub(metrics.board_y);
        let visible_height = board_height.saturating_sub(BOARD_HEADER_ROWS) as usize;
        let total_lines = build_board_content(self, area.width).task_lines.len();
        (visible_height, total_lines.saturating_sub(visible_height))
    }

    /// Scroll the board viewport by `delta` lines without moving the focused
    /// task, the way a mouse wheel is expected to behave.
    fn scroll_board(&mut self, area: Rect, delta: isize) {
        let (visible_height, max_scroll) = self.board_scroll_bounds(area);
        if visible_height == 0 {
            self.task_scroll_offset = 0;
            return;
        }
        let target = self.task_scroll_offset as isize + delta;
        self.task_scroll_offset = target.clamp(0, max_scroll as isize) as usize;
    }

    fn ensure_focused_task_visible(&mut self, area: Rect, direction: ScrollDirection) {
        let Some(focused_id) = self.focused_task.clone() else {
            return;
        };

        let metrics = ui_metrics(area, self.prompt.len(), &self.task);
        let board_height = content_bottom(area).saturating_sub(metrics.board_y);
        let visible_height = board_height.saturating_sub(BOARD_HEADER_ROWS) as usize;
        if visible_height == 0 {
            self.task_scroll_offset = 0;
            return;
        }

        let content = build_board_content(self, area.width);
        let Some(range) = content
            .task_ranges
            .iter()
            .find(|entry| entry.id == focused_id)
        else {
            self.task_scroll_offset = 0;
            return;
        };

        let max_scroll = content
            .task_lines
            .len()
            .saturating_sub(visible_height);
        self.task_scroll_offset = self.task_scroll_offset.min(max_scroll);

        match direction {
            ScrollDirection::Down => {
                if range.end > self.task_scroll_offset + visible_height {
                    let step = task_line_height_at(&content.task_ranges, self.task_scroll_offset);
                    self.task_scroll_offset = (self.task_scroll_offset + step).min(max_scroll);
                    if range.end > self.task_scroll_offset + visible_height {
                        self.task_scroll_offset = range.end.saturating_sub(visible_height).min(max_scroll);
                    }
                }
            }
            ScrollDirection::Up => {
                if range.start < self.task_scroll_offset {
                    let line_above = self.task_scroll_offset.saturating_sub(1);
                    let step = task_line_height_at(&content.task_ranges, line_above);
                    self.task_scroll_offset = self.task_scroll_offset.saturating_sub(step);
                    if range.start < self.task_scroll_offset {
                        self.task_scroll_offset = range.start;
                    }
                }
            }
            ScrollDirection::Reveal => {
                if range.start < self.task_scroll_offset {
                    self.task_scroll_offset = range.start;
                } else if range.end > self.task_scroll_offset + visible_height {
                    if range.end - range.start >= visible_height {
                        self.task_scroll_offset = range.start;
                    } else {
                        self.task_scroll_offset = range.end.saturating_sub(visible_height);
                    }
                }
            }
        }

        self.task_scroll_offset = self.task_scroll_offset.min(max_scroll);
    }

    fn open_in_editor(&mut self, id: &str) -> bool {
        let path = self.tasks_dir.join(format!("{id}.md"));

        match run_editor_on_path(&path) {
            Ok(status) if status.success() => {
                self.refresh_list();
                self.status_line = Some(format!("Edited {id}"));
                true
            }
            Ok(status) => {
                self.status_line = Some(format!("Editor exited with status {status}"));
                false
            }
            Err(err) => {
                self.status_line = Some(format!("Failed to launch editor: {err}"));
                false
            }
        }
    }

    fn handle_mouse(&mut self, m: MouseEvent, area: Rect) -> MouseOutcome {
        let metrics = ui_metrics(area, self.prompt.len(), &self.task);

        if self.detail_task_id.is_some() {
            if matches!(m.kind, MouseEventKind::Down(_)) {
                self.detail_task_id = None;
            }
            return MouseOutcome::Handled;
        }

        if self.entry_form.is_some() || self.list_form.is_some() {
            return MouseOutcome::Handled;
        }

        match m.kind {
            MouseEventKind::ScrollDown => {
                self.scroll_board(area, MOUSE_SCROLL_LINES);
                return MouseOutcome::Handled;
            }
            MouseEventKind::ScrollUp => {
                self.scroll_board(area, -MOUSE_SCROLL_LINES);
                return MouseOutcome::Handled;
            }
            _ => {}
        }

        if !matches!(m.kind, MouseEventKind::Down(_)) {
            return MouseOutcome::Handled;
        }

        let prompt_len = self.prompt.len() as u16;
        let input_rect = input_rect(area, prompt_len, &metrics);
        if input_rect.contains(ratatui::layout::Position::new(m.column, m.row)) {
            self.focus_entry();
            return MouseOutcome::Handled;
        }

        let list_counts = list_tab_counts(&self.tasks, &self.lists);
        if new_list_tab_hit(
            area,
            metrics.list_tabs_y,
            &self.lists,
            &list_counts,
            m.column,
            m.row,
        ) {
            self.focus_lists();
            self.open_list_create_form();
            return MouseOutcome::Handled;
        }

        if let Some(list_name) = list_tab_at_position(
            area,
            metrics.list_tabs_y,
            &self.lists,
            &list_counts,
            m.column,
            m.row,
        ) {
            self.set_active_list(list_name);
            self.focus_lists();
            return MouseOutcome::Handled;
        }

        let counts = tab_counts(&self.tasks, &self.active_list);
        if let Some(status) = tab_at_position(area, metrics.status_tabs_y, &counts, m.column, m.row) {
            self.focus_status();
            self.active_tab = status;
            self.reset_task_scroll();
            return MouseOutcome::Handled;
        }

        if self.blocked_modal.is_some() {
            let modal = centered_rect(60, 50, area);
            let list_y = modal.y + 3;
            let selected = self.blocked_modal.as_ref().and_then(|deps| {
                deps.iter().enumerate().find_map(|(idx, dep)| {
                    let y = list_y + idx as u16;
                    if m.row == y {
                        Some(dep.clone())
                    } else {
                        None
                    }
                })
            });

            if let Some(dep) = selected {
                self.focus_status();
                self.focused_task = Some(dep.id.clone());
                self.active_tab = dep.status;
                self.ensure_focused_task_visible(area, ScrollDirection::Reveal);
                self.blocked_modal = None;
                self.status_line = Some(format!(
                    "Dependency selected: {} {} ({})",
                    dep.id,
                    dep.title,
                    dep.status.as_header()
                ));
            }
            return MouseOutcome::Handled;
        }

        if let Some(id) = task_at_position(
            &self.tasks,
            area,
            metrics.board_y,
            &self.active_list,
            self.active_tab,
            self.task_scroll_offset,
            m.column,
            m.row,
        ) {
            if !self.task.trim().is_empty() {
                return MouseOutcome::Handled;
            }

            if self.focused_task.as_deref() == Some(id.as_str()) && self.task_action_mode {
                return MouseOutcome::EditTask;
            }

            self.focus_status();
            self.focused_task = Some(id.clone());
            self.task_action_mode = true;
            self.ensure_focused_task_visible(area, ScrollDirection::Reveal);
            if tasks::acknowledge_attention(self.tasks_dir, &id).unwrap_or(false) {
                self.status_line = Some(format!("Acknowledged attention on {id}"));
                self.refresh_list();
            }
            return MouseOutcome::Handled;
        }

        if m.row >= metrics.board_y && m.row < content_bottom(area) {
            self.focus_status();
        }

        MouseOutcome::Handled
    }
}

fn main() -> Result<()> {
    if try_cli_mode()? {
        return Ok(());
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();

    execute!(stdout, EnterAlternateScreen, crossterm::event::EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run(&mut terminal);

    restore_terminal(&mut terminal)?;
    res
}

fn drain_pending_input() -> Result<()> {
    for _ in 0..64 {
        if !event::poll(Duration::from_millis(0))? {
            break;
        }
        let _ = event::read()?;
    }
    Ok(())
}

fn drain_escape_followups() -> Result<()> {
    drain_pending_input()?;
    Ok(())
}

const FILE_WATCH_DEBOUNCE: Duration = Duration::from_millis(150);

struct WhatDirWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<notify::Result<notify::Event>>,
    pending: bool,
    last_event: Option<Instant>,
}

impl WhatDirWatcher {
    fn new(tasks_dir: &Path) -> Result<Self> {
        tasks::ensure_what_help(tasks_dir, cli::help_text())?;

        let (tx, rx) = mpsc::channel();
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            Config::default(),
        )
        .context("Failed to create filesystem watcher")?;
        watcher
            .watch(tasks_dir, RecursiveMode::Recursive)
            .with_context(|| format!("Failed to watch task directory {}", tasks_dir.display()))?;

        Ok(Self {
            _watcher: watcher,
            rx,
            pending: false,
            last_event: None,
        })
    }

    fn ingest_events(&mut self) {
        while let Ok(res) = self.rx.try_recv() {
            if res.is_ok() {
                self.pending = true;
                self.last_event = Some(Instant::now());
            }
        }
    }

    fn should_refresh(&self) -> bool {
        self.pending
            && self
                .last_event
                .is_some_and(|t| t.elapsed() >= FILE_WATCH_DEBOUNCE)
    }

    fn clear_pending(&mut self) {
        self.pending = false;
    }
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    drain_pending_input()?;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    Write::flush(terminal.backend_mut())?;
    Ok(())
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let mut app = App::load();
    let mut dir_watcher = WhatDirWatcher::new(app.tasks_dir)?;
    loop {
        app.tick();
        dir_watcher.ingest_events();
        if dir_watcher.should_refresh() {
            app.refresh_list();
            app.reconcile_focus_after_external_change();
            dir_watcher.clear_pending();
        }
        terminal.draw(|f| ui(f, &mut app))?;

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(k) if k.code == KeyCode::Esc => {
                    if app.detail_task_id.is_some() {
                        app.detail_task_id = None;
                    } else if app.entry_form.is_some() {
                        app.entry_form = None;
                    } else if app.list_form.is_some() {
                        app.list_form = None;
                    } else if app.task_action_mode {
                        app.task_action_mode = false;
                    } else if app.focused_task.is_some() {
                        app.focused_task = None;
                    } else if app.focus_level == FocusLevel::Status {
                        app.focus_lists();
                    } else if app.focus_level == FocusLevel::Lists {
                        app.focus_entry();
                    } else {
                        drain_escape_followups()?;
                        break;
                    }
                }
                Event::Key(k) => {
                    let area = terminal.size()?;
                    let outcome = app.handle_key(k, area);
                    match outcome {
                        KeyOutcome::EditTask => {
                            if let Some(id) = app.focused_task.clone() {
                                with_external_editor(terminal, || {
                                    let _ = app.open_in_editor(&id);
                                    Ok(())
                                })?;
                                terminal.draw(|f| ui(f, &mut app))?;
                            }
                        }
                        KeyOutcome::EditEntryNotes => {
                            with_external_editor(terminal, || app.edit_entry_notes_in_editor())?;
                            terminal.draw(|f| ui(f, &mut app))?;
                        }
                        KeyOutcome::Handled => {}
                    }
                }
                Event::Paste(text) => app.insert_text(&text),
                Event::Mouse(m) => {
                    let area = terminal.size()?;
                    match app.handle_mouse(m, area) {
                        MouseOutcome::EditTask => {
                            if let Some(id) = app.focused_task.clone() {
                                with_external_editor(terminal, || {
                                    let _ = app.open_in_editor(&id);
                                    Ok(())
                                })?;
                                terminal.draw(|f| ui(f, &mut app))?;
                            }
                        }
                        MouseOutcome::Handled => {}
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn try_cli_mode() -> Result<bool> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(false);
    }

    match args[0].as_str() {
        "help" | "--help" | "-h" => {
            print!("{}", cli::help_text());
            process::exit(0);
        }
        cmd if cli::is_cli_command(cmd) => {
            let output = cli::run(&args, Path::new(tasks::WHAT_DIR))?;
            print!("{output}");
            process::exit(0);
        }
        cmd => anyhow::bail!("Unknown command `{cmd}`. Run `what help` for usage."),
    }
}

const STATUS_BAR_HEIGHT: u16 = 1;
const HEADER_BG_ROWS: u16 = 4;
const HEADER_PAD_X: u16 = 1;
const BOARD_ID_WIDTH: usize = 8;
const BOARD_DATE_WIDTH: usize = 20;
const BOARD_DETAILED_WIDTH: usize = 8;
const BOARD_HEADER_ROWS: u16 = 2;
/// Board lines moved per mouse wheel notch. A task row plus its divider is two
/// lines, so three keeps a notch just past one task without feeling sluggish.
const MOUSE_SCROLL_LINES: isize = 3;

#[derive(Clone)]
struct TaskLineRange {
    id: String,
    start: usize,
    end: usize,
}

struct BoardContent {
    header: Vec<Line<'static>>,
    task_lines: Vec<Line<'static>>,
    task_ranges: Vec<TaskLineRange>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScrollDirection {
    Down,
    Up,
    Reveal,
}
const STATUS_TAB_ACTIVE_BG: Color = Color::Rgb(70, 70, 140);
const STATUS_TAB_INACTIVE_BG: Color = Color::Rgb(45, 45, 95);
const LIST_TAB_ACTIVE_BG: Color = Color::Rgb(0x5e, 0x8f, 0x6a);
const LIST_TAB_INACTIVE_BG: Color = Color::Rgb(0x53, 0x70, 0x5a);
const fn blue_gray_byte(r: u8) -> u8 {
    let b = (r as u16 * 9 + 6) / 7;
    if b > 255 {
        255
    } else {
        b as u8
    }
}
const fn blue_gray(r: u8) -> Color {
    Color::Rgb(r, r, blue_gray_byte(r))
}
const BOARD_BG: Color = blue_gray(28);
const BOARD_ROW_DIVIDER_FG: Color = blue_gray(42);
const BOARD_ROW_DIVIDER_FG_FOCUSED: Color = blue_gray(62);
const TASK_ROW_NAV_FOCUS_BG: Color = Color::Rgb(0x3C, 0x3C, 0x4A);
const LIST_ROW_SELECTED_BG: Color = blue_gray(34);
const STATUS_ROW_SELECTED_BG: Color = blue_gray(44);
const TAB_SEAM_STATUS_UNDER_LIST_BG: Color = Color::Rgb(0x2D, 0x2D, 0x5F);
const ENTRY_BG_FOCUSED: Color = blue_gray(40);
const ENTRY_BG_UNFOCUSED: Color = blue_gray(25);
const SHELL_BG: Color = Color::Rgb(0x12, 0x12, 0x18);
const TEXT_GRAY: Color = blue_gray(192);
const TEXT_DARK_GRAY: Color = blue_gray(128);
const HINT_FG: Color = blue_gray(40);

fn list_tab_accent_color(row_focused: bool) -> Color {
    if row_focused {
        LIST_TAB_ACTIVE_BG
    } else {
        LIST_TAB_INACTIVE_BG
    }
}

fn status_tab_accent_color(row_focused: bool) -> Color {
    if row_focused {
        STATUS_TAB_ACTIVE_BG
    } else {
        STATUS_TAB_INACTIVE_BG
    }
}

fn list_active_tab_style(row_focused: bool) -> Style {
    if row_focused {
        Style::default().bg(LIST_TAB_ACTIVE_BG).fg(Color::White)
    } else {
        Style::default().bg(LIST_TAB_INACTIVE_BG).fg(Color::White)
    }
}

fn status_active_tab_style(row_focused: bool) -> Style {
    if row_focused {
        Style::default().bg(STATUS_TAB_ACTIVE_BG).fg(Color::White)
    } else {
        Style::default().bg(STATUS_TAB_INACTIVE_BG).fg(Color::White)
    }
}

fn rect_x_range(rect: Rect, area_width: u16) -> Option<(usize, usize)> {
    if rect.width == 0 {
        return None;
    }
    let start = rect.x.min(area_width) as usize;
    let end = (rect.x.saturating_add(rect.width)).min(area_width) as usize;
    if start >= end {
        None
    } else {
        Some((start, end))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TabSeamCell {
    ListTab,
    StatusTab,
    StatusTabUnderList,
    TabSeamFill,
}

fn tab_seam_cell(in_list: bool, in_status: bool) -> TabSeamCell {
    match (in_list, in_status) {
        (true, true) => TabSeamCell::StatusTabUnderList,
        (false, true) => TabSeamCell::StatusTab,
        (true, false) => TabSeamCell::ListTab,
        (false, false) => TabSeamCell::TabSeamFill,
    }
}

fn tab_seam_cell_char(cell: TabSeamCell) -> char {
    match cell {
        TabSeamCell::ListTab => '▀',
        TabSeamCell::StatusTab | TabSeamCell::StatusTabUnderList | TabSeamCell::TabSeamFill => '▄',
    }
}

fn list_group_seam_bg(list_focused: bool, status_focused: bool) -> Color {
    if list_focused {
        LIST_ROW_SELECTED_BG
    } else if status_focused {
        BOARD_BG
    } else {
        SHELL_BG
    }
}

fn tab_seam_row_bg(status_focused: bool, list_focused: bool) -> Color {
    list_group_seam_bg(list_focused, status_focused)
}

fn tab_seam_cell_style(
    cell: TabSeamCell,
    status_focused: bool,
    list_focused: bool,
    list_accent: Color,
    status_accent: Color,
) -> Style {
    let list_group_bg = list_group_seam_bg(list_focused, status_focused);
    match cell {
        TabSeamCell::ListTab => {
            if status_focused {
                Style::default().bg(STATUS_ROW_SELECTED_BG).fg(list_accent)
            } else {
                Style::default().bg(BOARD_BG).fg(list_accent)
            }
        }
        TabSeamCell::StatusTab => {
            Style::default().bg(list_group_bg).fg(status_accent)
        }
        TabSeamCell::StatusTabUnderList => {
            if status_focused {
                Style::default().bg(list_accent).fg(status_accent)
            } else {
                Style::default()
                    .bg(list_accent)
                    .fg(TAB_SEAM_STATUS_UNDER_LIST_BG)
            }
        }
        TabSeamCell::TabSeamFill => {
            if status_focused {
                Style::default().bg(BOARD_BG).fg(STATUS_ROW_SELECTED_BG)
            } else {
                Style::default().bg(list_group_bg).fg(BOARD_BG)
            }
        }
    }
}

fn line_from_styled_glyphs(glyphs: Vec<(char, Style)>) -> Line<'static> {
    let mut spans = Vec::new();
    let mut idx = 0;
    while idx < glyphs.len() {
        let (ch, style) = glyphs[idx];
        let mut end = idx + 1;
        while end < glyphs.len() && glyphs[end] == (ch, style) {
            end += 1;
        }
        let segment: String = std::iter::repeat_n(ch, end - idx).collect();
        spans.push(Span::styled(segment, style));
        idx = end;
    }

    Line::from(spans)
}

fn list_cap_fill_fg(list_focused: bool, status_focused: bool) -> Color {
    list_group_seam_bg(list_focused, status_focused)
}

fn list_cap_line(
    area_width: u16,
    list_rect: Option<Rect>,
    list_focused: bool,
    status_focused: bool,
    list_accent: Color,
) -> Line<'static> {
    let width = area_width as usize;
    let list_range = list_rect.and_then(|rect| rect_x_range(rect, area_width));
    let fill_fg = list_cap_fill_fg(list_focused, status_focused);

    let glyphs: Vec<(char, Style)> = (0..width)
        .map(|i| {
            let in_list = list_range.is_some_and(|(start, end)| i >= start && i < end);
            let fg = if in_list { list_accent } else { fill_fg };
            ('▄', Style::default().bg(Color::Black).fg(fg))
        })
        .collect();

    line_from_styled_glyphs(glyphs)
}

fn tab_seam_line(
    area_width: u16,
    list_rect: Option<Rect>,
    status_rect: Option<Rect>,
    status_focused: bool,
    list_focused: bool,
    list_accent: Color,
    status_accent: Color,
) -> Line<'static> {
    let width = area_width as usize;
    let list_range = list_rect.and_then(|rect| rect_x_range(rect, area_width));
    let status_range = status_rect.and_then(|rect| rect_x_range(rect, area_width));

    let glyphs: Vec<(char, Style)> = (0..width)
        .map(|i| {
            let in_list = list_range.is_some_and(|(start, end)| i >= start && i < end);
            let in_status = status_range.is_some_and(|(start, end)| i >= start && i < end);
            let cell = tab_seam_cell(in_list, in_status);
            let style =
                tab_seam_cell_style(cell, status_focused, list_focused, list_accent, status_accent);
            let ch = tab_seam_cell_char(cell);
            (ch, style)
        })
        .collect();

    line_from_styled_glyphs(glyphs)
}

fn content_bottom(area: Rect) -> u16 {
    area.height.saturating_sub(STATUS_BAR_HEIGHT)
}

fn status_bar_rect(area: Rect) -> Rect {
    let y = content_bottom(area);
    Rect::new(0, y, area.width, area.height.saturating_sub(y))
}

fn status_bar_message(app: &App) -> String {
    let mut status_msg = app.status_line.clone().unwrap_or_default();
    if app.task_action_mode {
        let hint = "Action mode: ←/→ move status, ↑/↓ reorder, b/r/i/s/d jump status, enter=edit esc=cancel";
        status_msg = if status_msg.is_empty() {
            hint.to_string()
        } else {
            format!("{status_msg} | {hint}")
        };
    } else if app.focus_level == FocusLevel::Status {
        let hint = "Status focused: tab/←/→ switch status, ↑/↓ tasks, esc to lists";
        status_msg = if status_msg.is_empty() {
            hint.to_string()
        } else {
            format!("{status_msg} | {hint}")
        };
    } else if app.focus_level == FocusLevel::Lists {
        let hint = "Lists focused: tab/←/→ switch lists, down to status, esc to entry";
        status_msg = if status_msg.is_empty() {
            hint.to_string()
        } else {
            format!("{status_msg} | {hint}")
        };
    }
    status_msg
}

fn render_header_background(f: &mut Frame, area: Rect) {
    let height = HEADER_BG_ROWS.min(area.height);
    if height == 0 {
        return;
    }

    f.render_widget(
        Paragraph::new("").style(Style::default().bg(Color::Black)),
        Rect::new(0, 0, area.width, height),
    );
}

fn render_status_bar(f: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 {
        return;
    }

    let status_msg = status_bar_message(app);
    f.render_widget(
        Paragraph::new(status_msg).style(Style::default().bg(Color::Black).fg(TEXT_GRAY)),
        status_bar_rect(area),
    );
}

fn ui(f: &mut Frame, app: &mut App) {
    let area = f.size();
    let content_bottom = content_bottom(area);
    let list_counts = list_tab_counts(&app.tasks, &app.lists);
    let tab_counts = tab_counts(&app.tasks, &app.active_list);

    let status = if app.sent_at.is_some() { "✓" } else { " " };
    let prompt_len = app.prompt.len() as u16;
    let metrics = ui_metrics(area, app.prompt.len(), &app.task);
    let input_x = HEADER_PAD_X + prompt_len + 1;

    render_header_background(f, area);

    let y = 1;
    let input_focused = app.focus_level == FocusLevel::Entry;
    let prompt_style = if input_focused {
        Style::default().bg(Color::Black).fg(Color::White)
    } else {
        Style::default().bg(Color::Black).fg(TEXT_GRAY)
    };
    f.render_widget(
        Paragraph::new(app.prompt.as_str()).style(prompt_style),
        Rect::new(HEADER_PAD_X, y, prompt_len, 1),
    );
    if area.width > HEADER_PAD_X {
        f.render_widget(
            Paragraph::new(status).style(Style::default().bg(Color::Black)),
            Rect::new(area.width.saturating_sub(HEADER_PAD_X + 1), y, 1, 1),
        );
    }

    let input_style = if input_focused {
        Style::default().bg(ENTRY_BG_FOCUSED)
    } else {
        Style::default().bg(ENTRY_BG_UNFOCUSED).fg(TEXT_DARK_GRAY)
    };
    let wrap_width = input_wrap_width(metrics.input_width) as usize;
    let input_lines = wrap_for_input_display(&app.task, wrap_width);
    let input = Paragraph::new(input_lines.join("\n")).style(input_style);
    f.render_widget(
        input,
        Rect::new(input_x, y, metrics.input_width, metrics.input_height),
    );

    let hint = if app.entry_form.is_some() {
        "tab to move fields, enter on notes opens editor, F3 submits"
    } else if app.list_form.is_some() {
        "enter confirms | esc cancels"
    } else if app.focus_level == FocusLevel::Lists {
        "n new list | r rename | d delete | ←/→ switch lists | click + for new"
    } else {
        "enter submit | F2 entry form | enter/click select task, again edit | v details"
    };
    let hint_width = hint.chars().count() as u16;
    let hint_y = y + metrics.input_height;
    if hint_y < content_bottom {
        let hint_x = area.width.saturating_sub(HEADER_PAD_X + hint_width);
        f.render_widget(
            Paragraph::new(hint).style(
                Style::default()
                    .bg(Color::Black)
                    .fg(HINT_FG)
                    .add_modifier(Modifier::ITALIC),
            ),
            Rect::new(hint_x, hint_y, hint_width.min(area.width.saturating_sub(HEADER_PAD_X * 2)), 1),
        );
    }

    let list_tabs_y = metrics.list_tabs_y;
    let list_cap_y = list_tabs_y.saturating_sub(1);
    let status_tabs_y = metrics.status_tabs_y;
    let board_y = metrics.board_y;
    let board_height = content_bottom.saturating_sub(board_y);
    let board_focused = app.focus_level == FocusLevel::Lists || app.focus_level == FocusLevel::Status;

    if input_focused {
        let entry_pad_y = hint_y + 1;
        if entry_pad_y < list_cap_y && entry_pad_y < content_bottom {
            f.render_widget(
                Paragraph::new("").style(Style::default().bg(Color::Black)),
                Rect::new(0, entry_pad_y, area.width, list_cap_y.saturating_sub(entry_pad_y)),
            );
        }

        if list_cap_y < content_bottom {
            let list_group_h = 3.min(content_bottom.saturating_sub(list_cap_y));
            if list_group_h > 0 {
                f.render_widget(
                    Paragraph::new("").style(Style::default().bg(SHELL_BG)),
                    Rect::new(0, list_cap_y, area.width, list_group_h),
                );
            }
        }

        if status_tabs_y < content_bottom {
            f.render_widget(
                Paragraph::new("").style(Style::default().bg(BOARD_BG)),
                Rect::new(0, status_tabs_y, area.width, content_bottom.saturating_sub(status_tabs_y)),
            );
        }
    }

    if board_focused && list_tabs_y < content_bottom {
        let board_focus_height = (board_y + board_height).saturating_sub(list_tabs_y);
        f.render_widget(
            Paragraph::new("").style(Style::default().bg(BOARD_BG)),
            Rect::new(0, list_tabs_y, area.width, board_focus_height),
        );

        if app.focus_level == FocusLevel::Lists {
            let list_section_y = list_tabs_y;
            let list_section_h = 2.min(content_bottom.saturating_sub(list_section_y));
            if list_section_h > 0 {
                f.render_widget(
                    Paragraph::new("").style(Style::default().bg(LIST_ROW_SELECTED_BG)),
                    Rect::new(0, list_section_y, area.width, list_section_h),
                );
            }
        } else if app.focus_level == FocusLevel::Status {
            let status_section_y = status_tabs_y.saturating_sub(1);
            let status_section_h = content_bottom.saturating_sub(status_section_y);
            if status_section_h > 0 {
                f.render_widget(
                    Paragraph::new("").style(Style::default().bg(STATUS_ROW_SELECTED_BG)),
                    Rect::new(0, status_section_y, area.width, status_section_h),
                );
            }
        }
    }

    let list_row_focused = app.focus_level == FocusLevel::Lists;
    let status_row_focused = app.focus_level == FocusLevel::Status;
    let list_accent = list_tab_accent_color(list_row_focused);
    let list_tab_rects = list_tab_rects(area, list_tabs_y, &app.lists, &list_counts);
    if list_cap_y < content_bottom {
        let active_list_rect = app
            .lists
            .iter()
            .position(|entry| entry.display_name == app.active_list)
            .map(|idx| list_tab_rects[idx]);
        let cap_line = list_cap_line(
            area.width,
            active_list_rect,
            list_row_focused,
            status_row_focused,
            list_accent,
        );
        f.render_widget(
            Paragraph::new(cap_line),
            Rect::new(0, list_cap_y, area.width, 1),
        );
    }

    let new_list_rect = new_list_tab_rect(area, list_tabs_y, &app.lists, &list_counts);
    if new_list_rect.width > 0 && list_tabs_y < content_bottom {
        f.render_widget(
            Paragraph::new(NEW_LIST_TAB_LABEL).style(Style::default().fg(TEXT_GRAY)),
            new_list_rect,
        );
    }

    for (idx, entry) in app.lists.iter().enumerate() {
        let is_active_list = entry.display_name == app.active_list;
        let label = list_tab_label(&entry.display_name, list_counts[idx]);
        let style = if is_active_list {
            list_active_tab_style(list_row_focused)
        } else {
            Style::default().fg(TEXT_GRAY)
        };
        f.render_widget(Paragraph::new(label).style(style), list_tab_rects[idx]);
    }

    let statuses = tasks::Status::ordered();
    let status_accent = status_tab_accent_color(status_row_focused);
    let tab_rects = tab_rects(area, status_tabs_y, &tab_counts);

    let tab_seam_y = list_tabs_y + 1;
    if tab_seam_y < content_bottom {
        let tab_seam_bg = tab_seam_row_bg(status_row_focused, list_row_focused);
        f.render_widget(
            Paragraph::new("").style(Style::default().bg(tab_seam_bg)),
            Rect::new(0, tab_seam_y, area.width, 1),
        );

        let active_list_rect = app
            .lists
            .iter()
            .position(|entry| entry.display_name == app.active_list)
            .map(|idx| list_tab_rects[idx]);
        let active_status_rect = statuses
            .iter()
            .position(|s| *s == app.active_tab)
            .map(|idx| tab_rects[idx]);
        let seam_line = tab_seam_line(
            area.width,
            active_list_rect,
            active_status_rect,
            status_row_focused,
            list_row_focused,
            list_accent,
            status_accent,
        );
        f.render_widget(
            Paragraph::new(seam_line),
            Rect::new(0, tab_seam_y, area.width, 1),
        );
    }

    for (idx, status) in statuses.iter().enumerate() {
        let is_active = *status == app.active_tab;
        let label = tab_label(*status, tab_counts[idx]);
        let style = if is_active {
            status_active_tab_style(status_row_focused)
        } else {
            Style::default().fg(TEXT_GRAY)
        };
        f.render_widget(Paragraph::new(label).style(style), tab_rects[idx]);
    }

    let tab_underline_y = status_tabs_y + 1;
    if tab_underline_y < content_bottom {
        let mut underline_chars = vec!['─'; area.width as usize];
        if let Some(active_idx) = statuses.iter().position(|s| *s == app.active_tab) {
            let rect = tab_rects[active_idx];
            let start = rect.x.min(area.width) as usize;
            let end = (rect.x + rect.width).min(area.width) as usize;
            for ch in underline_chars.iter_mut().take(end).skip(start) {
                *ch = '▀';
            }
        }
        let underline: String = underline_chars.into_iter().collect();
        f.render_widget(
            Paragraph::new(underline).style(Style::default().fg(status_accent)),
            Rect::new(0, tab_underline_y, area.width, 1),
        );
    }

    if board_height > 0 {
        let content = build_board_content(app, area.width);
        let visible_height = board_height.saturating_sub(BOARD_HEADER_ROWS) as usize;
        let max_scroll = content
            .task_lines
            .len()
            .saturating_sub(visible_height);
        app.task_scroll_offset = app.task_scroll_offset.min(max_scroll);

        let mut lines = content.header;
        if content.task_lines.is_empty() {
            lines.push(Line::from("(no tasks)"));
        } else {
            let end = (app.task_scroll_offset + visible_height).min(content.task_lines.len());
            lines.extend(content.task_lines[app.task_scroll_offset..end].iter().cloned());
        }

        f.render_widget(
            Paragraph::new(lines),
            Rect::new(0, board_y, area.width, board_height),
        );
    }

    if let Some(detail_id) = &app.detail_task_id {
        let modal = centered_rect(70, 70, area);
        f.render_widget(Clear, modal);

        if let Some(task) = app.tasks.iter().find(|t| t.frontmatter.id == *detail_id) {
            let mut lines = vec![
                Line::from(format!("id: {}", task.frontmatter.id)),
                Line::from(format!("title: {}", task.frontmatter.title)),
                Line::from(format!("list: {}", task.frontmatter.list)),
                Line::from(format!("status: {}", task.frontmatter.status.as_header())),
                Line::from(format!(
                    "depends_on: {}",
                    if task.frontmatter.depends_on.is_empty() {
                        "[]".to_string()
                    } else {
                        task.frontmatter.depends_on.join(", ")
                    }
                )),
                Line::from(format!("created_at: {}", task.frontmatter.created_at)),
                Line::from(format!("updated_at: {}", task.frontmatter.updated_at)),
                Line::from(format!(
                    "done_at: {}",
                    task.frontmatter
                        .done_at
                        .clone()
                        .unwrap_or_else(|| "".to_string())
                )),
                Line::from(format!("needs_attention: {}", task.frontmatter.needs_attention)),
                Line::from(format!("attention_reason: {}", task.frontmatter.attention_reason)),
                Line::from(format!(
                    "attention_from: {}",
                    if task.frontmatter.attention_from.is_empty() {
                        "[]".to_string()
                    } else {
                        task.frontmatter.attention_from.join(", ")
                    }
                )),
            ];

            if !task.body.trim().is_empty() {
                lines.push(Line::from(""));
                lines.push(Line::from("notes:"));
                lines.extend(task.body.lines().map(Line::from));
            }

            lines.push(Line::from(""));
            lines.push(Line::from("Click anywhere to close"));

            f.render_widget(
                Paragraph::new(lines)
                    .block(Block::default().title("Task Details").borders(Borders::ALL))
                    .wrap(Wrap { trim: false }),
                modal,
            );
        }
    } else if let Some(form) = &app.entry_form {
        let modal = centered_rect(70, 60, area);
        f.render_widget(Clear, modal);

        let status_line = format!("status: {}  (b/r/i/s/d or ←/→)", form.status.as_header());
        let lines = vec![
            Line::from(format!("title: {}", form.title)),
            Line::from(status_line),
            Line::from(format!("depends_on: {}", form.depends_on)),
            Line::from(format!("notes: {}", form.notes)),
            Line::from(""),
            Line::from("Tab/Shift-Tab move fields, Enter on notes opens editor, F3 submits, Esc cancels"),
        ];

        f.render_widget(
            Paragraph::new(lines)
                .block(Block::default().title("Task Entry").borders(Borders::ALL))
                .wrap(Wrap { trim: false }),
            modal,
        );
    } else if let Some(form) = &app.list_form {
        let modal = centered_rect(70, 40, area);
        f.render_widget(Clear, modal);

        let (title, lines) = match &form.mode {
            ListFormMode::Create => (
                "New List",
                vec![
                    Line::from(format!("{LIST_FORM_NAME_PREFIX}{}", form.name)),
                    Line::from(""),
                    Line::from("The slug is derived from the name automatically."),
                    Line::from(""),
                    Line::from("Enter creates, Esc cancels"),
                ],
            ),
            ListFormMode::Rename { key } => (
                "Rename List",
                vec![
                    Line::from(format!("{LIST_FORM_NAME_PREFIX}{}", form.name)),
                    Line::from(""),
                    Line::from(format!("slug stays `{key}`; tasks follow the new name.")),
                    Line::from(""),
                    Line::from("Enter renames, Esc cancels"),
                ],
            ),
            ListFormMode::Delete {
                display_name,
                task_count,
                ..
            } => {
                let mut lines = vec![Line::from(format!("Delete list `{display_name}`?")), Line::from("")];
                if *task_count == 0 {
                    lines.push(Line::from("It holds no tasks."));
                } else {
                    let target = form
                        .reassign
                        .get(form.reassign_idx)
                        .map(String::as_str)
                        .unwrap_or(tasks::DEFAULT_LIST_NAME);
                    lines.push(Line::from(format!(
                        "{task_count} task(s) move to: {target}  (←/→ to change)"
                    )));
                }
                lines.push(Line::from(""));
                lines.push(Line::from("Enter deletes, Esc cancels"));
                ("Delete List", lines)
            }
        };

        f.render_widget(
            Paragraph::new(lines)
                .block(Block::default().title(title).borders(Borders::ALL))
                .wrap(Wrap { trim: false }),
            modal,
        );
    } else if let Some(deps) = &app.blocked_modal {
        let modal = centered_rect(60, 50, area);
        f.render_widget(Clear, modal);

        let mut lines = vec![Line::from("Blocked by unmet dependencies"), Line::from("")];
        for dep in deps {
            lines.push(Line::from(format!(
                "{} {} ({})",
                dep.id,
                dep.title,
                dep.status.as_header()
            )));
        }
        lines.push(Line::from(""));
        lines.push(Line::from("Click a dependency to focus it"));

        f.render_widget(
            Paragraph::new(lines).block(Block::default().title("Blocked").borders(Borders::ALL)),
            modal,
        );
    }

    if let Some(form) = &app.entry_form {
        let modal = centered_rect(70, 60, area);
        let prefix_len = match form.field {
            EntryField::Title => "title: ".len() as u16,
            EntryField::Status => "status: ".len() as u16,
            EntryField::DependsOn => "depends_on: ".len() as u16,
            EntryField::Notes => "notes: ".len() as u16,
        };
        let (line_idx, col) = match form.field {
            EntryField::Title => (0u16, form.title_cursor.min(form.title.len()) as u16),
            EntryField::Status => (1u16, 0u16),
            EntryField::DependsOn => (2u16, form.depends_on_cursor.min(form.depends_on.len()) as u16),
            EntryField::Notes => (3u16, form.notes_cursor.min(form.notes.len()) as u16),
        };
        let cursor_x = modal.x + 1 + prefix_len + col;
        let cursor_y = modal.y + 1 + line_idx;
        let max_cursor_y = content_bottom.saturating_sub(1);
        f.set_cursor(
            cursor_x.min(area.width.saturating_sub(1)),
            cursor_y.min(max_cursor_y),
        );
    } else if let Some(form) = &app.list_form {
        // Delete takes no typed input, so it gets no cursor.
        if !matches!(form.mode, ListFormMode::Delete { .. }) {
            let modal = centered_rect(70, 40, area);
            let col = form.name_cursor.min(form.name.len()) as u16;
            let cursor_x = modal.x + 1 + LIST_FORM_NAME_PREFIX.len() as u16 + col;
            let cursor_y = modal.y + 1;
            f.set_cursor(
                cursor_x.min(area.width.saturating_sub(1)),
                cursor_y.min(content_bottom.saturating_sub(1)),
            );
        }
    } else if app.focus_level == FocusLevel::Entry {
        let cursor_byte = app.task_cursor.min(app.task.len());
        let (cursor_row, cursor_col) = input_cursor_visual_position(&app.task, cursor_byte, wrap_width);
        let cursor_x = input_x + cursor_col as u16;
        let cursor_y = y + (cursor_row as u16).min(metrics.input_height.saturating_sub(1));
        f.set_cursor(cursor_x, cursor_y);
    }

    render_status_bar(f, area, app);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    let mut i = idx.min(s.len()) - 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn parse_depends_on_input(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn next_entry_field(field: EntryField) -> EntryField {
    match field {
        EntryField::Title => EntryField::Status,
        EntryField::Status => EntryField::DependsOn,
        EntryField::DependsOn => EntryField::Notes,
        EntryField::Notes => EntryField::Title,
    }
}

fn prev_entry_field(field: EntryField) -> EntryField {
    match field {
        EntryField::Title => EntryField::Notes,
        EntryField::Status => EntryField::Title,
        EntryField::DependsOn => EntryField::Status,
        EntryField::Notes => EntryField::DependsOn,
    }
}

fn entry_field_text_and_cursor_mut(form: &mut EntryForm) -> (&mut String, &mut usize) {
    match form.field {
        EntryField::Title => (&mut form.title, &mut form.title_cursor),
        EntryField::DependsOn => (&mut form.depends_on, &mut form.depends_on_cursor),
        EntryField::Notes => (&mut form.notes, &mut form.notes_cursor),
        EntryField::Status => (&mut form.title, &mut form.title_cursor),
    }
}

fn next_status(status: tasks::Status) -> tasks::Status {
    match status {
        tasks::Status::Backlog => tasks::Status::Ready,
        tasks::Status::Ready => tasks::Status::InProgress,
        tasks::Status::InProgress => tasks::Status::Stopped,
        tasks::Status::Stopped => tasks::Status::Done,
        tasks::Status::Done => tasks::Status::Backlog,
    }
}

fn prev_status(status: tasks::Status) -> tasks::Status {
    match status {
        tasks::Status::Backlog => tasks::Status::Done,
        tasks::Status::Ready => tasks::Status::Backlog,
        tasks::Status::InProgress => tasks::Status::Ready,
        tasks::Status::Stopped => tasks::Status::InProgress,
        tasks::Status::Done => tasks::Status::Stopped,
    }
}

struct UiMetrics {
    input_width: u16,
    input_height: u16,
    list_tabs_y: u16,
    status_tabs_y: u16,
    board_y: u16,
}

fn ui_metrics(area: Rect, prompt_len_chars: usize, task: &str) -> UiMetrics {
    let prompt_len = prompt_len_chars as u16;
    let content_right = area.width.saturating_sub(HEADER_PAD_X);
    let input_x = HEADER_PAD_X + prompt_len + 1;
    let input_width = content_right.saturating_sub(input_x).max(1);
    let wrap_width = input_wrap_width(input_width) as usize;

    let needed_lines = wrap_for_input_display(task, wrap_width).len() as u16;
    let input_height = needed_lines.max(1);

    let y = 1;
    let list_tabs_y = y + input_height + 3;
    let status_tabs_y = list_tabs_y + 2;
    let board_y = status_tabs_y + 2;

    UiMetrics {
        input_width,
        input_height,
        list_tabs_y,
        status_tabs_y,
        board_y,
    }
}

fn input_rect(_area: Rect, prompt_len: u16, metrics: &UiMetrics) -> Rect {
    let input_x = HEADER_PAD_X + prompt_len + 1;
    Rect::new(input_x, 1, metrics.input_width, metrics.input_height)
}

fn input_wrap_width(input_width: u16) -> u16 {
    input_width.saturating_sub(1).max(1)
}

fn title_wrap_width(total_width: u16) -> usize {
    let inner_width = total_width.saturating_sub(2);
    let fixed_columns = 2u16
        + BOARD_ID_WIDTH as u16
        + 1
        + BOARD_DATE_WIDTH as u16
        + 1
        + BOARD_DETAILED_WIDTH as u16
        + 1;
    inner_width.saturating_sub(fixed_columns).max(1) as usize
}

fn task_detailed_marker(body: &str) -> &'static str {
    if body.trim().is_empty() {
        ""
    } else {
        "✓"
    }
}

fn wrap_for_input_display(task: &str, wrap_width: usize) -> Vec<String> {
    if wrap_width == 0 {
        return vec![task.to_string()];
    }
    if task.is_empty() {
        return vec![String::new()];
    }

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for ch in task.chars() {
        let ch_len = 1usize;
        if current_len + ch_len > wrap_width {
            lines.push(current);
            current = String::new();
            current_len = 0;
        }
        current.push(ch);
        current_len += ch_len;
    }

    lines.push(current);
    lines
}

fn wrap_for_title_display(task: &str, wrap_width: usize) -> Vec<String> {
    if wrap_width == 0 {
        return vec![task.to_string()];
    }
    let text = task.trim();
    if text.is_empty() {
        return vec![String::new()];
    }

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();

    for word in text.split_whitespace() {
        let word_len = word.chars().count();

        if current.is_empty() {
            if word_len <= wrap_width {
                current.push_str(word);
            } else {
                // Fallback for a single overlong token: keep existing hard-wrap behavior.
                lines.extend(wrap_for_input_display(word, wrap_width));
            }
            continue;
        }

        let current_len = current.chars().count();
        if current_len + 1 + word_len <= wrap_width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = String::new();
            if word_len <= wrap_width {
                current.push_str(word);
            } else {
                lines.extend(wrap_for_input_display(word, wrap_width));
            }
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }

    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

fn input_cursor_visual_position(task: &str, cursor_byte: usize, wrap_width: usize) -> (usize, usize) {
    if wrap_width == 0 {
        return (0, 0);
    }

    let mut row = 0usize;
    let mut col = 0usize;

    for (idx, ch) in task.char_indices() {
        if idx >= cursor_byte {
            break;
        }

        if col + 1 > wrap_width {
            row += 1;
            col = 0;
        }

        col += 1;
        let _ = ch;
        if col == wrap_width {
            // next character begins a new wrapped row
            row += 1;
            col = 0;
        }
    }

    (row, col)
}

fn tab_label(status: tasks::Status, count: usize) -> String {
    format!("   {} ({count})   ", status.as_header())
}

fn tab_counts(tasks: &[tasks::TaskDocument], active_list: &str) -> Vec<usize> {
    let ordered = tasks::Status::ordered();
    let mut counts = vec![0; ordered.len()];
    for task in tasks.iter().filter(|t| t.frontmatter.list == active_list) {
        counts[task.frontmatter.status.tab_index()] += 1;
    }
    counts
}

const NEW_LIST_TAB_LABEL: &str = "  +  ";
const LIST_FORM_NAME_PREFIX: &str = "name: ";

fn list_tab_label(name: &str, count: usize) -> String {
    format!("   {name} ({count})   ")
}

fn list_tab_counts(tasks: &[tasks::TaskDocument], lists: &[tasks::ListEntry]) -> Vec<usize> {
    lists
        .iter()
        .map(|entry| {
            tasks
                .iter()
                .filter(|task| task.frontmatter.list == entry.display_name)
                .count()
        })
        .collect()
}

fn list_tab_rects(
    area: Rect,
    list_tabs_y: u16,
    lists: &[tasks::ListEntry],
    counts: &[usize],
) -> Vec<Rect> {
    let widths: Vec<u16> = lists
        .iter()
        .enumerate()
        .map(|(idx, entry)| list_tab_label(&entry.display_name, counts[idx]).chars().count() as u16)
        .collect();

    let total_width: u16 = widths.iter().copied().sum();
    let mut x = area.width.saturating_sub(total_width);

    let mut rects = Vec::with_capacity(lists.len());
    for width in widths {
        let width = width.min(area.width.saturating_sub(x));
        rects.push(Rect::new(x, list_tabs_y, width, 1));
        x = x.saturating_add(width);
    }

    rects
}

/// The `+` affordance that sits immediately left of the right-aligned list tab
/// group. Zero width when the list tabs already fill the row, in which case it
/// is neither drawn nor clickable.
fn new_list_tab_rect(
    area: Rect,
    list_tabs_y: u16,
    lists: &[tasks::ListEntry],
    counts: &[usize],
) -> Rect {
    let tabs = list_tab_rects(area, list_tabs_y, lists, counts);
    let group_x = tabs.first().map(|rect| rect.x).unwrap_or(area.width);
    let width = NEW_LIST_TAB_LABEL.chars().count() as u16;
    if group_x < width {
        return Rect::new(0, list_tabs_y, 0, 1);
    }
    Rect::new(group_x - width, list_tabs_y, width, 1)
}

fn new_list_tab_hit(
    area: Rect,
    list_tabs_y: u16,
    lists: &[tasks::ListEntry],
    counts: &[usize],
    x: u16,
    y: u16,
) -> bool {
    let rect = new_list_tab_rect(area, list_tabs_y, lists, counts);
    rect.width > 0 && y == rect.y && x >= rect.x && x < rect.x + rect.width
}

fn list_tab_at_position(
    area: Rect,
    list_tabs_y: u16,
    lists: &[tasks::ListEntry],
    counts: &[usize],
    x: u16,
    y: u16,
) -> Option<String> {
    if x >= area.width {
        return None;
    }
    let tabs = list_tab_rects(area, list_tabs_y, lists, counts);
    for (idx, rect) in tabs.iter().enumerate() {
        if y >= rect.y && y < rect.y + rect.height && x >= rect.x && x < rect.x + rect.width {
            return Some(lists[idx].display_name.clone());
        }
    }
    None
}

fn tab_rects(area: Rect, tabs_y: u16, counts: &[usize]) -> Vec<Rect> {
    let mut rects = Vec::with_capacity(counts.len());
    let mut x = 0u16;

    for (idx, status) in tasks::Status::ordered().iter().enumerate() {
        let label = tab_label(*status, counts[idx]);
        let label_width = label.chars().count() as u16;
        let width = label_width.min(area.width.saturating_sub(x));
        rects.push(Rect::new(x, tabs_y, width, 1));
        x = x.saturating_add(width);
    }

    rects
}

fn tab_at_position(area: Rect, tabs_y: u16, counts: &[usize], x: u16, y: u16) -> Option<tasks::Status> {
    if x >= area.width {
        return None;
    }
    let tabs = tab_rects(area, tabs_y, counts);
    for (idx, rect) in tabs.iter().enumerate() {
        if y >= rect.y && y < rect.y + rect.height && x >= rect.x && x < rect.x + rect.width {
            return Some(tasks::Status::ordered()[idx]);
        }
    }
    None
}

fn task_row_style(is_focused: bool, action_mode: bool) -> Style {
    if is_focused && action_mode {
        Style::default()
            .bg(STATUS_TAB_ACTIVE_BG)
            .fg(Color::White)
    } else if is_focused {
        Style::default().bg(TASK_ROW_NAV_FOCUS_BG)
    } else {
        Style::default()
    }
}

fn task_row_divider_line(width: u16, board_focused: bool) -> Line<'static> {
    let fg = if board_focused {
        BOARD_ROW_DIVIDER_FG_FOCUSED
    } else {
        BOARD_ROW_DIVIDER_FG
    };
    let divider: String = std::iter::repeat_n('─', width as usize).collect();
    Line::styled(divider, Style::default().fg(fg))
}

fn task_line_height_at(ranges: &[TaskLineRange], line_index: usize) -> usize {
    ranges
        .iter()
        .find(|range| line_index >= range.start && line_index < range.end)
        .map(|range| range.end - range.start)
        .unwrap_or(1)
        .max(1)
}

fn build_board_content(app: &App, area_width: u16) -> BoardContent {
    let board_focused =
        app.focus_level == FocusLevel::Lists || app.focus_level == FocusLevel::Status;
    let date_header = if app.active_tab == tasks::Status::Done {
        "done on"
    } else {
        "created"
    };
    let header = vec![
        Line::from(format!(
            "  {:<id_w$} {:<date_w$} {:<detailed_w$} {}",
            "id",
            date_header,
            "body",
            "name",
            id_w = BOARD_ID_WIDTH,
            date_w = BOARD_DATE_WIDTH,
            detailed_w = BOARD_DETAILED_WIDTH,
        )),
        task_row_divider_line(area_width, board_focused),
    ];

    let mut task_lines = Vec::new();
    let mut task_ranges = Vec::new();

    let visible_tasks =
        tasks::tasks_for_list_and_status(&app.tasks, &app.active_list, app.active_tab);

    for (task_idx, task) in visible_tasks.iter().enumerate() {
        let start = task_lines.len();
        let is_focused = app.focused_task.as_deref() == Some(task.frontmatter.id.as_str());
        let row_style = task_row_style(is_focused, app.task_action_mode);
        let prefix = if !is_focused && task.frontmatter.needs_attention {
            "! "
        } else {
            "  "
        };

        let date_value = if app.active_tab == tasks::Status::Done {
            task.frontmatter.done_at.as_deref().unwrap_or(&task.frontmatter.updated_at)
        } else {
            &task.frontmatter.created_at
        };

        let wrapped_title =
            wrap_for_title_display(&task.frontmatter.title, title_wrap_width(area_width));
        let detailed = task_detailed_marker(&task.body);
        let first_line = format!(
            "{prefix}{:<id_w$} {:<date_w$} {:<detailed_w$} {}",
            task.frontmatter.id,
            format_created_date(date_value),
            detailed,
            wrapped_title.first().cloned().unwrap_or_default(),
            id_w = BOARD_ID_WIDTH,
            date_w = BOARD_DATE_WIDTH,
            detailed_w = BOARD_DETAILED_WIDTH,
        );

        task_lines.push(Line::styled(first_line, row_style));

        for segment in wrapped_title.iter().skip(1) {
            let continuation = format!(
                "  {:<id_w$} {:<date_w$} {:<detailed_w$} {}",
                "",
                "",
                "",
                segment,
                id_w = BOARD_ID_WIDTH,
                date_w = BOARD_DATE_WIDTH,
                detailed_w = BOARD_DETAILED_WIDTH,
            );
            task_lines.push(Line::styled(continuation, row_style));
        }

        task_ranges.push(TaskLineRange {
            id: task.frontmatter.id.clone(),
            start,
            end: task_lines.len(),
        });

        if task_idx + 1 < visible_tasks.len() {
            task_lines.push(task_row_divider_line(area_width, board_focused));
        }
    }

    BoardContent {
        header,
        task_lines,
        task_ranges,
    }
}

fn task_at_position(
    tasks: &[tasks::TaskDocument],
    area: Rect,
    board_y: u16,
    active_list: &str,
    active_tab: tasks::Status,
    scroll_offset: usize,
    x: u16,
    y: u16,
) -> Option<String> {
    if y < board_y || x >= area.width {
        return None;
    }

    let start_y = board_y + BOARD_HEADER_ROWS;
    if y < start_y {
        return None;
    }

    let line_index = scroll_offset + (y - start_y) as usize;
    let mut current_line = 0usize;

    let visible_tasks =
        tasks::tasks_for_list_and_status(tasks, active_list, active_tab);

    for (task_idx, task) in visible_tasks.iter().enumerate() {
        let row_count = wrap_for_title_display(&task.frontmatter.title, title_wrap_width(area.width))
            .len()
            .max(1);
        if line_index >= current_line && line_index < current_line + row_count {
            return Some(task.frontmatter.id.clone());
        }
        current_line += row_count;
        if task_idx + 1 < visible_tasks.len() {
            current_line += 1;
        }
    }
    None
}

fn format_created_date(created_at: &str) -> String {
    if let Some(secs_str) = created_at.strip_prefix("unix:") {
        if let Ok(secs) = secs_str.parse::<i64>() {
            return format_unix_mmdd(secs);
        }
    }
    created_at.to_string()
}

fn format_unix_mmdd(secs: i64) -> String {
    const EST_OFFSET_SECS: i64 = -5 * 3_600;

    let est_secs = secs.saturating_add(EST_OFFSET_SECS);
    if est_secs < 0 {
        return "unknown".to_string();
    }

    let secs = est_secs as u64;
    let days = secs / 86_400;
    let secs_in_day = secs % 86_400;

    let (year, month, day) = civil_from_days(days as i64);
    let _ = year;
    let mon = match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "???",
    };

    let hour24 = (secs_in_day / 3_600) as u32;
    let minute = ((secs_in_day % 3_600) / 60) as u32;
    let (ampm, hour12) = match hour24 {
        0 => ("AM", 12),
        1..=11 => ("AM", hour24),
        12 => ("PM", 12),
        _ => ("PM", hour24 - 12),
    };

    format!("{} {:>2} {}:{:02}{}", mon, day, hour12, minute, ampm)
}

fn civil_from_days(days_since_unix_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_unix_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i32 + era as i32 * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn temp_tasks_dir() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let suffix = format!(
            "what-cli-test-{:06x}",
            rand::random::<u32>() & 0xFFFFFF
        );
        dir.push(suffix);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn submit_creates_task_in_active_tab() {
        let dir = temp_tasks_dir();
        let tasks_dir: &'static Path = Box::leak(dir.into_boxed_path());
        let mut app = App {
            prompt: "Task:".to_string(),
            task: "Active tab task".to_string(),
            task_cursor: 0,
            sent_at: None,
            tasks: Vec::new(),
            lists: vec![tasks::ListEntry {
                slug: "inbox".to_string(),
                display_name: tasks::DEFAULT_LIST_NAME.to_string(),
            }],
            active_list: tasks::DEFAULT_LIST_NAME.to_string(),
            list_load_warnings: Vec::new(),
            status_line: None,
            tasks_dir,
            focused_task: None,
            task_action_mode: false,
            blocked_modal: None,
            detail_task_id: None,
            entry_form: None,
            list_form: None,
            active_tab: tasks::Status::InProgress,
            focus_level: FocusLevel::Entry,
            task_scroll_offset: 0,
        };

        app.submit();
        app.refresh_list();

        let created = app
            .tasks
            .iter()
            .find(|task| task.frontmatter.title == "Active tab task")
            .expect("created task");
        assert_eq!(created.frontmatter.status, tasks::Status::InProgress);

        let _ = std::fs::remove_dir_all(tasks_dir);
    }

    #[test]
    fn cli_add_list_json_show_move_deps_delete_flow() {
        let dir = temp_tasks_dir();

        let added = cli::run(&["add".to_string(), "Alpha".to_string()], &dir).expect("add");
        let id = added.split_whitespace().next().expect("id").to_string();
        assert_eq!(id.len(), 6);

        let list_json = cli::run(&["list".to_string(), "--json".to_string()], &dir).expect("list");
        let parsed: serde_json::Value = serde_json::from_str(&list_json).expect("json parse");
        assert!(parsed.as_array().expect("array").iter().any(|row| row["id"] == id));

        let shown = cli::run(&["show".to_string(), id.clone()], &dir).expect("show");
        assert!(shown.contains("title: Alpha"));

        cli::run(
            &["move".to_string(), id.clone(), "in_progress".to_string()],
            &dir,
        )
        .expect("move in progress");

        let dep_added = cli::run(&["add".to_string(), "Dep".to_string()], &dir).expect("add dep task");
        let dep_id = dep_added.split_whitespace().next().expect("dep id").to_string();

        cli::run(
            &["deps".to_string(), "add".to_string(), id.clone(), dep_id.clone()],
            &dir,
        )
        .expect("deps add");

        let blocked = cli::run(
            &["move".to_string(), id.clone(), "in_progress".to_string()],
            &dir,
        );
        assert!(blocked.is_err());

        cli::run(
            &["move".to_string(), dep_id.clone(), "done".to_string()],
            &dir,
        )
        .expect("finish dep");

        cli::run(&["delete".to_string(), dep_id.clone()], &dir).expect("delete dep");

        let shown_after = cli::run(&["show".to_string(), id.clone()], &dir).expect("show after");
        assert!(shown_after.contains("depends_on: []") || shown_after.contains("depends_on:\n"));
        let task_after = tasks::find_task(&dir, &id).expect("find ok").expect("exists");
        assert!(!task_after.frontmatter.depends_on.iter().any(|d| d == &dep_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_deps_lists_task_dependencies() {
        let dir = temp_tasks_dir();

        let task_out = cli::run(&["add".to_string(), "Blocked".to_string()], &dir).expect("add task");
        let id = task_out.split_whitespace().next().expect("id").to_string();

        let dep_out = cli::run(&["add".to_string(), "Prerequisite".to_string()], &dir).expect("add dep");
        let dep_id = dep_out.split_whitespace().next().expect("dep id").to_string();

        cli::run(
            &[
                "deps".to_string(),
                "add".to_string(),
                id.clone(),
                dep_id.clone(),
            ],
            &dir,
        )
        .expect("deps add");

        let listed = cli::run(&["deps".to_string(), id.clone()], &dir).expect("deps list");
        assert!(listed.contains(&format!("{dep_id} \"Prerequisite\"")));
        assert!(listed.contains("depends_on_ids:"));
        assert!(listed.contains(&id));

        let listed_json = cli::run(
            &["deps".to_string(), id.clone(), "--json".to_string()],
            &dir,
        )
        .expect("deps list json");
        let parsed: serde_json::Value = serde_json::from_str(listed_json.trim()).expect("json parse");
        assert_eq!(parsed["id"], id);
        assert_eq!(parsed["depends_on"][0]["id"], dep_id);

        let empty = cli::run(&["deps".to_string(), dep_id.clone()], &dir).expect("deps empty");
        assert!(empty.contains("depends_on: (none)"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_help_includes_commands() {
        let help = cli::help_text();
        assert!(help.contains("what add"));
        assert!(help.contains("what list"));
        assert!(help.contains("what show"));
        assert!(help.contains("what move"));
        assert!(help.contains("what deps"));
        assert!(help.contains("what delete"));
        assert!(help.contains("in_progress"));
    }

    #[test]
    fn cli_usage_errors() {
        let dir = temp_tasks_dir();
        assert!(cli::run(&[], &dir).is_err());
        assert!(cli::run(&["move".to_string()], &dir).is_err());
        assert!(cli::run(&["deps".to_string(), "add".to_string()], &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_row_style_uses_subtle_purple_for_keyboard_nav() {
        let nav = task_row_style(true, false);
        assert_eq!(nav.bg, Some(TASK_ROW_NAV_FOCUS_BG));
        assert_eq!(nav.fg, None);

        let action = task_row_style(true, true);
        assert_eq!(action.bg, Some(STATUS_TAB_ACTIVE_BG));
        assert_eq!(action.fg, Some(Color::White));

        let normal = task_row_style(false, false);
        assert_eq!(normal.bg, None);
    }

    #[test]
    fn enter_action_routes_input_and_list_correctly() {
        assert_eq!(
            enter_action(EnterContext {
                task: "buy milk",
                focused_task: false,
            }),
            EnterAction::Submit
        );
        assert_eq!(
            enter_action(EnterContext {
                task: "buy milk",
                focused_task: true,
            }),
            EnterAction::Submit
        );
        assert_eq!(
            enter_action(EnterContext {
                task: "",
                focused_task: true,
            }),
            EnterAction::TaskActionMode
        );
        assert_eq!(
            enter_action(EnterContext {
                task: "",
                focused_task: false,
            }),
            EnterAction::Submit
        );
    }

    #[test]
    fn tab_counts_only_include_active_list() {
        let mut inbox_task = sample_task("aaaaaa", "Inbox task", tasks::Status::Backlog);
        inbox_task.frontmatter.list = tasks::DEFAULT_LIST_NAME.to_string();
        let mut work_task = sample_task("bbbbbb", "Work task", tasks::Status::Backlog);
        work_task.frontmatter.list = "Work".to_string();
        let tasks = vec![inbox_task, work_task];

        let inbox_counts = tab_counts(&tasks, tasks::DEFAULT_LIST_NAME);
        assert_eq!(inbox_counts[tasks::Status::Backlog.tab_index()], 1);
        assert_eq!(tab_counts(&tasks, "Work")[tasks::Status::Backlog.tab_index()], 1);
    }

    fn sample_task(id: &str, title: &str, status: tasks::Status) -> tasks::TaskDocument {
        tasks::TaskDocument {
            frontmatter: tasks::TaskFrontmatter {
                id: id.to_string(),
                title: title.to_string(),
                status,
                list: tasks::DEFAULT_LIST_NAME.to_string(),
                depends_on: Vec::new(),
                parent: None,
                labels: Vec::new(),
                created_at: "unix:0".to_string(),
                updated_at: "unix:0".to_string(),
                done_at: None,
                needs_attention: false,
                attention_reason: String::new(),
                attention_from: Vec::new(),
                sort_order: 0,
            },
            body: String::new(),
        }
    }

    #[test]
    fn list_cap_line_uses_lower_half_fill_outside_active_tab() {
        let list_rect = Some(Rect::new(10, 4, 8, 1));
        let line = list_cap_line(
            30,
            list_rect,
            true,
            false,
            LIST_TAB_ACTIVE_BG,
        );

        let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text.chars().count(), 30);
        assert!(text.chars().all(|ch| ch == '▄'));
        assert_eq!(line.spans[0].style.fg, Some(LIST_ROW_SELECTED_BG));
        assert_eq!(line.spans[1].style.fg, Some(LIST_TAB_ACTIVE_BG));
        assert_eq!(line.spans[2].style.fg, Some(LIST_ROW_SELECTED_BG));
    }

    #[test]
    fn list_cap_line_uses_board_bg_when_status_focused() {
        let list_rect = Some(Rect::new(0, 4, 6, 1));
        let line = list_cap_line(
            20,
            list_rect,
            false,
            true,
            LIST_TAB_INACTIVE_BG,
        );

        let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text.chars().count(), 20);
        assert!(text.chars().all(|ch| ch == '▄'));
        assert_eq!(line.spans[0].style.fg, Some(LIST_TAB_INACTIVE_BG));
        assert_eq!(line.spans[1].style.fg, Some(BOARD_BG));
    }

    #[test]
    fn list_cap_line_uses_shell_bg_when_entry_focused() {
        let list_rect = Some(Rect::new(4, 3, 6, 1));
        let line = list_cap_line(
            16,
            list_rect,
            false,
            false,
            LIST_TAB_INACTIVE_BG,
        );

        let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text.chars().count(), 16);
        assert!(text.chars().all(|ch| ch == '▄'));
        assert_eq!(line.spans[0].style.fg, Some(SHELL_BG));
        assert_eq!(line.spans[1].style.fg, Some(LIST_TAB_INACTIVE_BG));
        assert_eq!(line.spans[2].style.fg, Some(SHELL_BG));
        assert_eq!(SHELL_BG, Color::Rgb(0x12, 0x12, 0x18));
    }

    fn tab_seam_style_at(line: &Line, index: usize) -> Style {
        let mut pos = 0;
        for span in &line.spans {
            let len = span.content.chars().count();
            if index < pos + len {
                return span.style;
            }
            pos += len;
        }
        panic!("no span at index {index}");
    }

    #[test]
    fn tab_seam_overlap_matches_list_focus_palette_when_entry_focused() {
        let list_rect = Some(Rect::new(90, 5, 10, 1));
        let status_rect = Some(Rect::new(85, 7, 20, 1));
        let line = tab_seam_line(
            120,
            list_rect,
            status_rect,
            false,
            false,
            LIST_TAB_INACTIVE_BG,
            STATUS_TAB_INACTIVE_BG,
        );

        let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text.chars().nth(90), Some('▄'));
        let overlap_style = tab_seam_style_at(&line, 90);
        assert_eq!(overlap_style.fg, Some(TAB_SEAM_STATUS_UNDER_LIST_BG));
        assert_eq!(overlap_style.bg, Some(LIST_TAB_INACTIVE_BG));
    }

    #[test]
    fn tab_seam_overlap_uses_list_green_bg_when_status_focused() {
        let list_rect = Some(Rect::new(90, 5, 10, 1));
        let status_rect = Some(Rect::new(85, 7, 20, 1));
        let line = tab_seam_line(
            120,
            list_rect,
            status_rect,
            true,
            false,
            LIST_TAB_INACTIVE_BG,
            STATUS_TAB_ACTIVE_BG,
        );

        let overlap_style = tab_seam_style_at(&line, 90);
        assert_eq!(overlap_style.fg, Some(STATUS_TAB_ACTIVE_BG));
        assert_eq!(overlap_style.bg, Some(LIST_TAB_INACTIVE_BG));
    }

    #[test]
    fn tab_seam_fill_matches_list_focus_palette_when_entry_focused() {
        let line = tab_seam_line(
            20,
            None,
            None,
            false,
            false,
            LIST_TAB_INACTIVE_BG,
            STATUS_TAB_INACTIVE_BG,
        );

        let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text.chars().count(), 20);
        assert!(text.chars().all(|ch| ch == '▄'));
        assert_eq!(line.spans[0].style.fg, Some(BOARD_BG));
        assert_eq!(line.spans[0].style.bg, Some(SHELL_BG));
    }

    #[test]
    fn tab_seam_line_preserves_horizontal_positions() {
        let list_rect = Some(Rect::new(90, 5, 10, 1));
        let status_rect = Some(Rect::new(0, 7, 12, 1));
        let line = tab_seam_line(
            120,
            list_rect,
            status_rect,
            false,
            true,
            LIST_TAB_ACTIVE_BG,
            STATUS_TAB_INACTIVE_BG,
        );

        let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(text.chars().count(), 120);
        assert_eq!(text.chars().nth(0), Some('▄'));
        assert_eq!(text.chars().nth(11), Some('▄'));
        assert_eq!(text.chars().nth(12), Some('▄'));
        assert_eq!(text.chars().nth(90), Some('▀'));
        assert_eq!(text.chars().nth(99), Some('▀'));
        assert_eq!(text.chars().nth(100), Some('▄'));
    }

    #[test]
    fn tab_seam_cell_handles_overlap_and_focus() {
        assert_eq!(tab_seam_cell_char(tab_seam_cell(true, true)), '▄');
        assert_eq!(tab_seam_cell_char(tab_seam_cell(false, true)), '▄');
        assert_eq!(tab_seam_cell_char(tab_seam_cell(true, false)), '▀');
        assert_eq!(tab_seam_cell_char(tab_seam_cell(false, false)), '▄');
        assert_eq!(tab_seam_cell(false, false), TabSeamCell::TabSeamFill);
        assert_eq!(tab_seam_cell(true, false), TabSeamCell::ListTab);
        assert_eq!(tab_seam_cell(true, true), TabSeamCell::StatusTabUnderList);
        assert_eq!(tab_seam_cell(false, true), TabSeamCell::StatusTab);
    }

    #[test]
    fn task_detailed_marker_reflects_body_content() {
        assert_eq!(task_detailed_marker(""), "");
        assert_eq!(task_detailed_marker("   \n  "), "");
        assert_eq!(task_detailed_marker("Some notes"), "✓");
    }

    #[test]
    fn task_at_position_aligns_with_rendered_rows() {
        let area = Rect::new(0, 0, 120, 40);
        let board_y = 10;
        let header_rows = 2;
        let first_task_y = board_y + header_rows;
        let second_task_y = first_task_y + 2;

        let task_list = vec![
            sample_task("aaaaaa", "First", tasks::Status::Backlog),
            sample_task("bbbbbb", "Second", tasks::Status::Backlog),
            sample_task("cccccc", "Other tab", tasks::Status::Done),
        ];

        assert_eq!(
            task_at_position(
                &task_list,
                area,
                board_y,
                tasks::DEFAULT_LIST_NAME,
                tasks::Status::Backlog,
                0,
                0,
                first_task_y
            ),
            Some("aaaaaa".to_string())
        );
        assert_eq!(
            task_at_position(
                &task_list,
                area,
                board_y,
                tasks::DEFAULT_LIST_NAME,
                tasks::Status::Backlog,
                0,
                0,
                second_task_y
            ),
            Some("bbbbbb".to_string())
        );
        assert_eq!(
            task_at_position(
                &task_list,
                area,
                board_y,
                tasks::DEFAULT_LIST_NAME,
                tasks::Status::Backlog,
                0,
                0,
                board_y
            ),
            None
        );
        assert_eq!(
            task_at_position(
                &task_list,
                area,
                board_y,
                tasks::DEFAULT_LIST_NAME,
                tasks::Status::Backlog,
                0,
                0,
                board_y + 1
            ),
            None
        );
    }

    #[test]
    fn task_at_position_respects_scroll_offset() {
        let area = Rect::new(0, 0, 120, 40);
        let board_y = 10;
        let first_task_y = board_y + BOARD_HEADER_ROWS;

        let task_list = vec![
            sample_task("aaaaaa", "First", tasks::Status::Backlog),
            sample_task("bbbbbb", "Second", tasks::Status::Backlog),
            sample_task("cccccc", "Third", tasks::Status::Backlog),
        ];

        assert_eq!(
            task_at_position(
                &task_list,
                area,
                board_y,
                tasks::DEFAULT_LIST_NAME,
                tasks::Status::Backlog,
                2,
                0,
                first_task_y
            ),
            Some("bbbbbb".to_string())
        );
        assert_eq!(
            task_at_position(
                &task_list,
                area,
                board_y,
                tasks::DEFAULT_LIST_NAME,
                tasks::Status::Backlog,
                3,
                0,
                first_task_y + 1
            ),
            Some("cccccc".to_string())
        );
    }

    #[test]
    fn ensure_focused_task_visible_scrolls_one_task_at_a_time() {
        let area = Rect::new(0, 0, 120, 14);
        let mut app = App {
            prompt: "Task:".to_string(),
            task: String::new(),
            task_cursor: 0,
            sent_at: None,
            tasks: (0..5)
                .map(|idx| sample_task(&format!("id{idx:04}"), &format!("Task {idx}"), tasks::Status::Backlog))
                .collect(),
            lists: vec![tasks::ListEntry {
                slug: "inbox".to_string(),
                display_name: tasks::DEFAULT_LIST_NAME.to_string(),
            }],
            active_list: tasks::DEFAULT_LIST_NAME.to_string(),
            list_load_warnings: Vec::new(),
            status_line: None,
            tasks_dir: Path::new(tasks::WHAT_DIR),
            focused_task: Some("id0002".to_string()),
            task_action_mode: false,
            blocked_modal: None,
            detail_task_id: None,
            entry_form: None,
            list_form: None,
            active_tab: tasks::Status::Backlog,
            focus_level: FocusLevel::Status,
            task_scroll_offset: 0,
        };

        app.ensure_focused_task_visible(area, ScrollDirection::Down);
        assert_eq!(app.task_scroll_offset, 3);

        app.focused_task = Some("id0001".to_string());
        app.task_scroll_offset = 4;
        app.ensure_focused_task_visible(area, ScrollDirection::Up);
        assert_eq!(app.task_scroll_offset, 2);
    }

    #[test]
    fn mouse_wheel_scrolls_board_within_bounds() {
        let area = Rect::new(0, 0, 120, 14);
        let mut app = App {
            prompt: "Task:".to_string(),
            task: String::new(),
            task_cursor: 0,
            sent_at: None,
            tasks: (0..5)
                .map(|idx| sample_task(&format!("id{idx:04}"), &format!("Task {idx}"), tasks::Status::Backlog))
                .collect(),
            lists: vec![tasks::ListEntry {
                slug: "inbox".to_string(),
                display_name: tasks::DEFAULT_LIST_NAME.to_string(),
            }],
            active_list: tasks::DEFAULT_LIST_NAME.to_string(),
            list_load_warnings: Vec::new(),
            status_line: None,
            tasks_dir: Path::new(tasks::WHAT_DIR),
            focused_task: None,
            task_action_mode: false,
            blocked_modal: None,
            detail_task_id: None,
            entry_form: None,
            list_form: None,
            active_tab: tasks::Status::Backlog,
            focus_level: FocusLevel::Status,
            task_scroll_offset: 0,
        };

        let (visible_height, max_scroll) = app.board_scroll_bounds(area);
        assert!(visible_height > 0 && max_scroll > 0, "fixture must overflow the board");

        app.scroll_board(area, MOUSE_SCROLL_LINES);
        assert_eq!(app.task_scroll_offset, (MOUSE_SCROLL_LINES as usize).min(max_scroll));

        // Wheeling past the end stops at the last screenful.
        for _ in 0..10 {
            app.scroll_board(area, MOUSE_SCROLL_LINES);
        }
        assert_eq!(app.task_scroll_offset, max_scroll);

        // Wheeling back up stops at the top rather than underflowing.
        for _ in 0..10 {
            app.scroll_board(area, -MOUSE_SCROLL_LINES);
        }
        assert_eq!(app.task_scroll_offset, 0);
    }

    #[test]
    fn mouse_wheel_does_not_move_focus() {
        let area = Rect::new(0, 0, 120, 14);
        let mut app = App {
            prompt: "Task:".to_string(),
            task: String::new(),
            task_cursor: 0,
            sent_at: None,
            tasks: (0..5)
                .map(|idx| sample_task(&format!("id{idx:04}"), &format!("Task {idx}"), tasks::Status::Backlog))
                .collect(),
            lists: vec![tasks::ListEntry {
                slug: "inbox".to_string(),
                display_name: tasks::DEFAULT_LIST_NAME.to_string(),
            }],
            active_list: tasks::DEFAULT_LIST_NAME.to_string(),
            list_load_warnings: Vec::new(),
            status_line: None,
            tasks_dir: Path::new(tasks::WHAT_DIR),
            focused_task: Some("id0000".to_string()),
            task_action_mode: true,
            blocked_modal: None,
            detail_task_id: None,
            entry_form: None,
            list_form: None,
            active_tab: tasks::Status::Backlog,
            focus_level: FocusLevel::Status,
            task_scroll_offset: 0,
        };

        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 12,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        app.handle_mouse(wheel, area);

        assert_eq!(app.task_scroll_offset, MOUSE_SCROLL_LINES as usize);
        assert_eq!(app.focused_task.as_deref(), Some("id0000"));
        assert!(app.task_action_mode);
    }

    fn list_entry(slug: &str, display_name: &str) -> tasks::ListEntry {
        tasks::ListEntry {
            slug: slug.to_string(),
            display_name: display_name.to_string(),
        }
    }

    fn app_with_lists(lists: Vec<tasks::ListEntry>, active: &str) -> App {
        App {
            prompt: "Task:".to_string(),
            task: String::new(),
            task_cursor: 0,
            sent_at: None,
            tasks: Vec::new(),
            lists,
            active_list: active.to_string(),
            list_load_warnings: Vec::new(),
            status_line: None,
            tasks_dir: Path::new(tasks::WHAT_DIR),
            focused_task: None,
            task_action_mode: false,
            blocked_modal: None,
            detail_task_id: None,
            entry_form: None,
            list_form: None,
            active_tab: tasks::Status::Backlog,
            focus_level: FocusLevel::Lists,
            task_scroll_offset: 0,
        }
    }

    #[test]
    fn new_list_tab_sits_left_of_the_right_aligned_group() {
        let area = Rect::new(0, 0, 120, 20);
        let lists = vec![
            list_entry("default", "Inbox"),
            list_entry("cleanup", "Cleanup"),
        ];
        let counts = vec![2usize, 1usize];
        let tabs = list_tab_rects(area, 5, &lists, &counts);
        let plus = new_list_tab_rect(area, 5, &lists, &counts);

        assert_eq!(plus.width, NEW_LIST_TAB_LABEL.chars().count() as u16);
        assert_eq!(plus.y, 5);
        assert_eq!(
            plus.x + plus.width,
            tabs[0].x,
            "the + must butt up against the first tab"
        );

        assert!(new_list_tab_hit(area, 5, &lists, &counts, plus.x, 5));
        assert!(new_list_tab_hit(area, 5, &lists, &counts, plus.x + plus.width - 1, 5));
        // Just past the + is the first list tab, not the +.
        assert!(!new_list_tab_hit(area, 5, &lists, &counts, tabs[0].x, 5));
        // Wrong row.
        assert!(!new_list_tab_hit(area, 5, &lists, &counts, plus.x, 6));
    }

    #[test]
    fn new_list_tab_disappears_when_tabs_fill_the_row() {
        // Narrow terminal: the list tabs alone overrun the width, so there is
        // nowhere to put the + and it must not be drawn or clickable.
        let area = Rect::new(0, 0, 12, 20);
        let lists = vec![list_entry("default", "Inbox")];
        let counts = vec![2usize];
        let plus = new_list_tab_rect(area, 5, &lists, &counts);
        assert_eq!(plus.width, 0);
        assert!(!new_list_tab_hit(area, 5, &lists, &counts, 0, 5));
    }

    #[test]
    fn list_delete_form_refuses_default_and_last_list() {
        let mut app = app_with_lists(
            vec![
                list_entry("default", "Inbox"),
                list_entry("cleanup", "Cleanup"),
            ],
            "Inbox",
        );
        app.open_list_delete_form();
        assert!(app.list_form.is_none(), "default list must not be deletable");
        assert!(app.status_line.as_deref().unwrap_or("").contains("default"));

        let mut app = app_with_lists(vec![list_entry("only", "Only")], "Only");
        app.open_list_delete_form();
        assert!(app.list_form.is_none(), "last list must not be deletable");
        assert!(app.status_line.as_deref().unwrap_or("").contains("last list"));
    }

    #[test]
    fn list_delete_form_offers_every_other_list_as_a_reassign_target() {
        let mut app = app_with_lists(
            vec![
                list_entry("default", "Inbox"),
                list_entry("cleanup", "Cleanup"),
                list_entry("archive", "Archive"),
            ],
            "Cleanup",
        );
        app.tasks = vec![sample_task("aaaaaa", "On cleanup", tasks::Status::Backlog)];
        app.tasks[0].frontmatter.list = "Cleanup".to_string();

        app.open_list_delete_form();
        let form = app.list_form.as_ref().expect("delete form opens");
        assert!(matches!(
            &form.mode,
            ListFormMode::Delete { display_name, task_count, .. }
                if display_name == "Cleanup" && *task_count == 1
        ));
        assert_eq!(form.reassign, vec!["Inbox".to_string(), "Archive".to_string()]);

        // Arrows cycle the target and wrap in both directions.
        let press = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        app.handle_list_form_key(press(KeyCode::Right));
        assert_eq!(app.list_form.as_ref().unwrap().reassign_idx, 1);
        app.handle_list_form_key(press(KeyCode::Right));
        assert_eq!(app.list_form.as_ref().unwrap().reassign_idx, 0);
        app.handle_list_form_key(press(KeyCode::Left));
        assert_eq!(app.list_form.as_ref().unwrap().reassign_idx, 1);

        // Delete has no text field, so typing must not build up a name.
        app.handle_list_form_key(press(KeyCode::Char('x')));
        assert!(app.list_form.as_ref().unwrap().name.is_empty());

        app.handle_list_form_key(press(KeyCode::Esc));
        assert!(app.list_form.is_none(), "esc closes the form");
    }

    #[test]
    fn list_delete_form_offers_no_targets_for_an_empty_list() {
        let mut app = app_with_lists(
            vec![
                list_entry("default", "Inbox"),
                list_entry("cleanup", "Cleanup"),
            ],
            "Cleanup",
        );
        app.open_list_delete_form();
        let form = app.list_form.as_ref().expect("delete form opens");
        assert!(form.reassign.is_empty());
        assert!(matches!(&form.mode, ListFormMode::Delete { task_count: 0, .. }));
    }

    #[test]
    fn list_rename_form_prefills_the_current_name_and_edits_it() {
        let mut app = app_with_lists(
            vec![
                list_entry("default", "Inbox"),
                list_entry("cleanup", "Cleanup"),
            ],
            "Cleanup",
        );
        app.open_list_rename_form();
        let form = app.list_form.as_ref().expect("rename form opens");
        assert_eq!(form.name, "Cleanup");
        assert_eq!(form.name_cursor, "Cleanup".len());
        assert!(matches!(&form.mode, ListFormMode::Rename { key } if key == "cleanup"));

        let press = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        app.handle_list_form_key(press(KeyCode::Backspace));
        app.handle_list_form_key(press(KeyCode::Char('!')));
        assert_eq!(app.list_form.as_ref().unwrap().name, "Cleanu!");
    }

    #[test]
    fn list_keys_only_bind_while_the_list_row_is_focused() {
        let area = Rect::new(0, 0, 120, 20);
        let lists = vec![
            list_entry("default", "Inbox"),
            list_entry("cleanup", "Cleanup"),
        ];
        let press = |code| KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);

        let mut app = app_with_lists(lists.clone(), "Cleanup");
        app.handle_key(press(KeyCode::Char('n')), area);
        assert!(matches!(
            app.list_form.as_ref().map(|f| &f.mode),
            Some(ListFormMode::Create)
        ));

        // With the entry input focused the same key is just text.
        let mut app = app_with_lists(lists, "Cleanup");
        app.focus_level = FocusLevel::Entry;
        app.handle_key(press(KeyCode::Char('n')), area);
        assert!(app.list_form.is_none());
        assert_eq!(app.task, "n");
    }
}
