mod tasks;

use std::{
    env, fs,
    io::{self, Stdout},
    path::Path,
    process,
    time::{Duration, Instant},
};

use anyhow::Result;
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

struct App {
    prompt: String,
    task: String,
    task_cursor: usize,
    sent_at: Option<Instant>,
    tasks: Vec<tasks::TaskDocument>,
    status_line: Option<String>,
    tasks_dir: &'static Path,
    dragging_task: Option<String>,
    focused_task: Option<String>,
    blocked_modal: Option<Vec<BlockedDependency>>,
    detail_task_id: Option<String>,
    last_click: Option<(String, Instant)>,
}

impl App {
    fn load() -> Self {
        let settings_path = ".backlog-task-create.json";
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
            status_line: None,
            tasks_dir: Path::new(".tasks"),
            dragging_task: None,
            focused_task: None,
            blocked_modal: None,
            detail_task_id: None,
            last_click: None,
        };
        app.refresh_list();
        app
    }

    fn refresh_list(&mut self) {
        match tasks::load_tasks(self.tasks_dir) {
            Ok(tasks) => {
                self.tasks = tasks;
                self.status_line = None;
            }
            Err(err) => {
                self.tasks.clear();
                self.status_line = Some(format!("Failed to load tasks: {err}"));
            }
        }
    }

    fn submit(&mut self) {
        let task = self.task.trim();
        if task.is_empty() {
            return;
        }

        if tasks::create_task(self.tasks_dir, task).is_ok() {
            self.refresh_list();
        } else {
            self.status_line = Some("Failed to create task".to_string());
        }

        self.task.clear();
        self.task_cursor = 0;
        self.sent_at = Some(Instant::now());
    }

    fn tick(&mut self) {
        if matches!(self.sent_at, Some(t) if t.elapsed() >= Duration::from_secs(1)) {
            self.sent_at = None;
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char(c) => {
                self.task.insert(self.task_cursor, c);
                self.task_cursor += 1;
            }
            KeyCode::Backspace => {
                if self.task_cursor > 0 {
                    self.task_cursor -= 1;
                    self.task.remove(self.task_cursor);
                }
            }
            KeyCode::Delete => {
                if self.task_cursor < self.task.len() {
                    self.task.remove(self.task_cursor);
                }
            }
            KeyCode::Left => {
                self.task_cursor = self.task_cursor.saturating_sub(1);
            }
            KeyCode::Right => {
                self.task_cursor = (self.task_cursor + 1).min(self.task.len());
            }
            KeyCode::Home => self.task_cursor = 0,
            KeyCode::End => self.task_cursor = self.task.len(),
            KeyCode::Enter => self.submit(),
            KeyCode::Tab => {}
            _ => {}
        }
    }

    fn handle_mouse(&mut self, m: MouseEvent, area: Rect) {
        if self.detail_task_id.is_some() {
            if matches!(m.kind, MouseEventKind::Down(_)) {
                self.detail_task_id = None;
            }
            return;
        }

        if self.blocked_modal.is_some() {
            if matches!(m.kind, MouseEventKind::Down(_)) {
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
                    self.focused_task = Some(dep.id.clone());
                    self.blocked_modal = None;
                    self.status_line = Some(format!(
                        "Dependency selected: {} {} ({})",
                        dep.id,
                        dep.title,
                        dep.status.as_header()
                    ));
                    return;
                }

                if let Some(id) = task_at_position(&self.tasks, area, m.column, m.row) {
                    if tasks::acknowledge_attention(self.tasks_dir, &id).unwrap_or(false) {
                        self.status_line = Some(format!("Acknowledged attention on {id}"));
                        self.refresh_list();
                        return;
                    }
                }
            }
            return;
        }

        match m.kind {
            MouseEventKind::Down(_) => {
                if let Some(id) = task_at_position(&self.tasks, area, m.column, m.row) {
                    let now = Instant::now();
                    let is_double_click = self
                        .last_click
                        .as_ref()
                        .map(|(last_id, at)| last_id == &id && now.duration_since(*at) <= Duration::from_millis(500))
                        .unwrap_or(false);

                    if is_double_click {
                        self.detail_task_id = Some(id.clone());
                        self.dragging_task = None;
                        self.last_click = None;
                        return;
                    }

                    self.last_click = Some((id.clone(), now));
                    self.dragging_task = Some(id.clone());
                    self.focused_task = Some(id);
                }
            }
            MouseEventKind::Up(_) => {
                if let Some(id) = self.dragging_task.take() {
                    if let Some(target_status) = status_for_column(area, m.column, m.row) {
                        match tasks::move_task(self.tasks_dir, &id, target_status) {
                            Ok(()) => {
                                self.status_line =
                                    Some(format!("Moved {id} to {}", target_status.as_header()));
                                self.refresh_list();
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
                                            let (title, status) = self
                                                .tasks
                                                .iter()
                                                .find(|t| t.frontmatter.id == dep_id)
                                                .map(|t| {
                                                    (t.frontmatter.title.clone(), t.frontmatter.status)
                                                })
                                                .unwrap_or_else(|| {
                                                    ("(missing)".to_string(), tasks::Status::Backlog)
                                                });
                                            BlockedDependency {
                                                id: dep_id,
                                                title,
                                                status,
                                            }
                                        })
                                        .collect::<Vec<_>>();
                                    self.blocked_modal = Some(deps);
                                }
                                self.status_line = Some(msg);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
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

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    res
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let mut app = App::load();
    loop {
        app.tick();
        terminal.draw(|f| ui(f, &app))?;

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(k) if k.code == KeyCode::Esc => break,
                Event::Key(k) => app.handle_key(k),
                Event::Mouse(m) => {
                    let area = terminal.size()?;
                    app.handle_mouse(m, area);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn parse_status(input: &str) -> Result<tasks::Status> {
    match input {
        "backlog" => Ok(tasks::Status::Backlog),
        "in_progress" | "in-progress" | "inprogress" => Ok(tasks::Status::InProgress),
        "stopped" => Ok(tasks::Status::Stopped),
        "done" => Ok(tasks::Status::Done),
        _ => anyhow::bail!("Invalid status `{input}`. Use backlog|in_progress|stopped|done"),
    }
}

fn run_task_cli(args: &[String], tasks_dir: &Path) -> Result<String> {
    let mut args = args.iter();
    let mut out = String::new();

    match args.next().map(|s| s.as_str()) {
        Some("add") => {
            let title = args.cloned().collect::<Vec<_>>().join(" ");
            let task = tasks::create_task(tasks_dir, &title)?;
            out.push_str(&format!("{} {}\n", task.frontmatter.id, task.frontmatter.title));
        }
        Some("list") => {
            let json = args.any(|a| a == "--json");
            let tasks = tasks::load_tasks(tasks_dir)?;
            if json {
                #[derive(Serialize)]
                struct Row {
                    id: String,
                    title: String,
                    status: tasks::Status,
                }

                let rows: Vec<Row> = tasks
                    .iter()
                    .map(|t| Row {
                        id: t.frontmatter.id.clone(),
                        title: t.frontmatter.title.clone(),
                        status: t.frontmatter.status,
                    })
                    .collect();
                out.push_str(&serde_json::to_string_pretty(&rows)?);
                out.push('\n');
            } else {
                for status in tasks::Status::ordered() {
                    out.push_str(&format!("{}\n", status.as_header()));
                    for task in tasks.iter().filter(|t| t.frontmatter.status == status) {
                        out.push_str(&format!("  {} {}\n", task.frontmatter.id, task.frontmatter.title));
                    }
                    out.push('\n');
                }
            }
        }
        Some("show") => {
            let Some(id) = args.next() else {
                anyhow::bail!("Usage: task show <id>");
            };
            match tasks::find_task(tasks_dir, id)? {
                Some(task) => {
                    let rendered = tasks::serialize_task_markdown(&task)?;
                    out.push_str(&rendered);
                }
                None => anyhow::bail!("Task `{id}` not found"),
            }
        }
        Some("move") => {
            let Some(id) = args.next() else {
                anyhow::bail!("Usage: task move <id> <status>");
            };
            let Some(status) = args.next() else {
                anyhow::bail!("Usage: task move <id> <status>");
            };
            let status = parse_status(status)?;
            tasks::move_task(tasks_dir, id, status)?;
            out.push_str(&format!("Moved {id} to {}\n", status.as_header()));
        }
        Some("deps") => {
            let Some(sub) = args.next() else {
                anyhow::bail!("Usage: task deps <add|rm> <id> <dep_id>");
            };
            let Some(id) = args.next() else {
                anyhow::bail!("Usage: task deps <add|rm> <id> <dep_id>");
            };
            let Some(dep_id) = args.next() else {
                anyhow::bail!("Usage: task deps <add|rm> <id> <dep_id>");
            };
            match sub.as_str() {
                "add" => {
                    tasks::add_dependency(tasks_dir, id, dep_id)?;
                    out.push_str(&format!("Added dependency {dep_id} -> {id}\n"));
                }
                "rm" => {
                    tasks::remove_dependency(tasks_dir, id, dep_id)?;
                    out.push_str(&format!("Removed dependency {dep_id} from {id}\n"));
                }
                _ => anyhow::bail!("Usage: task deps <add|rm> <id> <dep_id>"),
            }
        }
        Some("delete") => {
            let Some(id) = args.next() else {
                anyhow::bail!("Usage: task delete <id>");
            };
            let updated = tasks::delete_task(tasks_dir, id)?;
            if updated.is_empty() {
                out.push_str(&format!("Deleted {id}\n"));
            } else {
                out.push_str(&format!("Deleted {id}; updated dependents: {}\n", updated.join(", ")));
            }
        }
        Some(cmd) => anyhow::bail!("Unknown task command `{cmd}`"),
        None => anyhow::bail!("Usage: task <add|list|show|move|deps|delete> ..."),
    }

    Ok(out)
}

fn try_cli_mode() -> Result<bool> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("task") {
        return Ok(false);
    }

    let output = run_task_cli(&args[1..], Path::new(".tasks"))?;
    print!("{output}");
    process::exit(0);
}

fn ui(f: &mut Frame, app: &App) {
    let area = f.size();

    let status = if app.sent_at.is_some() { "✓ " } else { "  " };
    let prompt_len = app.prompt.len() as u16;
    let status_len = 2u16;
    let input_x = status_len + prompt_len + 1;
    let input_width = area.width.saturating_sub(input_x);

    let y = 1;
    f.render_widget(Paragraph::new(status), Rect::new(0, y, status_len, 1));
    f.render_widget(Paragraph::new(app.prompt.as_str()), Rect::new(status_len, y, prompt_len, 1));

    let input_style = Style::default().bg(Color::Rgb(40, 40, 40));
    let input_text = format!("{:<width$}", app.task, width = input_width as usize);
    let input = Paragraph::new(input_text).style(input_style);
    f.render_widget(input, Rect::new(input_x, y, input_width, 1));

    let board_y = y + 3;
    let board_height = area.height.saturating_sub(board_y);
    if board_height > 0 {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(25),
                Constraint::Percentage(25),
                Constraint::Percentage(25),
                Constraint::Percentage(25),
            ])
            .split(Rect::new(0, board_y, area.width, board_height));

        for (idx, status) in tasks::Status::ordered().iter().enumerate() {
            let mut lines = vec![Line::from(status.as_header().to_string()), Line::from("")];
            for task in app.tasks.iter().filter(|t| t.frontmatter.status == *status) {
                let mut prefix = "";
                if app.focused_task.as_deref() == Some(task.frontmatter.id.as_str()) {
                    prefix = "> ";
                } else if task.frontmatter.needs_attention {
                    prefix = "! ";
                }
                lines.push(Line::from(format!("{prefix}{} {}", task.frontmatter.id, task.frontmatter.title)));
            }

            let mut block = Block::default().borders(Borders::ALL);
            if app.dragging_task.is_some() {
                block = block.border_style(Style::default().fg(Color::DarkGray));
            }
            if app
                .tasks
                .iter()
                .any(|t| t.frontmatter.status == *status && t.frontmatter.needs_attention)
            {
                block = block.border_style(Style::default().fg(Color::LightRed));
            }
            f.render_widget(Paragraph::new(lines).block(block), columns[idx]);
        }

        if let Some(msg) = &app.status_line {
            let status_rect = Rect::new(0, board_y.saturating_sub(1), area.width, 1);
            f.render_widget(Paragraph::new(msg.as_str()), status_rect);
        }
    }

    if let Some(detail_id) = &app.detail_task_id {
        let modal = centered_rect(70, 70, area);
        f.render_widget(Clear, modal);

        if let Some(task) = app.tasks.iter().find(|t| t.frontmatter.id == *detail_id) {
            let mut lines = vec![
                Line::from(format!("id: {}", task.frontmatter.id)),
                Line::from(format!("title: {}", task.frontmatter.title)),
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

    f.set_cursor(input_x + app.task_cursor as u16, y);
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

fn status_for_column(area: Rect, x: u16, y: u16) -> Option<tasks::Status> {
    let board_y = 4;
    if y < board_y || x >= area.width {
        return None;
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
        ])
        .split(Rect::new(0, board_y, area.width, area.height.saturating_sub(board_y)));

    for (idx, rect) in columns.iter().enumerate() {
        if x >= rect.x && x < rect.x + rect.width {
            return Some(tasks::Status::ordered()[idx]);
        }
    }
    None
}

fn task_at_position(tasks: &[tasks::TaskDocument], area: Rect, x: u16, y: u16) -> Option<String> {
    let board_y = 4;
    if y < board_y || x >= area.width {
        return None;
    }

    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
        ])
        .split(Rect::new(0, board_y, area.width, area.height.saturating_sub(board_y)));

    for (idx, rect) in columns.iter().enumerate() {
        if x < rect.x || x >= rect.x + rect.width {
            continue;
        }
        let status = tasks::Status::ordered()[idx];
        let status_tasks: Vec<&tasks::TaskDocument> = tasks
            .iter()
            .filter(|t| t.frontmatter.status == status)
            .collect();

        // inside block: border+header+blank, tasks start at +3
        let start_y = rect.y + 3;
        for (row, task) in status_tasks.iter().enumerate() {
            if y == start_y + row as u16 {
                return Some(task.frontmatter.id.clone());
            }
        }
    }

    None
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn temp_tasks_dir() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        let suffix = format!(
            "backlog-task-create-cli-test-{:06x}",
            rand::random::<u32>() & 0xFFFFFF
        );
        dir.push(suffix);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn cli_add_list_json_show_move_deps_delete_flow() {
        let dir = temp_tasks_dir();

        let added = run_task_cli(&["add".to_string(), "Alpha".to_string()], &dir).expect("add");
        let id = added.split_whitespace().next().expect("id").to_string();
        assert_eq!(id.len(), 6);

        let list_json = run_task_cli(&["list".to_string(), "--json".to_string()], &dir).expect("list");
        let parsed: serde_json::Value = serde_json::from_str(&list_json).expect("json parse");
        assert!(parsed.as_array().expect("array").iter().any(|row| row["id"] == id));

        let shown = run_task_cli(&["show".to_string(), id.clone()], &dir).expect("show");
        assert!(shown.contains("title: Alpha"));

        run_task_cli(
            &["move".to_string(), id.clone(), "in_progress".to_string()],
            &dir,
        )
        .expect("move in progress");

        let dep_added = run_task_cli(&["add".to_string(), "Dep".to_string()], &dir).expect("add dep task");
        let dep_id = dep_added.split_whitespace().next().expect("dep id").to_string();

        run_task_cli(
            &["deps".to_string(), "add".to_string(), id.clone(), dep_id.clone()],
            &dir,
        )
        .expect("deps add");

        let blocked = run_task_cli(
            &["move".to_string(), id.clone(), "in_progress".to_string()],
            &dir,
        );
        assert!(blocked.is_err());

        run_task_cli(
            &["move".to_string(), dep_id.clone(), "done".to_string()],
            &dir,
        )
        .expect("finish dep");

        run_task_cli(&["delete".to_string(), dep_id.clone()], &dir).expect("delete dep");

        let shown_after = run_task_cli(&["show".to_string(), id.clone()], &dir).expect("show after");
        assert!(shown_after.contains("depends_on: []") || shown_after.contains("depends_on:\n"));
        let task_after = tasks::find_task(&dir, &id).expect("find ok").expect("exists");
        assert!(!task_after.frontmatter.depends_on.iter().any(|d| d == &dep_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_usage_errors() {
        let dir = temp_tasks_dir();
        assert!(run_task_cli(&[], &dir).is_err());
        assert!(run_task_cli(&["move".to_string()], &dir).is_err());
        assert!(run_task_cli(&["deps".to_string(), "add".to_string()], &dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
