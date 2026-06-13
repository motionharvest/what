use std::{
    fs,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFrontmatter {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub depends_on: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
    pub needs_attention: bool,
    pub attention_reason: String,
    pub attention_from: Vec<String>,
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
        Ok(())
    }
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
    if !tasks_dir.exists() {
        return Ok(Vec::new());
    }

    let mut tasks = Vec::new();
    for entry in fs::read_dir(tasks_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }

        let content = fs::read_to_string(&path)
            .with_context(|| format!("Failed reading task file {}", path.display()))?;
        let task = parse_task_markdown(&content)
            .with_context(|| format!("Failed parsing task file {}", path.display()))?;
        tasks.push(task);
    }

    tasks.sort_by(|a, b| a.frontmatter.created_at.cmp(&b.frontmatter.created_at));
    Ok(tasks)
}

pub fn create_task(tasks_dir: &Path, title: &str) -> Result<TaskDocument> {
    create_task_with_fields(tasks_dir, title, Status::Backlog, Vec::new(), "")
}

pub fn create_task_with_fields(
    tasks_dir: &Path,
    title: &str,
    status: Status,
    depends_on: Vec<String>,
    body: &str,
) -> Result<TaskDocument> {
    let title = title.trim();
    if title.is_empty() {
        bail!("Task title cannot be empty");
    }

    fs::create_dir_all(tasks_dir)?;

    for dep in &depends_on {
        validate_task_id(dep)?;
        find_task(tasks_dir, dep)?.ok_or_else(|| anyhow!("Dependency `{dep}` not found"))?;
    }

    let id = generate_unique_id(tasks_dir)?;
    let now = timestamp_string();
    let task = TaskDocument {
        frontmatter: TaskFrontmatter {
            id: id.clone(),
            title: title.to_string(),
            status,
            depends_on,
            created_at: now.clone(),
            updated_at: now.clone(),
            done_at: (status == Status::Done).then_some(now),
            needs_attention: false,
            attention_reason: String::new(),
            attention_from: Vec::new(),
        },
        body: body.to_string(),
    };

    let serialized = serialize_task_markdown(&task)?;
    let path = task_path(tasks_dir, &id);
    fs::write(path, serialized)?;

    Ok(task)
}

pub fn find_task(tasks_dir: &Path, id: &str) -> Result<Option<TaskDocument>> {
    validate_task_id(id)?;
    let path = task_path(tasks_dir, id);
    if !path.exists() {
        return Ok(None);
    }

    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed reading task file {}", path.display()))?;
    let task = parse_task_markdown(&content)
        .with_context(|| format!("Failed parsing task file {}", path.display()))?;
    Ok(Some(task))
}

pub fn save_task(tasks_dir: &Path, task: &TaskDocument) -> Result<()> {
    task.validate()?;
    fs::create_dir_all(tasks_dir)?;
    let path = task_path(tasks_dir, &task.frontmatter.id);
    let serialized = serialize_task_markdown(task)?;
    fs::write(path, serialized)?;
    Ok(())
}

pub fn add_dependency(tasks_dir: &Path, id: &str, dep_id: &str) -> Result<()> {
    validate_task_id(id)?;
    validate_task_id(dep_id)?;
    if id == dep_id {
        bail!("Task cannot depend on itself");
    }

    let mut task = find_task(tasks_dir, id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    find_task(tasks_dir, dep_id)?.ok_or_else(|| anyhow!("Dependency `{dep_id}` not found"))?;

    if task.frontmatter.depends_on.iter().any(|d| d == dep_id) {
        return Ok(());
    }

    if would_create_cycle(tasks_dir, id, dep_id)? {
        bail!("Adding dependency `{dep_id}` -> `{id}` creates a cycle");
    }

    task.frontmatter.depends_on.push(dep_id.to_string());
    task.frontmatter.updated_at = timestamp_string();
    save_task(tasks_dir, &task)
}

pub fn remove_dependency(tasks_dir: &Path, id: &str, dep_id: &str) -> Result<()> {
    validate_task_id(id)?;
    validate_task_id(dep_id)?;

    let mut task = find_task(tasks_dir, id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    let before = task.frontmatter.depends_on.len();
    task.frontmatter.depends_on.retain(|d| d != dep_id);
    if task.frontmatter.depends_on.len() != before {
        task.frontmatter.updated_at = timestamp_string();
        save_task(tasks_dir, &task)?;
    }
    Ok(())
}

pub fn move_task(tasks_dir: &Path, id: &str, status: Status) -> Result<()> {
    validate_task_id(id)?;

    let mut task = find_task(tasks_dir, id)?.ok_or_else(|| anyhow!("Task `{id}` not found"))?;
    if status == Status::InProgress {
        let all = load_tasks(tasks_dir)?;
        let mut unmet = Vec::new();
        for dep in &task.frontmatter.depends_on {
            match all.iter().find(|t| t.frontmatter.id == *dep) {
                Some(dep_task) if dep_task.frontmatter.status == Status::Done => {}
                _ => unmet.push(dep.clone()),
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
        mark_dependents_attention(tasks_dir, id)?;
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
    validate_task_id(id)?;

    let path = task_path(tasks_dir, id);
    if !path.exists() {
        bail!("Task `{id}` not found");
    }

    fs::remove_file(&path)?;

    let mut tasks = load_tasks(tasks_dir)?;
    let mut updated_ids = Vec::new();
    for task in &mut tasks {
        let before = task.frontmatter.depends_on.len();
        task.frontmatter.depends_on.retain(|d| d != id);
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

fn generate_unique_id(tasks_dir: &Path) -> Result<String> {
    let mut rng = rand::thread_rng();
    for _ in 0..100 {
        let id = format!("{:06x}", rng.gen_range(0..=0xFFFFFFu32));
        if !task_path(tasks_dir, &id).exists() {
            return Ok(id);
        }
    }
    bail!("Failed to generate unique task id after multiple attempts")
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
        let suffix = format!("backlog-task-create-test-{:06x}", rand::thread_rng().gen_range(0..=0xFFFFFFu32));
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
    fn rejects_invalid_status() {
        let input = r#"---
id: a1b2c3
title: "Bad status"
status: todo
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
}
