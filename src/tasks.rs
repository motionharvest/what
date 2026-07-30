use std::{
    cmp::Ordering,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};
use rand::Rng;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Backlog,
    Ready,
    InProgress,
    Stopped,
    Done,
}

impl Status {
    pub fn as_header(self) -> &'static str {
        match self {
            Status::Backlog => "backlog",
            Status::Ready => "ready",
            Status::InProgress => "in progress",
            Status::Stopped => "stopped",
            Status::Done => "done",
        }
    }

    pub fn ordered() -> [Status; 5] {
        [
            Status::Backlog,
            Status::Ready,
            Status::InProgress,
            Status::Stopped,
            Status::Done,
        ]
    }

    pub fn tab_index(self) -> usize {
        Self::ordered()
            .iter()
            .position(|status| *status == self)
            .expect("status must exist in ordered list")
    }
}

pub const DEFAULT_LIST_NAME: &str = "Inbox";
pub const WHAT_DIR: &str = ".what";
pub const LIST_REGISTRY_FILE: &str = ".lists";
pub const WHAT_HELP_FILE: &str = "HELP.md";
pub const DEFAULT_LIST_REGISTRY: &str = "default Inbox\n";

pub fn list_registry_path(what_dir: &Path) -> PathBuf {
    what_dir.join(LIST_REGISTRY_FILE)
}

pub fn what_help_path(what_dir: &Path) -> PathBuf {
    what_dir.join(WHAT_HELP_FILE)
}

pub fn ensure_what_dir(tasks_dir: &Path) -> Result<()> {
    fs::create_dir_all(tasks_dir)?;
    let lists_path = list_registry_path(tasks_dir);
    if !lists_path.exists() {
        fs::write(&lists_path, DEFAULT_LIST_REGISTRY)?;
    }
    Ok(())
}

pub fn ensure_what_help(tasks_dir: &Path, help: &str) -> Result<()> {
    ensure_what_dir(tasks_dir)?;
    let path = what_help_path(tasks_dir);
    if path.exists() {
        return Ok(());
    }
    let content = format!(
        "# what — CLI reference\n\n\
         Commands and flags for the task board CLI. Run `what help` for the live version.\n\n\
         ---\n\n\
         {help}"
    );
    fs::write(&path, content).with_context(|| format!("Failed writing {}", path.display()))?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub slug: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFrontmatter {
    pub id: String,
    pub title: String,
    pub status: Status,
    #[serde(default)]
    pub list: String,
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "is_default_sort_order")]
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
    pub needs_attention: bool,
    pub attention_reason: String,
    pub attention_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskComment {
    pub created_at: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct CreateTaskOptions<'a> {
    pub title: &'a str,
    pub status: Status,
    pub list: &'a str,
    pub depends_on: Vec<String>,
    pub body: &'a str,
    pub labels: Vec<String>,
    pub parent: Option<String>,
}

/// How an update should touch the `parent` field. Distinguishes "leave it
/// alone" (`None` on the options struct) from "set it" and "unset it", which a
/// bare `Option<String>` cannot express.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParentUpdate {
    Set(String),
    Clear,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateTaskOptions {
    pub body: Option<String>,
    pub append_body: Option<String>,
    pub status: Option<Status>,
    pub list: Option<String>,
    pub add_labels: Vec<String>,
    pub parent: Option<ParentUpdate>,
}

#[derive(Debug, Clone, Default)]
pub struct ListTaskFilters<'a> {
    pub status: Option<Status>,
    pub list: Option<&'a str>,
    pub label: Option<&'a str>,
}

#[derive(Debug, Clone, Default)]
pub struct ReadyTaskFilters<'a> {
    pub list: Option<&'a str>,
    pub label: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDocument {
    pub frontmatter: TaskFrontmatter,
    pub body: String,
}

impl TaskDocument {
    pub fn validate(&self) -> Result<()> {
        validate_task_id(&self.frontmatter.id)?;
        if self.frontmatter.title.trim().is_empty() {
            bail!("Task title cannot be empty");
        }
        if self.frontmatter.created_at.trim().is_empty() {
            bail!("created_at cannot be empty");
        }
        if self.frontmatter.updated_at.trim().is_empty() {
            bail!("updated_at cannot be empty");
        }
        for dep in &self.frontmatter.depends_on {
            validate_task_id(dep)?;
        }
        for dep in &self.frontmatter.attention_from {
            validate_task_id(dep)?;
        }
        if let Some(parent) = &self.frontmatter.parent {
            validate_task_id(parent)?;
        }
        Ok(())
    }
}

pub fn parse_list_registry(input: &str) -> Result<Vec<ListEntry>> {
    let mut entries = Vec::new();
    for (line_no, line) in input.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(slug) = parts.next() else {
            continue;
        };
        let display_name = parts.collect::<Vec<_>>().join(" ");
        if display_name.is_empty() {
            bail!(
                "Invalid list registry line {}: expected `slug display_name`",
                line_no + 1
            );
        }
        entries.push(ListEntry {
            slug: slug.to_string(),
            display_name,
        });
    }

    if entries.is_empty() {
        bail!("List registry must contain at least one list");
    }

    Ok(entries)
}

pub fn load_list_registry(path: &Path) -> Result<Vec<ListEntry>> {
    if let Some(tasks_dir) = path.parent() {
        if !tasks_dir.as_os_str().is_empty() {
            ensure_what_dir(tasks_dir)?;
        }
    } else if !path.exists() {
        fs::write(path, DEFAULT_LIST_REGISTRY)?;
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed reading list registry {}", path.display()))?;
    parse_list_registry(&content)
}

pub fn validate_list_name(registry: &[ListEntry], name: &str) -> bool {
    registry.iter().any(|entry| entry.display_name == name)
}

pub fn find_list_entry<'a>(registry: &'a [ListEntry], key: &str) -> Option<&'a ListEntry> {
    registry
        .iter()
        .find(|entry| entry.slug == key || entry.display_name == key)
}

pub fn slugify_list_name(display_name: &str) -> String {
    let mut slug = String::new();
    let mut last_hyphen = false;
    for ch in display_name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_hyphen = false;
        } else if !last_hyphen && !slug.is_empty() {
            slug.push('-');
            last_hyphen = true;
        }
    }
    slug.trim_matches('-').to_string()
}

fn validate_list_slug(slug: &str) -> Result<()> {
    if slug.is_empty() {
        bail!("List slug cannot be empty");
    }
    if !slug
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        bail!(
            "Invalid list slug `{slug}`: use lowercase letters, numbers, hyphens, or underscores"
        );
    }
    Ok(())
}

pub fn save_list_registry(path: &Path, entries: &[ListEntry]) -> Result<()> {
    if entries.is_empty() {
        bail!("List registry must contain at least one list");
    }
    let mut content = String::new();
    for entry in entries {
        validate_list_slug(&entry.slug)?;
        if entry.display_name.trim().is_empty() {
            bail!("List display name cannot be empty");
        }
        content.push_str(&format!("{} {}\n", entry.slug, entry.display_name));
    }
    fs::write(path, content).with_context(|| format!("Failed writing list registry {}", path.display()))?;
    Ok(())
}

pub fn count_tasks_in_list(tasks: &[TaskDocument], display_name: &str) -> usize {
    tasks
        .iter()
        .filter(|task| task.frontmatter.list == display_name)
        .count()
}

pub fn add_list(
    tasks_dir: &Path,
    slug: Option<&str>,
    display_name: &str,
) -> Result<ListEntry> {
    let display_name = display_name.trim();
    if display_name.is_empty() {
        bail!("List display name cannot be empty");
    }

    let registry_path = list_registry_path(tasks_dir);
    let mut registry = load_list_registry(&registry_path)?;
    if registry.iter().any(|entry| entry.display_name == display_name) {
        bail!("List `{display_name}` already exists");
    }

    let slug = match slug {
        Some(slug) => {
            let slug = slug.trim();
            validate_list_slug(slug)?;
            if registry.iter().any(|entry| entry.slug == slug) {
                bail!("List slug `{slug}` already exists");
            }
            slug.to_string()
        }
        None => {
            let base = slugify_list_name(display_name);
            if base.is_empty() {
                bail!("Could not derive a slug from list name `{display_name}`");
            }
            validate_list_slug(&base)?;
            let mut candidate = base.clone();
            let mut suffix = 2;
            while registry.iter().any(|entry| entry.slug == candidate) {
                candidate = format!("{base}-{suffix}");
                suffix += 1;
            }
            candidate
        }
    };

    let entry = ListEntry {
        slug,
        display_name: display_name.to_string(),
    };
    registry.push(entry.clone());
    save_list_registry(&registry_path, &registry)?;
    Ok(entry)
}

pub fn rename_list(tasks_dir: &Path, key: &str, new_display_name: &str) -> Result<ListEntry> {
    let new_display_name = new_display_name.trim();
    if new_display_name.is_empty() {
        bail!("List display name cannot be empty");
    }

    let registry_path = list_registry_path(tasks_dir);
    let mut registry = load_list_registry(&registry_path)?;
    let old_name = find_list_entry(&registry, key)
        .ok_or_else(|| anyhow!("List `{key}` not found"))?
        .display_name
        .clone();

    if old_name == new_display_name {
        return Ok(find_list_entry(&registry, key).expect("entry exists").clone());
    }
    if registry
        .iter()
        .any(|entry| entry.display_name == new_display_name)
    {
        bail!("List `{new_display_name}` already exists");
    }

    let mut updated_entry = None;
    for entry in &mut registry {
        if entry.slug == key || entry.display_name == key {
            entry.display_name = new_display_name.to_string();
            updated_entry = Some(entry.clone());
            break;
        }
    }

    for mut task in load_tasks(tasks_dir)? {
        if task.frontmatter.list == old_name {
            task.frontmatter.list = new_display_name.to_string();
            task.frontmatter.updated_at = timestamp_string();
            save_task(tasks_dir, &task)?;
        }
    }

    save_list_registry(&registry_path, &registry)?;

    Ok(updated_entry.expect("entry updated"))
}

pub fn remove_list(
    tasks_dir: &Path,
    key: &str,
    reassign_to: Option<&str>,
) -> Result<ListEntry> {
    let registry_path = list_registry_path(tasks_dir);
    let mut registry = load_list_registry(&registry_path)?;
    let entry = find_list_entry(&registry, key)
        .ok_or_else(|| anyhow!("List `{key}` not found"))?
        .clone();

    if entry.slug == "default" {
        bail!("Cannot remove the default Inbox list");
    }
    if registry.len() == 1 {
        bail!("Cannot remove the last list");
    }

    let tasks = load_tasks(tasks_dir)?;
    let task_count = count_tasks_in_list(&tasks, &entry.display_name);
    let target_name = match reassign_to {
        Some(name) => {
            let resolved = resolve_list_key(&registry, name)?;
            if resolved == entry.display_name {
                bail!("Reassign target must be a different list");
            }
            resolved
        }
        None if task_count > 0 => {
            bail!(
                "List `{}` has {task_count} task(s). Reassign them with `--reassign Inbox` or move tasks first",
                entry.display_name
            );
        }
        None => DEFAULT_LIST_NAME.to_string(),
    };

    if task_count > 0 {
        for mut task in tasks {
            if task.frontmatter.list == entry.display_name {
                task.frontmatter.list = target_name.clone();
                task.frontmatter.updated_at = timestamp_string();
                save_task(tasks_dir, &task)?;
            }
        }
    }

    registry.retain(|item| item.slug != entry.slug);
    save_list_registry(&registry_path, &registry)?;
    Ok(entry)
}

/// Resolve a caller-supplied list reference to its display name, accepting
/// either the slug or the display name. An empty reference means "no list
/// given" and falls back to the default; anything else that matches nothing is
/// an error rather than a silent fallback, so a mistyped `--list` cannot
/// quietly drop a task into the Inbox.
pub fn resolve_list_key(registry: &[ListEntry], name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(DEFAULT_LIST_NAME.to_string());
    }
    find_list_entry(registry, name)
        .map(|entry| entry.display_name.clone())
        .ok_or_else(|| {
            anyhow!("List `{name}` not found. Run `what lists` to see available lists")
        })
}

pub fn normalize_task_lists(
    tasks: &mut [TaskDocument],
    registry: &[ListEntry],
) -> Vec<String> {
    let mut warnings = Vec::new();
    for task in tasks.iter_mut() {
        let raw = task.frontmatter.list.trim();
        if raw.is_empty() {
            task.frontmatter.list = DEFAULT_LIST_NAME.to_string();
            warnings.push(format!(
                "Task {} missing list; assigned to {DEFAULT_LIST_NAME}",
                task.frontmatter.id
            ));
        } else if !validate_list_name(registry, raw) {
            warnings.push(format!(
                "Task {} has unknown list `{raw}`; assigned to {DEFAULT_LIST_NAME}",
                task.frontmatter.id
            ));
            task.frontmatter.list = DEFAULT_LIST_NAME.to_string();
        }
    }
    warnings
}

/// Gap left between adjacent tasks in a column, so a single task can be
/// renumbered without rewriting its peers.
const SORT_ORDER_STEP: i64 = 1000;

fn is_default_sort_order(order: &i64) -> bool {
    *order == 0
}

fn task_column_cmp(a: &TaskDocument, b: &TaskDocument) -> Ordering {
    a.frontmatter
        .sort_order
        .cmp(&b.frontmatter.sort_order)
        .then_with(|| a.frontmatter.created_at.cmp(&b.frontmatter.created_at))
        .then_with(|| a.frontmatter.id.cmp(&b.frontmatter.id))
}

/// Sort order that places a new task at the end of its column.
///
/// `created_at` is second-granularity, so tasks created in the same second would
/// otherwise tie and fall through to the random-hex id tie-break in
/// [`task_column_cmp`], giving arbitrary order. Spacing by `SORT_ORDER_STEP`
/// matches the ranks assigned by [`reorder_task_in_column`].
fn next_sort_order_in_column(tasks_dir: &Path, list: &str, status: Status) -> Result<i64> {
    let tasks = load_tasks(tasks_dir)?;
    let max = tasks
        .iter()
        .filter(|task| task.frontmatter.list == list && task.frontmatter.status == status)
        .map(|task| task.frontmatter.sort_order)
        .max();
    Ok(match max {
        Some(order) => order.saturating_add(SORT_ORDER_STEP),
        None => 0,
    })
}

pub fn tasks_for_list_and_status<'a>(
    tasks: &'a [TaskDocument],
    list_name: &str,
    status: Status,
) -> Vec<&'a TaskDocument> {
    let mut out: Vec<_> = tasks
        .iter()
        .filter(|task| task.frontmatter.list == list_name && task.frontmatter.status == status)
        .collect();
    out.sort_by(|a, b| task_column_cmp(a, b));
    out
}

pub fn validate_task_id(id: &str) -> Result<()> {
    let is_valid = id.len() == 6 && id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    if is_valid {
        Ok(())
    } else {
        Err(anyhow!("Invalid task id `{id}`: expected 6-character lowercase hex"))
    }
}

pub fn parse_task_markdown(input: &str) -> Result<TaskDocument> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with("---\n") {
        bail!("Task file must start with frontmatter delimiter `---`");
    }

    let end = trimmed
        .find("\n---\n")
        .ok_or_else(|| anyhow!("Task frontmatter is missing closing delimiter `---`"))?;

    let frontmatter_src = &trimmed[4..end];
    let body = trimmed[(end + 5)..].to_string();

    let frontmatter: TaskFrontmatter = serde_yaml::from_str(frontmatter_src)?;
    let doc = TaskDocument { frontmatter, body };
    doc.validate()?;
    Ok(doc)
}

pub fn serialize_task_markdown(task: &TaskDocument) -> Result<String> {
    task.validate()?;
    let yaml = serde_yaml::to_string(&task.frontmatter)?;
    Ok(format!("---\n{yaml}---\n{}", task.body))
}

pub fn load_tasks(tasks_dir: &Path) -> Result<Vec<TaskDocument>> {
    let (tasks, _, _) = load_tasks_with_registry(tasks_dir, &list_registry_path(tasks_dir))?;
    Ok(tasks)
}

pub fn load_tasks_with_registry(
    tasks_dir: &Path,
    registry_path: &Path,
) -> Result<(Vec<TaskDocument>, Vec<ListEntry>, Vec<String>)> {
    let registry = load_list_registry(registry_path)?;
    if !tasks_dir.exists() {
        return Ok((Vec::new(), registry, Vec::new()));
    }

    let mut tasks = Vec::new();
    for entry in fs::read_dir(tasks_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_task_markdown_file(&path) {
            continue;
        }

        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed reading task file {}", path.display()))?;
        let task = parse_task_markdown(&content)
            .with_context(|| format!("Failed parsing task file {}", path.display()))?;
        tasks.push(task);
    }

    tasks.sort_by(|a, b| a.frontmatter.created_at.cmp(&b.frontmatter.created_at));
    let warnings = normalize_task_lists(&mut tasks, &registry);
    Ok((tasks, registry, warnings))
}

#[cfg(test)]
fn create_task(tasks_dir: &Path, title: &str) -> Result<TaskDocument> {
    create_task_with_fields(
        tasks_dir,
        title,
        Status::Backlog,
        DEFAULT_LIST_NAME,
        Vec::new(),
        "",
    )
}

pub fn create_task_with_fields(
    tasks_dir: &Path,
    title: &str,
    status: Status,
    list: &str,
    depends_on: Vec<String>,
    body: &str,
) -> Result<TaskDocument> {
    create_task_full(
        tasks_dir,
        CreateTaskOptions {
            title,
            status,
            list,
            depends_on,
            body,
            labels: Vec::new(),
            parent: None,
        },
    )
}

#[cfg(test)]
fn create_task_with_fields_registry(
    tasks_dir: &Path,
    registry_path: &Path,
    title: &str,
    status: Status,
    list: &str,
    depends_on: Vec<String>,
    body: &str,
) -> Result<TaskDocument> {
    create_task_full_registry(
        tasks_dir,
        registry_path,
        CreateTaskOptions {
            title,
            status,
            list,
            depends_on,
            body,
            labels: Vec::new(),
            parent: None,
        },
    )
}

pub fn create_task_full(tasks_dir: &Path, options: CreateTaskOptions<'_>) -> Result<TaskDocument> {
    create_task_full_registry(tasks_dir, &list_registry_path(tasks_dir), options)
}

pub fn create_task_full_registry(
    tasks_dir: &Path,
    registry_path: &Path,
    options: CreateTaskOptions<'_>,
) -> Result<TaskDocument> {
    let title = options.title.trim();
    if title.is_empty() {
        bail!("Task title cannot be empty");
    }

    fs::create_dir_all(tasks_dir)?;

    let registry = load_list_registry(registry_path)?;
    let list = resolve_list_key(&registry, options.list)?;

    for dep in &options.depends_on {
        validate_task_id(dep)?;
        let dep_task = find_task(tasks_dir, dep)?.ok_or_else(|| anyhow!("Dependency `{dep}` not found"))?;
        if dep_task.frontmatter.list != list {
            bail!("Dependencies must be within the same list");
        }
    }

    if let Some(parent) = &options.parent {
        validate_task_id(parent)?;
        find_task(tasks_dir, parent)?
            .ok_or_else(|| anyhow!("Parent task `{parent}` not found"))?;
    }

    if let Some(mut existing) = find_task_by_list_title(tasks_dir, &list, title)? {
        merge_retry_fields(tasks_dir, &list, &mut existing, &options)?;
        save_task(tasks_dir, &existing)?;
        return Ok(existing);
    }

    let mut labels = options.labels;
    labels.sort();
    labels.dedup();

    let body = body_with_parent_section(options.body, options.parent.as_deref());

    let now = timestamp_string();
    let sort_order = next_sort_order_in_column(tasks_dir, &list, options.status)?;
    let mut rng = rand::thread_rng();
    for _ in 0..100 {
        let id = format!("{:06x}", rng.gen_range(0..=0xFFFFFFu32));
        let task = TaskDocument {
            frontmatter: TaskFrontmatter {
                id: id.clone(),
                title: title.to_string(),
                status: options.status,
                list: list.clone(),
                depends_on: options.depends_on.clone(),
                parent: options.parent.clone(),
                labels: labels.clone(),
                created_at: now.clone(),
                updated_at: now.clone(),
                done_at: (options.status == Status::Done).then_some(now.clone()),
                needs_attention: false,
                attention_reason: String::new(),
                attention_from: Vec::new(),
                sort_order,
            },
            body: body.clone(),
        };

        match save_task_exclusive(tasks_dir, &task) {
            Ok(()) => return Ok(task),
            Err(err) if err.downcast_ref::<TaskIdCollision>().is_some() => continue,
            Err(err) => return Err(err),
        }
    }

    bail!("Failed to generate unique task id after multiple attempts")
}

pub fn find_task_by_list_title(
    tasks_dir: &Path,
    list: &str,
    title: &str,
) -> Result<Option<TaskDocument>> {
    let title = title.trim();
    let mut matches: Vec<TaskDocument> = load_tasks(tasks_dir)?
        .into_iter()
        .filter(|task| task.frontmatter.list == list && task.frontmatter.title.trim() == title)
        .collect();
    matches.sort_by(|a, b| a.frontmatter.id.cmp(&b.frontmatter.id));
    Ok(matches.into_iter().next())
}

fn merge_retry_fields(
    tasks_dir: &Path,
    list: &str,
    task: &mut TaskDocument,
    options: &CreateTaskOptions<'_>,
) -> Result<()> {
    let mut changed = false;

    for dep in &options.depends_on {
        if task.frontmatter.depends_on.iter().any(|existing| existing == dep) {
            continue;
        }
        validate_task_id(dep)?;
        let dep_task = find_task(tasks_dir, dep)?.ok_or_else(|| anyhow!("Dependency `{dep}` not found"))?;
        if dep_task.frontmatter.list != list {
            bail!("Dependencies must be within the same list");
        }
        task.frontmatter.depends_on.push(dep.clone());
        changed = true;
    }

    for label in &options.labels {
        if task.frontmatter.labels.iter().any(|existing| existing == label) {
            continue;
        }
        task.frontmatter.labels.push(label.clone());
        changed = true;
    }
    task.frontmatter.labels.sort();
    task.frontmatter.labels.dedup();

    if task.frontmatter.parent.is_none() {
        if let Some(parent) = &options.parent {
            validate_task_id(parent)?;
            find_task(tasks_dir, parent)?
                .ok_or_else(|| anyhow!("Parent task `{parent}` not found"))?;
            task.frontmatter.parent = Some(parent.clone());
            changed = true;
        }
    }

    if task.body.trim().is_empty() {
        let body = body_with_parent_section(options.body, options.parent.as_deref());
        if !body.trim().is_empty() {
            task.body = body;
            changed = true;
        }
    }

    if changed {
        task.frontmatter.updated_at = timestamp_string();
    }

    Ok(())
}

#[derive(Debug)]
struct TaskIdCollision;

impl std::fmt::Display for TaskIdCollision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("task id collision")
    }
}

impl std::error::Error for TaskIdCollision {}

fn body_with_parent_section(body: &str, parent: Option<&str>) -> String {
    let Some(parent) = parent else {
        return body.to_string();
    };
    if body.contains("## Parent") {
        return body.to_string();
    }
    if body.trim().is_empty() {
        format!("## Parent\n\n- {parent}\n")
    } else {
        format!("## Parent\n\n- {parent}\n\n{}", body.trim_start())
    }
}

pub fn find_task(tasks_dir: &Path, id: &str) -> Result<Option<TaskDocument>> {
    let id = resolve_task_id(id)?;
    validate_task_id(&id)?;
    let path = task_path(tasks_dir, &id);
    if !path.exists() {
        return Ok(None);
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed reading task file {}", path.display()))?;
    let task = parse_task_markdown(&content)
        .with_context(|| format!("Failed parsing task file {}", path.display()))?;
    Ok(Some(task))
}

pub fn resolve_task_id(input: &str) -> Result<String> {
    let input = input.trim();
    if input.is_empty() {
        bail!("Task id cannot be empty");
    }

    if let Some(file_name) = Path::new(input).file_name().and_then(|s| s.to_str()) {
        if let Some(stem) = file_name.strip_suffix(".md") {
            if stem.len() == 6 && stem.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
                return Ok(stem.to_string());
            }
        }
    }

    Ok(input.to_string())
}

pub fn parse_status(input: &str) -> Result<Status> {
    match input {
        "backlog" => Ok(Status::Backlog),
        "ready" => Ok(Status::Ready),
        "in_progress" | "in-progress" | "inprogress" => Ok(Status::InProgress),
        "stopped" => Ok(Status::Stopped),
        "done" => Ok(Status::Done),
        _ => bail!("Invalid status `{input}`. Use backlog|ready|in_progress|stopped|done"),
    }
}

pub fn filter_tasks<'a>(
    tasks: &'a [TaskDocument],
    filters: &ListTaskFilters<'_>,
) -> Vec<&'a TaskDocument> {
    tasks
        .iter()
        .filter(|task| {
            filters
                .status
                .is_none_or(|status| task.frontmatter.status == status)
                && filters
                    .list
                    .is_none_or(|list| task.frontmatter.list == list)
                && filters.label.is_none_or(|label| task.frontmatter.labels.iter().any(|l| l == label))
        })
        .collect()
}

pub fn dependencies_met(task: &TaskDocument, all: &[TaskDocument]) -> bool {
    task.frontmatter.depends_on.iter().all(|dep| {
        all.iter()
            .find(|t| t.frontmatter.id == *dep)
            .is_some_and(|dep_task| dep_task.frontmatter.status == Status::Done)
    })
}

pub fn ready_tasks<'a>(
    tasks: &'a [TaskDocument],
    filters: &ReadyTaskFilters<'_>,
) -> Vec<&'a TaskDocument> {
    tasks
        .iter()
        .filter(|task| {
            task.frontmatter.status == Status::Ready
                && dependencies_met(task, tasks)
                && filters
                    .list
                    .is_none_or(|list| task.frontmatter.list == list)
                && filters
                    .label
                    .is_none_or(|label| task.frontmatter.labels.iter().any(|l| l == label))
        })
        .collect()
}

pub fn children_tasks<'a>(tasks: &'a [TaskDocument], parent_id: &str) -> Vec<&'a TaskDocument> {
    tasks
        .iter()
        .filter(|task| task.frontmatter.parent.as_deref() == Some(parent_id))
        .collect()
}

pub fn all_labels(tasks: &[TaskDocument]) -> Vec<String> {
    let mut labels: Vec<String> = tasks
        .iter()
        .flat_map(|task| task.frontmatter.labels.iter().cloned())
        .collect();
    labels.sort();
    labels.dedup();
    labels
}

pub fn add_label(tasks_dir: &Path, id: &str, label: &str) -> Result<()> {
    let label = label.trim();
    if label.is_empty() {
        bail!("Label cannot be empty");
    }

    let mut task = find_task(tasks_dir, id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    if !task.frontmatter.labels.iter().any(|l| l == label) {
        task.frontmatter.labels.push(label.to_string());
        task.frontmatter.labels.sort();
        task.frontmatter.labels.dedup();
        task.frontmatter.updated_at = timestamp_string();
        save_task(tasks_dir, &task)?;
    }
    Ok(())
}

pub fn remove_label(tasks_dir: &Path, id: &str, label: &str) -> Result<()> {
    let mut task = find_task(tasks_dir, id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    let before = task.frontmatter.labels.len();
    task.frontmatter.labels.retain(|l| l != label);
    if task.frontmatter.labels.len() != before {
        task.frontmatter.updated_at = timestamp_string();
        save_task(tasks_dir, &task)?;
    }
    Ok(())
}

pub fn update_task(tasks_dir: &Path, id: &str, options: UpdateTaskOptions) -> Result<TaskDocument> {
    let mut task = find_task(tasks_dir, id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    let registry = load_list_registry(&list_registry_path(tasks_dir))?;

    if let Some(body) = options.body {
        task.body = body;
    }
    if let Some(append) = options.append_body {
        if !task.body.is_empty() && !task.body.ends_with('\n') {
            task.body.push('\n');
        }
        task.body.push_str(&append);
    }
    if let Some(status) = options.status {
        task.frontmatter.status = status;
        if status == Status::Done {
            task.frontmatter.done_at = Some(timestamp_string());
        }
    }
    if let Some(list) = options.list {
        task.frontmatter.list = resolve_list_key(&registry, &list)?;
    }
    match options.parent {
        Some(ParentUpdate::Set(parent)) => {
            let parent = resolve_task_id(&parent)?;
            validate_task_id(&parent)?;
            if parent == task.frontmatter.id {
                bail!("Task `{}` cannot be its own parent", task.frontmatter.id);
            }
            find_task(tasks_dir, &parent)?
                .ok_or_else(|| anyhow!("Parent task `{parent}` not found"))?;
            task.frontmatter.parent = Some(parent);
        }
        Some(ParentUpdate::Clear) => {
            task.frontmatter.parent = None;
        }
        None => {}
    }
    for label in options.add_labels {
        let label = label.trim();
        if label.is_empty() {
            continue;
        }
        if !task.frontmatter.labels.iter().any(|l| l == label) {
            task.frontmatter.labels.push(label.to_string());
        }
    }
    task.frontmatter.labels.sort();
    task.frontmatter.labels.dedup();
    task.frontmatter.updated_at = timestamp_string();
    save_task(tasks_dir, &task)?;
    Ok(task)
}

pub fn claim_task(tasks_dir: &Path, id: &str) -> Result<()> {
    move_task(tasks_dir, id, Status::InProgress)
}

fn comments_path(tasks_dir: &Path, id: &str) -> PathBuf {
    tasks_dir.join(format!("{id}.comments.jsonl"))
}

pub fn add_comment(tasks_dir: &Path, id: &str, text: &str) -> Result<TaskComment> {
    validate_task_id(&resolve_task_id(id)?)?;
    find_task(tasks_dir, id)?
        .ok_or_else(|| anyhow!("Task `{id}` not found"))?;

    let text = text.trim();
    if text.is_empty() {
        bail!("Comment text cannot be empty");
    }

    fs::create_dir_all(tasks_dir)?;
    let comment = TaskComment {
        created_at: timestamp_string(),
        text: text.to_string(),
    };
    let line = serde_json::to_string(&comment)?;
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(comments_path(tasks_dir, &resolve_task_id(id)?))?;
    writeln!(file, "{line}")?;
    Ok(comment)
}

pub fn list_comments(tasks_dir: &Path, id: &str) -> Result<Vec<TaskComment>> {
    let id = resolve_task_id(id)?;
    validate_task_id(&id)?;
    let path = comments_path(tasks_dir, &id);
    if !path.exists() {
        return Ok(Vec::new());
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed reading comments file {}", path.display()))?;
    let mut comments = Vec::new();
    for (line_no, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let comment: TaskComment = serde_json::from_str(line).with_context(|| {
            format!("Failed parsing comment on line {} in {}", line_no + 1, path.display())
        })?;
        comments.push(comment);
    }
    Ok(comments)
}

pub fn save_task(tasks_dir: &Path, task: &TaskDocument) -> Result<()> {
    task.validate()?;
    fs::create_dir_all(tasks_dir)?;
    let path = task_path(tasks_dir, &task.frontmatter.id);
    let serialized = serialize_task_markdown(task)?;
    fs::write(path, serialized)?;
    Ok(())
}

fn save_task_exclusive(tasks_dir: &Path, task: &TaskDocument) -> Result<()> {
    task.validate()?;
    fs::create_dir_all(tasks_dir)?;
    let path = task_path(tasks_dir, &task.frontmatter.id);
    let serialized = serialize_task_markdown(task)?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(serialized.as_bytes())?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(TaskIdCollision.into())
        }
        Err(err) => Err(err.into()),
    }
}

pub fn add_dependency(tasks_dir: &Path, id: &str, dep_id: &str) -> Result<()> {
    let id = resolve_task_id(id)?;
    let dep_id = resolve_task_id(dep_id)?;
    if id == dep_id {
        bail!("Task cannot depend on itself");
    }

    let mut task = find_task(tasks_dir, &id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    let dep_task =
        find_task(tasks_dir, &dep_id)?.ok_or_else(|| anyhow!("Dependency `{dep_id}` not found"))?;

    if task.frontmatter.list != dep_task.frontmatter.list {
        bail!("Dependencies must be within the same list");
    }

    if task.frontmatter.depends_on.iter().any(|d| d == &dep_id) {
        return Ok(());
    }

    if would_create_cycle(tasks_dir, &id, &dep_id)? {
        bail!("Adding dependency `{dep_id}` -> `{id}` creates a cycle");
    }

    task.frontmatter.depends_on.push(dep_id);
    task.frontmatter.updated_at = timestamp_string();
    save_task(tasks_dir, &task)
}

pub fn remove_dependency(tasks_dir: &Path, id: &str, dep_id: &str) -> Result<()> {
    let id = resolve_task_id(id)?;
    let dep_id = resolve_task_id(dep_id)?;

    let mut task = find_task(tasks_dir, &id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    let before = task.frontmatter.depends_on.len();
    task.frontmatter.depends_on.retain(|d| d != &dep_id);
    if task.frontmatter.depends_on.len() != before {
        task.frontmatter.updated_at = timestamp_string();
        save_task(tasks_dir, &task)?;
    }
    Ok(())
}

pub fn move_task(tasks_dir: &Path, id: &str, status: Status) -> Result<()> {
    let id = resolve_task_id(id)?;

    let mut task = find_task(tasks_dir, &id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    if status == Status::InProgress {
        let all = load_tasks(tasks_dir)?;
        let mut unmet = Vec::new();
        for dep in &task.frontmatter.depends_on {
            match all.iter().find(|t| t.frontmatter.id == *dep) {
                Some(dep_task) if dep_task.frontmatter.status == Status::Done => {
                    if dep_task.frontmatter.list != task.frontmatter.list {
                        bail!("Dependencies must be within the same list");
                    }
                }
                Some(dep_task) => {
                    if dep_task.frontmatter.list != task.frontmatter.list {
                        bail!("Dependencies must be within the same list");
                    }
                    unmet.push(dep.clone());
                }
                None => unmet.push(dep.clone()),
            }
        }

        if !unmet.is_empty() {
            bail!("Blocked by unmet dependencies: {}", unmet.join(", "));
        }
    }

    task.frontmatter.status = status;
    task.frontmatter.updated_at = timestamp_string();
    if status == Status::Done {
        task.frontmatter.done_at = Some(task.frontmatter.updated_at.clone());
    }
    save_task(tasks_dir, &task)?;

    if status == Status::Done {
        mark_dependents_attention(tasks_dir, &id)?;
    }

    Ok(())
}

pub fn reorder_task_in_column(tasks_dir: &Path, id: &str, up: bool) -> Result<()> {
    let id = resolve_task_id(id)?;
    let mut tasks = load_tasks(tasks_dir)?;
    let idx = tasks
        .iter()
        .position(|task| task.frontmatter.id == id)
        .ok_or_else(|| anyhow!("Task `{id}` not found"))?;

    let list = tasks[idx].frontmatter.list.clone();
    let status = tasks[idx].frontmatter.status;

    let mut peer_indices: Vec<usize> = tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| task.frontmatter.list == list && task.frontmatter.status == status)
        .map(|(peer_idx, _)| peer_idx)
        .collect();
    peer_indices.sort_by(|&a, &b| task_column_cmp(&tasks[a], &tasks[b]));

    let pos = peer_indices
        .iter()
        .position(|&peer_idx| peer_idx == idx)
        .ok_or_else(|| anyhow!("Task `{id}` not found in column"))?;

    let swap_pos = if up {
        pos.checked_sub(1)
    } else if pos + 1 < peer_indices.len() {
        Some(pos + 1)
    } else {
        None
    };
    let Some(swap_pos) = swap_pos else {
        return Ok(());
    };

    let mut ordered_ids: Vec<String> = peer_indices
        .iter()
        .map(|&peer_idx| tasks[peer_idx].frontmatter.id.clone())
        .collect();
    ordered_ids.swap(pos, swap_pos);

    let now = timestamp_string();
    for (rank, peer_id) in ordered_ids.iter().enumerate() {
        let peer_idx = tasks
            .iter()
            .position(|task| &task.frontmatter.id == peer_id)
            .expect("peer task must exist");
        tasks[peer_idx].frontmatter.sort_order = (rank as i64) * SORT_ORDER_STEP;
        tasks[peer_idx].frontmatter.updated_at = now.clone();
        save_task(tasks_dir, &tasks[peer_idx])?;
    }

    Ok(())
}

pub fn acknowledge_attention(tasks_dir: &Path, id: &str) -> Result<bool> {
    let mut task = match find_task(tasks_dir, id)? {
        Some(task) => task,
        None => return Ok(false),
    };

    if !task.frontmatter.needs_attention
        && task.frontmatter.attention_reason.is_empty()
        && task.frontmatter.attention_from.is_empty()
    {
        return Ok(false);
    }

    task.frontmatter.needs_attention = false;
    task.frontmatter.attention_reason.clear();
    task.frontmatter.attention_from.clear();
    task.frontmatter.updated_at = timestamp_string();
    save_task(tasks_dir, &task)?;
    Ok(true)
}

pub fn delete_task(tasks_dir: &Path, id: &str) -> Result<Vec<String>> {
    let id = resolve_task_id(&id)?;
    validate_task_id(&id)?;

    let path = task_path(tasks_dir, &id);
    if !path.exists() {
        bail!("Task `{id}` not found");
    }

    fs::remove_file(&path)?;
    let comments = comments_path(tasks_dir, &id);
    if comments.exists() {
        let _ = fs::remove_file(comments);
    }

    let mut tasks = load_tasks(tasks_dir)?;
    let mut updated_ids = Vec::new();
    for task in &mut tasks {
        let before = task.frontmatter.depends_on.len();
        task.frontmatter.depends_on.retain(|d| d != &id);
        if task.frontmatter.depends_on.len() != before {
            task.frontmatter.updated_at = timestamp_string();
            save_task(tasks_dir, task)?;
            updated_ids.push(task.frontmatter.id.clone());
        }
    }

    Ok(updated_ids)
}

fn mark_dependents_attention(tasks_dir: &Path, dep_id: &str) -> Result<()> {
    let mut tasks = load_tasks(tasks_dir)?;
    for task in &mut tasks {
        if task.frontmatter.depends_on.iter().any(|d| d == dep_id) {
            task.frontmatter.needs_attention = true;
            task.frontmatter.attention_reason = "dependency_completed".to_string();
            if !task.frontmatter.attention_from.iter().any(|d| d == dep_id) {
                task.frontmatter.attention_from.push(dep_id.to_string());
            }
            task.frontmatter.updated_at = timestamp_string();
            save_task(tasks_dir, task)?;
        }
    }
    Ok(())
}

fn task_path(tasks_dir: &Path, id: &str) -> PathBuf {
    tasks_dir.join(format!("{id}.md"))
}

fn is_task_markdown_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("md")
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| {
                stem.len() == 6
                    && stem
                        .chars()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            })
}

fn would_create_cycle(tasks_dir: &Path, task_id: &str, dep_id: &str) -> Result<bool> {
    let all = load_tasks(tasks_dir)?;
    let mut stack = vec![dep_id.to_string()];
    let mut seen = std::collections::HashSet::new();

    while let Some(current) = stack.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        if current == task_id {
            return Ok(true);
        }
        if let Some(task) = all.iter().find(|t| t.frontmatter.id == current) {
            for next in &task.frontmatter.depends_on {
                stack.push(next.clone());
            }
        }
    }

    Ok(false)
}

fn timestamp_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_tasks_dir() -> PathBuf {
        let mut dir = std::env::temp_dir();
        let suffix = format!("what-test-{:06x}", rand::thread_rng().gen_range(0..=0xFFFFFFu32));
        dir.push(suffix);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parses_and_serializes_roundtrip() {
        let input = r#"---
id: a1b2c3
title: "Add task schema"
status: backlog
list: Inbox
depends_on: [d4e5f6]
created_at: 2026-06-11T00:00:00Z
updated_at: 2026-06-11T00:00:00Z
done_at:
needs_attention: false
attention_reason: ""
attention_from: []
---

Body text.
"#;

        let parsed = parse_task_markdown(input).expect("should parse");
        assert_eq!(parsed.frontmatter.id, "a1b2c3");
        assert_eq!(parsed.frontmatter.status, Status::Backlog);

        let rendered = serialize_task_markdown(&parsed).expect("should serialize");
        let reparsed = parse_task_markdown(&rendered).expect("should reparse");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn reorder_task_in_column_moves_task_within_status() {
        let dir = temp_tasks_dir();
        let first =
            create_task_with_fields(&dir, "First", Status::Backlog, DEFAULT_LIST_NAME, Vec::new(), "")
                .expect("create first");
        let second =
            create_task_with_fields(&dir, "Second", Status::Backlog, DEFAULT_LIST_NAME, Vec::new(), "")
                .expect("create second");

        let loaded = load_tasks(&dir).expect("load");
        let initial = tasks_for_list_and_status(&loaded, DEFAULT_LIST_NAME, Status::Backlog);
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].frontmatter.id, first.frontmatter.id);
        assert_eq!(initial[1].frontmatter.id, second.frontmatter.id);

        reorder_task_in_column(&dir, &second.frontmatter.id, true).expect("move second up");
        let reloaded = load_tasks(&dir).expect("reload");
        let reordered = tasks_for_list_and_status(&reloaded, DEFAULT_LIST_NAME, Status::Backlog);
        assert_eq!(reordered[0].frontmatter.id, second.frontmatter.id);
        assert_eq!(reordered[1].frontmatter.id, first.frontmatter.id);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_status() {
        let input = r#"---
id: a1b2c3
title: "Bad status"
status: todo
list: Inbox
depends_on: []
created_at: 2026-06-11T00:00:00Z
updated_at: 2026-06-11T00:00:00Z
done_at:
needs_attention: false
attention_reason: ""
attention_from: []
---
"#;

        assert!(parse_task_markdown(input).is_err());
    }

    #[test]
    fn rejects_invalid_id() {
        let input = r#"---
id: ZZ99aa
title: "Bad id"
status: backlog
list: Inbox
depends_on: []
created_at: 2026-06-11T00:00:00Z
updated_at: 2026-06-11T00:00:00Z
done_at:
needs_attention: false
attention_reason: ""
attention_from: []
---
"#;

        assert!(parse_task_markdown(input).is_err());
    }

    #[test]
    fn add_remove_dependency_and_blocked_move() {
        let dir = temp_tasks_dir();
        let a = create_task(&dir, "A").expect("create a");
        let b = create_task(&dir, "B").expect("create b");

        add_dependency(&dir, &b.frontmatter.id, &a.frontmatter.id).expect("add dep");
        let blocked = move_task(&dir, &b.frontmatter.id, Status::InProgress);
        assert!(blocked.is_err());

        move_task(&dir, &a.frontmatter.id, Status::Done).expect("finish a");
        move_task(&dir, &b.frontmatter.id, Status::InProgress).expect("move b");

        remove_dependency(&dir, &b.frontmatter.id, &a.frontmatter.id).expect("remove dep");
        let b2 = find_task(&dir, &b.frontmatter.id).expect("find ok").expect("exists");
        assert!(b2.frontmatter.depends_on.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn done_dependency_marks_attention_and_ack_clears() {
        let dir = temp_tasks_dir();
        let dep = create_task(&dir, "Dep").expect("create dep");
        let task = create_task(&dir, "Task").expect("create task");

        add_dependency(&dir, &task.frontmatter.id, &dep.frontmatter.id).expect("add dep");
        move_task(&dir, &dep.frontmatter.id, Status::Done).expect("finish dep");

        let updated = find_task(&dir, &task.frontmatter.id).expect("find ok").expect("exists");
        assert!(updated.frontmatter.needs_attention);
        assert_eq!(updated.frontmatter.attention_reason, "dependency_completed");
        assert!(updated
            .frontmatter
            .attention_from
            .iter()
            .any(|id| id == &dep.frontmatter.id));

        assert!(acknowledge_attention(&dir, &task.frontmatter.id).expect("ack ok"));
        let cleared = find_task(&dir, &task.frontmatter.id).expect("find ok").expect("exists");
        assert!(!cleared.frontmatter.needs_attention);
        assert!(cleared.frontmatter.attention_reason.is_empty());
        assert!(cleared.frontmatter.attention_from.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_dependency_references() {
        let dir = temp_tasks_dir();
        let a = create_task(&dir, "A").expect("create a");
        let b = create_task(&dir, "B").expect("create b");

        add_dependency(&dir, &b.frontmatter.id, &a.frontmatter.id).expect("add dep");
        let updated = delete_task(&dir, &a.frontmatter.id).expect("delete a");
        assert!(updated.contains(&b.frontmatter.id));

        let b2 = find_task(&dir, &b.frontmatter.id).expect("find ok").expect("exists");
        assert!(b2.frontmatter.depends_on.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    fn temp_registry_path(tasks_dir: &Path) -> PathBuf {
        list_registry_path(tasks_dir)
    }

    fn write_registry(tasks_dir: &Path, content: &str) {
        fs::write(temp_registry_path(tasks_dir), content).expect("write registry");
    }

    #[test]
    fn parse_list_registry_reads_slug_and_display_name() {
        let entries = parse_list_registry("default Inbox\nwork Work\n").expect("parse");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].slug, "default");
        assert_eq!(entries[0].display_name, "Inbox");
        assert_eq!(entries[1].display_name, "Work");
    }

    #[test]
    fn ensure_what_help_writes_scaffold_once() {
        let dir = temp_tasks_dir();
        ensure_what_help(&dir, "what add <title>").expect("scaffold");

        let lists = fs::read_to_string(list_registry_path(&dir)).expect("read lists");
        assert_eq!(lists, DEFAULT_LIST_REGISTRY);

        let help_path = what_help_path(&dir);
        let help = fs::read_to_string(&help_path).expect("read help");
        assert!(help.contains("what add <title>"));
        assert!(help.contains("CLI reference"));

        fs::write(&help_path, "custom help").expect("overwrite help");
        ensure_what_help(&dir, "other help").expect("scaffold again");
        assert_eq!(fs::read_to_string(&help_path).expect("read help"), "custom help");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_list_assigns_inbox_on_load() {
        let dir = temp_tasks_dir();
        let tasks_dir = dir.join("tasks");
        fs::create_dir_all(&tasks_dir).expect("mkdir");
        write_registry(&tasks_dir, "default Inbox\n");

        fs::write(
            tasks_dir.join("abcdef.md"),
            r#"---
id: abcdef
title: Legacy
status: backlog
depends_on: []
created_at: unix:1
updated_at: unix:1
needs_attention: false
attention_reason: ""
attention_from: []
---
"#,
        )
        .expect("write legacy task");

        let (tasks, _, warnings) =
            load_tasks_with_registry(&tasks_dir, &temp_registry_path(&tasks_dir)).expect("load");
        assert_eq!(tasks.len(), 1);
        assert!(warnings.iter().any(|w| w.contains("missing list")));
        assert_eq!(tasks[0].frontmatter.list, DEFAULT_LIST_NAME);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_task_full_sets_labels_parent_and_body() {
        let dir = temp_tasks_dir();
        let parent = create_task(&dir, "Parent").expect("parent");
        let child = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Child",
                status: Status::Ready,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "## What to build\n\nDo the thing\n",
                labels: vec!["ready-for-agent".to_string()],
                parent: Some(parent.frontmatter.id.clone()),
            },
        )
        .expect("child");
        assert_eq!(child.frontmatter.parent.as_deref(), Some(parent.frontmatter.id.as_str()));
        assert!(child.frontmatter.labels.contains(&"ready-for-agent".to_string()));
        assert!(child.body.contains("## Parent"));
        assert!(child.body.contains("## What to build"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ready_tasks_respect_dependencies_and_labels() {
        let dir = temp_tasks_dir();
        let dep = create_task_with_fields(&dir, "Dep", Status::Ready, DEFAULT_LIST_NAME, Vec::new(), "")
            .expect("dep");
        let blocked = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Blocked",
                status: Status::Ready,
                list: DEFAULT_LIST_NAME,
                depends_on: vec![dep.frontmatter.id.clone()],
                body: "",
                labels: vec!["ready-for-agent".to_string()],
                parent: None,
            },
        )
        .expect("blocked");
        let free = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Free",
                status: Status::Ready,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "",
                labels: vec!["ready-for-agent".to_string()],
                parent: None,
            },
        )
        .expect("free");
        let _blocked = blocked;

        let all = load_tasks(&dir).expect("load");
        let ready = ready_tasks(
            &all,
            &ReadyTaskFilters {
                list: None,
                label: Some("ready-for-agent"),
            },
        );
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].frontmatter.id, free.frontmatter.id);

        move_task(&dir, &dep.frontmatter.id, Status::Done).expect("finish dep");
        let all = load_tasks(&dir).expect("reload");
        let ready = ready_tasks(
            &all,
            &ReadyTaskFilters {
                list: None,
                label: Some("ready-for-agent"),
            },
        );
        assert_eq!(ready.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn comments_and_children_roundtrip() {
        let dir = temp_tasks_dir();
        let parent = create_task(&dir, "Parent").expect("parent");
        let child = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Child",
                status: Status::Backlog,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "",
                labels: Vec::new(),
                parent: Some(parent.frontmatter.id.clone()),
            },
        )
        .expect("child");
        add_comment(&dir, &parent.frontmatter.id, "Plan approved").expect("comment");
        let comments = list_comments(&dir, &parent.frontmatter.id).expect("list comments");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, "Plan approved");

        let all = load_tasks(&dir).expect("load");
        let children = children_tasks(&all, &parent.frontmatter.id);
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].frontmatter.id, child.frontmatter.id);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_cross_list_dependency() {
        let dir = temp_tasks_dir();
        let tasks_dir = dir.join("tasks");
        fs::create_dir_all(&tasks_dir).expect("mkdir");
        write_registry(&tasks_dir, "default Inbox\nwork Work\n");

        let a = create_task_with_fields_registry(
            &tasks_dir,
            &temp_registry_path(&tasks_dir),
            "Inbox task",
            Status::Backlog,
            "Inbox",
            Vec::new(),
            "",
        )
        .expect("create inbox task");
        let b = create_task_with_fields_registry(
            &tasks_dir,
            &temp_registry_path(&tasks_dir),
            "Work task",
            Status::Backlog,
            "Work",
            Vec::new(),
            "",
        )
        .expect("create work task");

        let err = add_dependency(&tasks_dir, &b.frontmatter.id, &a.frontmatter.id)
            .expect_err("cross-list dep");
        assert!(err.to_string().contains("same list"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_task_full_returns_existing_when_list_title_match() {
        let dir = temp_tasks_dir();
        let first = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Set up Next.js project structure",
                status: Status::Ready,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "",
                labels: Vec::new(),
                parent: None,
            },
        )
        .expect("first");

        let second = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Set up Next.js project structure",
                status: Status::Ready,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "",
                labels: Vec::new(),
                parent: None,
            },
        )
        .expect("second");

        assert_eq!(second.frontmatter.id, first.frontmatter.id);
        assert_eq!(load_tasks(&dir).expect("load").len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_task_full_merges_retry_fields_into_existing_task() {
        let dir = temp_tasks_dir();
        let dep = create_task(&dir, "Dep").expect("dep");
        let first = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Build task list UI",
                status: Status::Backlog,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "",
                labels: vec!["ready-for-agent".to_string()],
                parent: None,
            },
        )
        .expect("first");

        let second = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Build task list UI",
                status: Status::Backlog,
                list: DEFAULT_LIST_NAME,
                depends_on: vec![dep.frontmatter.id.clone()],
                body: "## What to build\n\nRender the list\n",
                labels: vec!["needs-human".to_string()],
                parent: None,
            },
        )
        .expect("second");

        assert_eq!(second.frontmatter.id, first.frontmatter.id);
        assert_eq!(second.frontmatter.depends_on, vec![dep.frontmatter.id]);
        assert!(second.frontmatter.labels.contains(&"ready-for-agent".to_string()));
        assert!(second.frontmatter.labels.contains(&"needs-human".to_string()));
        assert!(second.body.contains("Render the list"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_task_full_allows_same_title_in_different_lists() {
        let dir = temp_tasks_dir();
        write_registry(&dir, "default Inbox\nwork Work\n");

        let inbox = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Review budget",
                status: Status::Backlog,
                list: DEFAULT_LIST_NAME,
                depends_on: Vec::new(),
                body: "",
                labels: Vec::new(),
                parent: None,
            },
        )
        .expect("inbox");

        let work = create_task_full(
            &dir,
            CreateTaskOptions {
                title: "Review budget",
                status: Status::Backlog,
                list: "Work",
                depends_on: Vec::new(),
                body: "",
                labels: Vec::new(),
                parent: None,
            },
        )
        .expect("work");

        assert_ne!(inbox.frontmatter.id, work.frontmatter.id);
        assert_eq!(load_tasks(&dir).expect("load").len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_list_updates_task_list_names() {
        let dir = temp_tasks_dir();
        add_list(&dir, Some("epic-auth"), "Epic: Authentication").expect("add list");
        let task = create_task_with_fields(
            &dir,
            "Login slice",
            Status::Backlog,
            "Epic: Authentication",
            Vec::new(),
            "",
        )
        .expect("task");
        assert_eq!(task.frontmatter.list, "Epic: Authentication");

        rename_list(&dir, "epic-auth", "Epic: Auth overhaul").expect("rename");
        let updated = find_task(&dir, &task.frontmatter.id)
            .expect("find")
            .expect("exists");
        assert_eq!(updated.frontmatter.list, "Epic: Auth overhaul");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_list_auto_slugifies_display_name() {
        let dir = temp_tasks_dir();
        let entry = add_list(&dir, None, "Epic: Authentication").expect("add");
        assert_eq!(entry.slug, "epic-authentication");
        assert_eq!(entry.display_name, "Epic: Authentication");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_list_requires_reassign_when_tasks_exist() {
        let dir = temp_tasks_dir();
        add_list(&dir, Some("work"), "Work").expect("add list");
        let task = create_task_with_fields(&dir, "Task", Status::Backlog, "Work", Vec::new(), "")
            .expect("task");

        let err = remove_list(&dir, "work", None).expect_err("needs reassign");
        assert!(err.to_string().contains("Reassign"));

        remove_list(&dir, "work", Some("Inbox")).expect("reassign and remove");
        let updated = find_task(&dir, &task.frontmatter.id)
            .expect("find")
            .expect("exists");
        assert_eq!(updated.frontmatter.list, DEFAULT_LIST_NAME);
        let _ = fs::remove_dir_all(&dir);
    }
}
