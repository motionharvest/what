use std::{
    fs,
    io::{self, Read},
    path::Path,
};

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::tasks::{
    self, CreateTaskOptions, ListTaskFilters, ReadyTaskFilters, TaskDocument, UpdateTaskOptions,
};

pub fn help_text() -> &'static str {
    r#"what - task board TUI and CLI

Usage:
  what                         Open the interactive board
  what help                    Show this help

Commands:
  what add <title...> [flags]  Create a task
  what list [flags]            List tasks grouped by status, or as JSON
  what lists [flags]           List boards/epics in the list registry
  what lists add [slug] <name...>  Create a list (slug optional)
  what lists rename <list> <new name...>  Rename a list display name
  what lists rm <list> [--reassign LIST]  Remove a list
  what show <id> [flags]       Print full task markdown
  what move <id> <status>      Change task status
  what update <id> [flags]     Update task fields without an editor
  what ready [flags]           List claimable ready tasks
  what claim <id>              Move a ready, unblocked task to in_progress
  what deps <id> [--json]      List dependencies of a task
  what deps add <id> <dep_id>  Require dep_id to be done before id can start
  what deps rm <id> <dep_id>   Remove a dependency
  what label add <id> <label>  Add a label to a task
  what label rm <id> <label>   Remove a label from a task
  what label list <id>         List labels on a task
  what label list-all          List all labels in use
  what comment add <id> [text] Add a comment to a task
  what comment list <id>       List comments on a task
  what children <parent_id>    List child tasks
  what delete <id>             Delete a task

Add / update flags:
  --body-file PATH             Read body from file (- for stdin)
  --append-body-file PATH      Append body text from file (- for stdin)
  --stdin                      Read body from stdin (alias for --body-file -)
  --list NAME                  Target list slug or display name (default: Inbox)
  --status STATUS              Task status (default: backlog)
  --deps id1,id2               Initial dependencies (repeatable; comma or space separated)
  --deps=id1,id2               Same as --deps id1,id2
  --label LABEL                Label to apply (repeatable)
  --parent ID                  Parent task id (on update, --parent "" clears it)
  --silent                     Print only task id on create

List / ready flags:
  --json                       Machine-readable output
  --no-body                    Omit task bodies from JSON list output
  --status STATUS              Filter by status
  --list NAME                  Filter by list
  --label LABEL                Filter by label

Show flags:
  --with-comments              Include comments after the task body

Statuses:
  backlog, ready, in_progress, stopped, done

Examples:
  what add "Slice title" --body-file slice.md --status ready --label ready-for-agent
  what list --json --status ready --label ready-for-agent
  what lists --json
  what lists add epic-auth "Epic: Authentication"
  what lists rename epic-auth "Epic: Auth overhaul"
  what show abc123 --with-comments
  what deps abc123
  what ready --json --label ready-for-agent
  what claim abc123

Tasks live as markdown files in .what/
"#
}

pub const CLI_COMMANDS: &[&str] = &[
    "add",
    "list",
    "lists",
    "show",
    "move",
    "update",
    "ready",
    "claim",
    "deps",
    "label",
    "comment",
    "children",
    "delete",
];

pub fn is_cli_command(cmd: &str) -> bool {
    CLI_COMMANDS.contains(&cmd)
}

#[derive(Debug, Default)]
struct ParsedFlags {
    json: bool,
    silent: bool,
    stdin: bool,
    with_comments: bool,
    no_body: bool,
    body_file: Option<String>,
    append_body_file: Option<String>,
    list: Option<String>,
    status: Option<String>,
    deps: Vec<String>,
    labels: Vec<String>,
    parent: Option<String>,
    reassign: Option<String>,
}

fn split_positional_and_flags(args: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut in_flags = false;
    for arg in args {
        if !in_flags && arg.starts_with("--") {
            in_flags = true;
        }
        if in_flags {
            flags.push(arg);
        } else {
            positional.push(arg);
        }
    }
    (positional, flags)
}

fn parse_flags(args: &[String]) -> Result<ParsedFlags> {
    let mut flags = ParsedFlags::default();
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        let (name, inline_value) = parse_long_flag(arg)?;
        match name {
            "--json" => flags.json = true,
            "--silent" => flags.silent = true,
            "--stdin" => flags.stdin = true,
            "--with-comments" => flags.with_comments = true,
            "--no-body" => flags.no_body = true,
            "--body-file" => {
                flags.body_file = Some(next_flag_value(&mut iter, "--body-file", None)?);
            }
            "--append-body-file" => {
                flags.append_body_file =
                    Some(next_flag_value(&mut iter, "--append-body-file", None)?);
            }
            "--list" => flags.list = Some(next_flag_value(&mut iter, "--list", inline_value)?),
            "--status" => {
                flags.status = Some(next_flag_value(&mut iter, "--status", inline_value)?);
            }
            "--deps" => {
                flags.deps
                    .extend(collect_dep_flag_values(&mut iter, inline_value)?);
            }
            "--label" => {
                flags
                    .labels
                    .push(next_flag_value(&mut iter, "--label", inline_value)?);
            }
            "--parent" => {
                flags.parent = Some(next_flag_value(&mut iter, "--parent", inline_value)?);
            }
            "--reassign" => {
                flags.reassign = Some(next_flag_value(&mut iter, "--reassign", inline_value)?);
            }
            other => bail!("Unknown flag `{other}`"),
        }
    }
    Ok(flags)
}

fn parse_long_flag(arg: &str) -> Result<(&str, Option<&str>)> {
    let Some(name) = arg.strip_prefix("--") else {
        bail!("Unknown flag `{arg}`");
    };
    if let Some((flag, value)) = name.split_once('=') {
        if flag.is_empty() {
            bail!("Invalid flag `{arg}`");
        }
        Ok((&arg[..flag.len() + 2], Some(value)))
    } else {
        Ok((arg, None))
    }
}

fn next_flag_value<'a, I>(
    iter: &mut I,
    flag: &str,
    inline_value: Option<&str>,
) -> Result<String>
where
    I: Iterator<Item = &'a String>,
{
    if let Some(value) = inline_value {
        return Ok(value.to_string());
    }
    iter.next()
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("Missing value for {flag}"))
}

fn collect_dep_flag_values<'a, I>(
    iter: &mut std::iter::Peekable<I>,
    inline_value: Option<&str>,
) -> Result<Vec<String>>
where
    I: Iterator<Item = &'a String>,
{
    let first = next_flag_value(iter, "--deps", inline_value)?;
    let mut ids = parse_csv_ids(&first);
    while let Some(next) = iter.peek() {
        if next.starts_with("--") {
            break;
        }
        ids.extend(parse_csv_ids(iter.next().expect("peeked value")));
    }
    Ok(ids)
}

fn parse_csv_ids(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn read_body_source(body_file: Option<&str>, stdin: bool) -> Result<String> {
    if stdin || body_file == Some("-") {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .context("Failed to read body from stdin")?;
        return Ok(buf);
    }
    if let Some(path) = body_file {
        return fs::read_to_string(path)
            .with_context(|| format!("Failed to read body file `{path}`"));
    }
    Ok(String::new())
}

#[derive(Serialize)]
struct TaskListRow<'a> {
    id: &'a str,
    title: &'a str,
    status: tasks::Status,
    list: &'a str,
    labels: &'a [String],
    depends_on: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<&'a str>,
    created_at: &'a str,
    updated_at: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    done_at: Option<&'a str>,
    #[serde(skip_serializing_if = "is_false")]
    needs_attention: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    attention_reason: &'a str,
    #[serde(skip_serializing_if = "slice_is_empty")]
    attention_from: &'a [String],
    #[serde(skip_serializing_if = "skip_zero_sort_order")]
    sort_order: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn skip_zero_sort_order(order: &i64) -> bool {
    *order == 0
}

fn slice_is_empty<T>(values: &&[T]) -> bool {
    values.is_empty()
}

fn task_list_row(task: &TaskDocument, include_body: bool) -> TaskListRow<'_> {
    TaskListRow {
        id: &task.frontmatter.id,
        title: &task.frontmatter.title,
        status: task.frontmatter.status,
        list: &task.frontmatter.list,
        labels: &task.frontmatter.labels,
        depends_on: &task.frontmatter.depends_on,
        parent: task.frontmatter.parent.as_deref(),
        created_at: &task.frontmatter.created_at,
        updated_at: &task.frontmatter.updated_at,
        done_at: task.frontmatter.done_at.as_deref(),
        needs_attention: task.frontmatter.needs_attention,
        attention_reason: &task.frontmatter.attention_reason,
        attention_from: &task.frontmatter.attention_from,
        sort_order: task.frontmatter.sort_order,
        body: include_body.then_some(task.body.as_str()),
    }
}

fn write_task_list_json(
    out: &mut String,
    tasks: &[&TaskDocument],
    include_body: bool,
) -> Result<()> {
    let rows: Vec<TaskListRow<'_>> = tasks
        .iter()
        .map(|task| task_list_row(task, include_body))
        .collect();
    out.push_str(&serde_json::to_string_pretty(&rows)?);
    out.push('\n');
    Ok(())
}

#[derive(Serialize)]
struct DepRow {
    id: String,
    title: String,
    status: tasks::Status,
}

fn format_task_dependencies(
    task: &TaskDocument,
    all_tasks: &[TaskDocument],
    json: bool,
) -> Result<String> {
    #[derive(Serialize)]
    struct DepsJson {
        id: String,
        title: String,
        depends_on: Vec<DepRow>,
    }

    let dep_rows: Vec<DepRow> = task
        .frontmatter
        .depends_on
        .iter()
        .map(|dep_id| resolve_dep_row(dep_id, all_tasks))
        .collect();

    if json {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&DepsJson {
                id: task.frontmatter.id.clone(),
                title: task.frontmatter.title.clone(),
                depends_on: dep_rows,
            })?
        ));
    }

    let mut out = format!(
        "task: {} \"{}\" ({})\n",
        task.frontmatter.id,
        task.frontmatter.title,
        task.frontmatter.status.as_header()
    );
    if dep_rows.is_empty() {
        out.push_str("depends_on: (none)\n");
    } else {
        out.push_str(&format!(
            "depends_on_ids: {}\n",
            task.frontmatter.depends_on.join(", ")
        ));
        out.push_str("depends_on:\n");
        for dep in dep_rows {
            out.push_str(&format!(
                "  - {} \"{}\" ({})\n",
                dep.id,
                dep.title,
                dep.status.as_header()
            ));
        }
    }
    Ok(out)
}

fn resolve_dep_row(dep_id: &str, all_tasks: &[TaskDocument]) -> DepRow {
    all_tasks
        .iter()
        .find(|t| t.frontmatter.id == dep_id)
        .map(|t| DepRow {
            id: t.frontmatter.id.clone(),
            title: t.frontmatter.title.clone(),
            status: t.frontmatter.status,
        })
        .unwrap_or_else(|| DepRow {
            id: dep_id.to_string(),
            title: "(missing)".to_string(),
            status: tasks::Status::Backlog,
        })
}

fn append_resolved_dependencies(
    out: &mut String,
    task: &TaskDocument,
    all_tasks: &[TaskDocument],
) {
    if task.frontmatter.depends_on.is_empty() {
        return;
    }
    out.push_str("\n## Dependencies\n\n");
    for dep_id in &task.frontmatter.depends_on {
        let dep = resolve_dep_row(dep_id, all_tasks);
        out.push_str(&format!(
            "- {} \"{}\" ({})\n",
            dep.id,
            dep.title,
            dep.status.as_header()
        ));
    }
}

#[derive(Serialize)]
struct ListRegistryRow {
    slug: String,
    display_name: String,
    task_count: usize,
}

fn write_list_registry_json(
    out: &mut String,
    registry: &[tasks::ListEntry],
    all_tasks: &[tasks::TaskDocument],
) -> Result<()> {
    let rows: Vec<ListRegistryRow> = registry
        .iter()
        .map(|entry| ListRegistryRow {
            slug: entry.slug.clone(),
            display_name: entry.display_name.clone(),
            task_count: tasks::count_tasks_in_list(all_tasks, &entry.display_name),
        })
        .collect();
    out.push_str(&serde_json::to_string_pretty(&rows)?);
    out.push('\n');
    Ok(())
}

fn write_list_registry_text(
    out: &mut String,
    registry: &[tasks::ListEntry],
    all_tasks: &[tasks::TaskDocument],
) {
    for entry in registry {
        let count = tasks::count_tasks_in_list(all_tasks, &entry.display_name);
        out.push_str(&format!(
            "{} {} ({} tasks)\n",
            entry.slug, entry.display_name, count
        ));
    }
}

fn append_comments_section(out: &mut String, tasks_dir: &Path, id: &str) -> Result<()> {
    let comments = tasks::list_comments(tasks_dir, id)?;
    if comments.is_empty() {
        return Ok(());
    }
    out.push_str("\n## Comments\n\n");
    for comment in comments {
        out.push_str(&format!("- [{}] {}\n", comment.created_at, comment.text));
    }
    Ok(())
}

pub fn run(args: &[String], tasks_dir: &Path) -> Result<String> {
    tasks::ensure_what_help(tasks_dir, help_text())?;
    let mut args = args.iter();
    let mut out = String::new();

    match args.next().map(|s| s.as_str()) {
        Some("add") => {
            let rest: Vec<String> = args.cloned().collect();
            let (positional, flag_args) = split_positional_and_flags(rest);
            let flags = parse_flags(&flag_args)?;
            let title = positional.join(" ").trim().to_string();
            if title.is_empty() {
                bail!("Usage: what add <title...> [--body-file PATH] [--status STATUS] ...");
            }
            let status = match flags.status.as_deref() {
                Some(value) => tasks::parse_status(value)?,
                None => tasks::Status::Backlog,
            };
            let body = read_body_source(flags.body_file.as_deref(), flags.stdin)?;
            let list = flags.list.as_deref().unwrap_or(tasks::DEFAULT_LIST_NAME);
            let task = tasks::create_task_full(
                tasks_dir,
                CreateTaskOptions {
                    title: &title,
                    status,
                    list,
                    depends_on: flags.deps,
                    body: &body,
                    labels: flags.labels,
                    parent: flags.parent,
                },
            )?;
            if flags.silent {
                out.push_str(&task.frontmatter.id);
                out.push('\n');
            } else {
                out.push_str(&format!("{} {}\n", task.frontmatter.id, task.frontmatter.title));
            }
        }
        Some("list") => {
            let flag_args: Vec<String> = args.cloned().collect();
            let flags = parse_flags(&flag_args)?;
            let all_tasks = tasks::load_tasks(tasks_dir)?;
            let filters = ListTaskFilters {
                status: flags
                    .status
                    .as_deref()
                    .map(tasks::parse_status)
                    .transpose()?,
                list: flags.list.as_deref(),
                label: flags.labels.first().map(String::as_str),
            };
            let filtered = tasks::filter_tasks(&all_tasks, &filters);
            if flags.json {
                write_task_list_json(&mut out, &filtered, !flags.no_body)?;
            } else {
                for status in tasks::Status::ordered() {
                    out.push_str(&format!("{}\n", status.as_header()));
                    for task in filtered
                        .iter()
                        .filter(|t| t.frontmatter.status == status)
                    {
                        out.push_str(&format!(
                            "  {} {}\n",
                            task.frontmatter.id, task.frontmatter.title
                        ));
                    }
                    out.push('\n');
                }
            }
        }
        Some("lists") => {
            let rest: Vec<String> = args.cloned().collect();
            if rest.is_empty() || rest[0].starts_with("--") {
                let flags = parse_flags(&rest)?;
                let registry =
                    tasks::load_list_registry(&tasks::list_registry_path(tasks_dir))?;
                let all_tasks = tasks::load_tasks(tasks_dir)?;
                if flags.json {
                    write_list_registry_json(&mut out, &registry, &all_tasks)?;
                } else {
                    write_list_registry_text(&mut out, &registry, &all_tasks);
                }
            } else {
                match rest[0].as_str() {
                    "add" => {
                        let (positional, flag_args) =
                            split_positional_and_flags(rest[1..].to_vec());
                        let _flags = parse_flags(&flag_args)?;
                        let name = positional.join(" ").trim().to_string();
                        if name.is_empty() {
                            bail!("Usage: what lists add [slug] <display name...>");
                        }
                        let entry = if positional.len() >= 2 {
                            let slug = positional[0].trim();
                            let display_name = positional[1..].join(" ");
                            tasks::add_list(tasks_dir, Some(slug), &display_name)?
                        } else {
                            tasks::add_list(tasks_dir, None, &name)?
                        };
                        out.push_str(&format!(
                            "Added list {} \"{}\"\n",
                            entry.slug, entry.display_name
                        ));
                    }
                    "rename" => {
                        let (positional, flag_args) =
                            split_positional_and_flags(rest[1..].to_vec());
                        let _flags = parse_flags(&flag_args)?;
                        let Some(key) = positional.first() else {
                            bail!("Usage: what lists rename <list> <new display name...>");
                        };
                        let new_name = positional[1..].join(" ").trim().to_string();
                        if new_name.is_empty() {
                            bail!("Usage: what lists rename <list> <new display name...>");
                        }
                        let entry = tasks::rename_list(tasks_dir, key, &new_name)?;
                        out.push_str(&format!(
                            "Renamed list {} to \"{}\"\n",
                            entry.slug, entry.display_name
                        ));
                    }
                    "rm" => {
                        let (positional, flag_args) =
                            split_positional_and_flags(rest[1..].to_vec());
                        let flags = parse_flags(&flag_args)?;
                        let Some(key) = positional.first() else {
                            bail!("Usage: what lists rm <list> [--reassign LIST]");
                        };
                        let entry = tasks::remove_list(
                            tasks_dir,
                            key,
                            flags.reassign.as_deref(),
                        )?;
                        if let Some(target) = flags.reassign {
                            out.push_str(&format!(
                                "Removed list {} \"{}\" and reassigned tasks to {target}\n",
                                entry.slug, entry.display_name
                            ));
                        } else {
                            out.push_str(&format!(
                                "Removed list {} \"{}\"\n",
                                entry.slug, entry.display_name
                            ));
                        }
                    }
                    other => bail!("Unknown lists subcommand `{other}`"),
                }
            }
        }
        Some("show") => {
            let rest: Vec<String> = args.cloned().collect();
            let (positional, flag_args) = split_positional_and_flags(rest);
            let flags = parse_flags(&flag_args)?;
            let Some(id) = positional.first() else {
                bail!("Usage: what show <id> [--with-comments]");
            };
            match tasks::find_task(tasks_dir, id)? {
                Some(task) => {
                    out.push_str(&tasks::serialize_task_markdown(&task)?);
                    let all_tasks = tasks::load_tasks(tasks_dir)?;
                    append_resolved_dependencies(&mut out, &task, &all_tasks);
                    if flags.with_comments {
                        append_comments_section(&mut out, tasks_dir, id)?;
                    }
                }
                None => bail!("Task `{id}` not found"),
            }
        }
        Some("move") => {
            let Some(id) = args.next() else {
                bail!("Usage: what move <id> <status>");
            };
            let Some(status) = args.next() else {
                bail!("Usage: what move <id> <status>");
            };
            let status = tasks::parse_status(status)?;
            tasks::move_task(tasks_dir, id, status)?;
            out.push_str(&format!("Moved {id} to {}\n", status.as_header()));
        }
        Some("update") => {
            let rest: Vec<String> = args.cloned().collect();
            let (positional, flag_args) = split_positional_and_flags(rest);
            let flags = parse_flags(&flag_args)?;
            let Some(id) = positional.first() else {
                bail!("Usage: what update <id> [--body-file PATH] [--append-body-file PATH] ...");
            };
            let body = if flags.stdin || flags.body_file.is_some() {
                Some(read_body_source(flags.body_file.as_deref(), flags.stdin)?)
            } else {
                None
            };
            let append_body = if flags.append_body_file.is_some() {
                Some(read_body_source(flags.append_body_file.as_deref(), false)?)
            } else {
                None
            };
            let status = flags
                .status
                .as_deref()
                .map(tasks::parse_status)
                .transpose()?;
            // `--parent ""` clears the parent; any other value sets it.
            let parent = flags.parent.map(|value| {
                if value.trim().is_empty() {
                    tasks::ParentUpdate::Clear
                } else {
                    tasks::ParentUpdate::Set(value)
                }
            });
            let task = tasks::update_task(
                tasks_dir,
                id,
                UpdateTaskOptions {
                    body,
                    append_body,
                    status,
                    list: flags.list,
                    add_labels: flags.labels,
                    parent,
                },
            )?;
            out.push_str(&format!("Updated {}\n", task.frontmatter.id));
        }
        Some("ready") => {
            let flag_args: Vec<String> = args.cloned().collect();
            let flags = parse_flags(&flag_args)?;
            let all_tasks = tasks::load_tasks(tasks_dir)?;
            let filters = ReadyTaskFilters {
                list: flags.list.as_deref(),
                label: flags.labels.first().map(String::as_str),
            };
            let ready = tasks::ready_tasks(&all_tasks, &filters);
            if flags.json {
                write_task_list_json(&mut out, &ready, !flags.no_body)?;
            } else if ready.is_empty() {
                out.push_str("(no ready tasks)\n");
            } else {
                for task in ready {
                    out.push_str(&format!(
                        "{} {} ({})\n",
                        task.frontmatter.id,
                        task.frontmatter.title,
                        task.frontmatter.list
                    ));
                }
            }
        }
        Some("claim") => {
            let Some(id) = args.next() else {
                bail!("Usage: what claim <id>");
            };
            tasks::claim_task(tasks_dir, id)?;
            out.push_str(&format!("Claimed {id}\n"));
        }
        Some("deps") => {
            let Some(first) = args.next() else {
                bail!(
                    "Usage: what deps <id> [--json]\n       what deps add <id> <dep_id>\n       what deps rm <id> <dep_id>"
                );
            };
            match first.as_str() {
                "add" | "rm" => {
                    let Some(id) = args.next() else {
                        bail!("Usage: what deps {first} <id> <dep_id>");
                    };
                    let Some(dep_id) = args.next() else {
                        bail!("Usage: what deps {first} <id> <dep_id>");
                    };
                    match first.as_str() {
                        "add" => {
                            tasks::add_dependency(tasks_dir, id, dep_id)?;
                            out.push_str(&format!("Added dependency {dep_id} -> {id}\n"));
                        }
                        "rm" => {
                            tasks::remove_dependency(tasks_dir, id, dep_id)?;
                            out.push_str(&format!("Removed dependency {dep_id} from {id}\n"));
                        }
                        _ => unreachable!(),
                    }
                }
                id => {
                    let json = args.clone().any(|a| *a == "--json");
                    let task = tasks::find_task(tasks_dir, id)?
                        .ok_or_else(|| anyhow::anyhow!("Task `{id}` not found"))?;
                    let all_tasks = tasks::load_tasks(tasks_dir)?;
                    out.push_str(&format_task_dependencies(&task, &all_tasks, json)?);
                }
            }
        }
        Some("label") => {
            let Some(sub) = args.next() else {
                bail!("Usage: what label <add|rm|list|list-all> ...");
            };
            match sub.as_str() {
                "add" => {
                    let Some(id) = args.next() else {
                        bail!("Usage: what label add <id> <label>");
                    };
                    let Some(label) = args.next() else {
                        bail!("Usage: what label add <id> <label>");
                    };
                    tasks::add_label(tasks_dir, id, label)?;
                    out.push_str(&format!("Added label `{label}` to {id}\n"));
                }
                "rm" => {
                    let Some(id) = args.next() else {
                        bail!("Usage: what label rm <id> <label>");
                    };
                    let Some(label) = args.next() else {
                        bail!("Usage: what label rm <id> <label>");
                    };
                    tasks::remove_label(tasks_dir, id, label)?;
                    out.push_str(&format!("Removed label `{label}` from {id}\n"));
                }
                "list" => {
                    let Some(id) = args.next() else {
                        bail!("Usage: what label list <id>");
                    };
                    let task = tasks::find_task(tasks_dir, id)?
                        .ok_or_else(|| anyhow::anyhow!("Task `{id}` not found"))?;
                    if task.frontmatter.labels.is_empty() {
                        out.push_str("(no labels)\n");
                    } else {
                        for label in &task.frontmatter.labels {
                            out.push_str(label);
                            out.push('\n');
                        }
                    }
                }
                "list-all" => {
                    let all_tasks = tasks::load_tasks(tasks_dir)?;
                    for label in tasks::all_labels(&all_tasks) {
                        out.push_str(&label);
                        out.push('\n');
                    }
                }
                other => bail!("Unknown label subcommand `{other}`"),
            }
        }
        Some("comment") => {
            let Some(sub) = args.next() else {
                bail!("Usage: what comment <add|list> ...");
            };
            match sub.as_str() {
                "add" => {
                    let rest: Vec<String> = args.cloned().collect();
                    let (positional, flag_args) = split_positional_and_flags(rest);
                    let flags = parse_flags(&flag_args)?;
                    let Some(id) = positional.first() else {
                        bail!("Usage: what comment add <id> [text] [--stdin] [--body-file PATH]");
                    };
                    let text = if flags.stdin || flags.body_file.is_some() {
                        read_body_source(flags.body_file.as_deref(), flags.stdin)?
                    } else {
                        positional.iter().skip(1).cloned().collect::<Vec<_>>().join(" ")
                    };
                    tasks::add_comment(tasks_dir, id, &text)?;
                    out.push_str(&format!("Added comment to {id}\n"));
                }
                "list" => {
                    let rest: Vec<String> = args.cloned().collect();
                    let (positional, flag_args) = split_positional_and_flags(rest);
                    let flags = parse_flags(&flag_args)?;
                    let Some(id) = positional.first() else {
                        bail!("Usage: what comment list <id> [--json]");
                    };
                    let comments = tasks::list_comments(tasks_dir, id)?;
                    if flags.json {
                        out.push_str(&serde_json::to_string_pretty(&comments)?);
                        out.push('\n');
                    } else if comments.is_empty() {
                        out.push_str("(no comments)\n");
                    } else {
                        for comment in comments {
                            out.push_str(&format!("[{}] {}\n", comment.created_at, comment.text));
                        }
                    }
                }
                other => bail!("Unknown comment subcommand `{other}`"),
            }
        }
        Some("children") => {
            let rest: Vec<String> = args.cloned().collect();
            let (positional, flag_args) = split_positional_and_flags(rest);
            let flags = parse_flags(&flag_args)?;
            let Some(parent_id) = positional.first() else {
                bail!("Usage: what children <parent_id> [--json]");
            };
            let all_tasks = tasks::load_tasks(tasks_dir)?;
            let children = tasks::children_tasks(&all_tasks, parent_id);
            if flags.json {
                write_task_list_json(&mut out, &children, !flags.no_body)?;
            } else if children.is_empty() {
                out.push_str("(no children)\n");
            } else {
                for task in children {
                    out.push_str(&format!(
                        "{} {} ({})\n",
                        task.frontmatter.id,
                        task.frontmatter.title,
                        task.frontmatter.status.as_header()
                    ));
                }
            }
        }
        Some("delete") => {
            let Some(id) = args.next() else {
                bail!("Usage: what delete <id>");
            };
            let updated = tasks::delete_task(tasks_dir, id)?;
            if updated.is_empty() {
                out.push_str("Deleted task\n");
            } else {
                out.push_str(&format!(
                    "Deleted task (updated {} dependent tasks)\n",
                    updated.len()
                ));
            }
        }
        Some(cmd) => bail!("Unknown command `{cmd}`. Run `what help` for usage."),
        None => bail!("Usage: what <command> ... (run `what help` for commands)"),
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_includes_agent_commands() {
        let help = help_text();
        assert!(help.contains("what add"));
        assert!(help.contains("what ready"));
        assert!(help.contains("what label"));
        assert!(help.contains("what comment"));
        assert!(help.contains("what children"));
        assert!(help.contains("--body-file"));
        assert!(help.contains("what list"));
        assert!(help.contains("what lists"));
        assert!(help.contains("--no-body"));
    }

    #[test]
    fn parse_flags_reads_repeatable_labels() {
        let args = vec![
            "--label".to_string(),
            "ready-for-agent".to_string(),
            "--label".to_string(),
            "needs-human".to_string(),
        ];
        let flags = parse_flags(&args).expect("parse");
        assert_eq!(
            flags.labels,
            vec!["ready-for-agent".to_string(), "needs-human".to_string()]
        );
    }

    #[test]
    fn parse_flags_reads_deps_as_csv() {
        let args = vec![
            "--deps".to_string(),
            "42fabb,844b30".to_string(),
        ];
        let flags = parse_flags(&args).expect("parse");
        assert_eq!(flags.deps, vec!["42fabb".to_string(), "844b30".to_string()]);
    }

    #[test]
    fn parse_flags_reads_deps_with_equals_form() {
        let args = vec!["--deps=42fabb,844b30".to_string()];
        let flags = parse_flags(&args).expect("parse");
        assert_eq!(flags.deps, vec!["42fabb".to_string(), "844b30".to_string()]);
    }

    #[test]
    fn parse_flags_reads_space_separated_deps() {
        let args = vec![
            "--deps".to_string(),
            "42fabb".to_string(),
            "844b30".to_string(),
        ];
        let flags = parse_flags(&args).expect("parse");
        assert_eq!(flags.deps, vec!["42fabb".to_string(), "844b30".to_string()]);
    }

    #[test]
    fn parse_flags_reads_deps_split_after_comma_space() {
        let args = vec![
            "--deps".to_string(),
            "42fabb,".to_string(),
            "844b30".to_string(),
        ];
        let flags = parse_flags(&args).expect("parse");
        assert_eq!(flags.deps, vec!["42fabb".to_string(), "844b30".to_string()]);
    }

    #[test]
    fn show_includes_resolved_dependencies() {
        let dir = temp_tasks_dir();

        let dep_out = run(
            &["add".to_string(), "Prerequisite".to_string(), "--silent".to_string()],
            &dir,
        )
        .expect("add dep");
        let dep_id = dep_out.trim().to_string();

        let task_out = run(
            &[
                "add".to_string(),
                "Blocked".to_string(),
                "--silent".to_string(),
            ],
            &dir,
        )
        .expect("add task");
        let id = task_out.trim().to_string();

        run(
            &[
                "deps".to_string(),
                "add".to_string(),
                id.clone(),
                dep_id.clone(),
            ],
            &dir,
        )
        .expect("deps add");

        let shown = run(&["show".to_string(), id.clone()], &dir).expect("show");
        assert!(shown.contains("depends_on:"));
        assert!(shown.contains("## Dependencies"));
        assert!(shown.contains(&format!("{dep_id} \"Prerequisite\"")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_tasks_dir() -> std::path::PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "what-cli-test-{:06x}",
            rand::random::<u32>() & 0xFFFFFF
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn cli_rich_add_ready_claim_and_labels() {
        let dir = temp_tasks_dir();

        let parent_out = run(
            &[
                "add".to_string(),
                "Parent PRD".to_string(),
                "--status".to_string(),
                "backlog".to_string(),
            ],
            &dir,
        )
        .expect("add parent");
        let parent_id = parent_out.split_whitespace().next().expect("parent id").to_string();

        let slice_out = run(
            &[
                "add".to_string(),
                "Implement slice".to_string(),
                "--status".to_string(),
                "ready".to_string(),
                "--label".to_string(),
                "ready-for-agent".to_string(),
                "--parent".to_string(),
                parent_id.clone(),
                "--silent".to_string(),
            ],
            &dir,
        )
        .expect("add slice");
        let slice_id = slice_out.trim().to_string();
        assert_eq!(slice_id.len(), 6);

        run(
            &[
                "comment".to_string(),
                "add".to_string(),
                parent_id.clone(),
                "Approved".to_string(),
            ],
            &dir,
        )
        .expect("comment");

        let shown = run(
            &[
                "show".to_string(),
                parent_id.clone(),
                "--with-comments".to_string(),
            ],
            &dir,
        )
        .expect("show parent");
        assert!(shown.contains("Approved"));

        let ready_json = run(
            &[
                "ready".to_string(),
                "--json".to_string(),
                "--label".to_string(),
                "ready-for-agent".to_string(),
            ],
            &dir,
        )
        .expect("ready");
        assert!(ready_json.contains(&slice_id));

        run(&["claim".to_string(), slice_id.clone()], &dir).expect("claim");
        let task = tasks::find_task(&dir, &slice_id)
            .expect("find")
            .expect("exists");
        assert_eq!(task.frontmatter.status, tasks::Status::InProgress);

        let children = run(
            &["children".to_string(), parent_id.clone(), "--json".to_string()],
            &dir,
        )
        .expect("children");
        assert!(children.contains(&slice_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_add_dedupes_by_list_and_title() {
        let dir = temp_tasks_dir();

        let first = run(
            &[
                "add".to_string(),
                "Set up Next.js project structure".to_string(),
                "--silent".to_string(),
            ],
            &dir,
        )
        .expect("first add");
        let first_id = first.trim().to_string();

        let second = run(
            &[
                "add".to_string(),
                "Set up Next.js project structure".to_string(),
                "--silent".to_string(),
            ],
            &dir,
        )
        .expect("second add");

        assert_eq!(second.trim(), first_id);
        assert_eq!(tasks::load_tasks(&dir).expect("load").len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_add_accepts_multiple_deps_formats() {
        let dir = temp_tasks_dir();

        let dep = run(
            &["add".to_string(), "Prerequisite".to_string(), "--silent".to_string()],
            &dir,
        )
        .expect("dep");
        let dep_id = dep.trim().to_string();

        let out = run(
            &[
                "add".to_string(),
                "Blocked slice".to_string(),
                "--deps".to_string(),
                format!("{dep_id},deadbeef"),
            ],
            &dir,
        );
        assert!(out.is_err(), "invalid dep id should fail at create time");

        let out = run(
            &[
                "add".to_string(),
                "Blocked slice".to_string(),
                "--deps".to_string(),
                dep_id.clone(),
            ],
            &dir,
        )
        .expect("add with dep");
        let id = out.split_whitespace().next().expect("id").to_string();

        let deps = run(&["deps".to_string(), id], &dir).expect("deps");
        assert!(deps.contains("depends_on_ids:"));
        assert!(deps.contains(&dep_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_json_includes_body_by_default() {
        let dir = temp_tasks_dir();
        let body_path = dir.join("slice.md");
        std::fs::write(&body_path, "## What to build\n\nDo the thing\n").expect("write body");

        run(
            &[
                "add".to_string(),
                "Slice".to_string(),
                "--body-file".to_string(),
                body_path.to_string_lossy().to_string(),
            ],
            &dir,
        )
        .expect("add");

        let listed = run(&["list".to_string(), "--json".to_string()], &dir).expect("list");
        let parsed: serde_json::Value = serde_json::from_str(&listed).expect("json");
        let first = parsed.as_array().expect("array").first().expect("row");
        assert_eq!(
            first["body"].as_str(),
            Some("## What to build\n\nDo the thing\n")
        );
        assert!(first.get("created_at").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_json_no_body_omits_body_field() {
        let dir = temp_tasks_dir();
        let body_path = dir.join("slice.md");
        std::fs::write(&body_path, "## What to build\n\nDo the thing\n").expect("write body");

        run(
            &[
                "add".to_string(),
                "Slice".to_string(),
                "--body-file".to_string(),
                body_path.to_string_lossy().to_string(),
            ],
            &dir,
        )
        .expect("add");

        let listed = run(
            &[
                "list".to_string(),
                "--json".to_string(),
                "--no-body".to_string(),
            ],
            &dir,
        )
        .expect("list");
        let parsed: serde_json::Value = serde_json::from_str(&listed).expect("json");
        let first = parsed.as_array().expect("array").first().expect("row");
        assert!(first.get("body").is_none());
        assert!(first.get("created_at").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_lists_add_rename_rm_and_reassign() {
        let dir = temp_tasks_dir();

        run(
            &[
                "lists".to_string(),
                "add".to_string(),
                "epic-auth".to_string(),
                "Epic: Authentication".to_string(),
            ],
            &dir,
        )
        .expect("lists add");

        run(
            &[
                "add".to_string(),
                "Login slice".to_string(),
                "--list".to_string(),
                "Epic: Authentication".to_string(),
            ],
            &dir,
        )
        .expect("add task");

        let listed = run(&["lists".to_string(), "--json".to_string()], &dir).expect("lists");
        let parsed: serde_json::Value = serde_json::from_str(&listed).expect("json");
        let epic = parsed
            .as_array()
            .expect("array")
            .iter()
            .find(|row| row["slug"] == "epic-auth")
            .expect("epic row");
        assert_eq!(epic["display_name"], "Epic: Authentication");
        assert_eq!(epic["task_count"], 1);

        run(
            &[
                "lists".to_string(),
                "rename".to_string(),
                "epic-auth".to_string(),
                "Epic: Auth overhaul".to_string(),
            ],
            &dir,
        )
        .expect("lists rename");

        let task = tasks::load_tasks(&dir).expect("load");
        assert!(
            task.iter()
                .any(|t| t.frontmatter.list == "Epic: Auth overhaul")
        );

        run(
            &[
                "lists".to_string(),
                "rm".to_string(),
                "epic-auth".to_string(),
                "--reassign".to_string(),
                "Inbox".to_string(),
            ],
            &dir,
        )
        .expect("lists rm");

        let task = tasks::load_tasks(&dir).expect("reload");
        assert!(task.iter().all(|t| t.frontmatter.list == "Inbox"));

        let listed = run(&["lists".to_string(), "--json".to_string()], &dir).expect("lists");
        let parsed: serde_json::Value = serde_json::from_str(&listed).expect("json");
        assert!(parsed
            .as_array()
            .expect("array")
            .iter()
            .all(|row| row["slug"] != "epic-auth"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn add_silent(dir: &std::path::Path, title: &str) -> String {
        run(
            &[
                "add".to_string(),
                title.to_string(),
                "--silent".to_string(),
            ],
            dir,
        )
        .expect("add task")
        .trim()
        .to_string()
    }

    #[test]
    fn cli_update_sets_and_clears_parent() {
        let dir = temp_tasks_dir();
        let parent_id = add_silent(&dir, "Phase parent");
        let child_id = add_silent(&dir, "Child slice");

        run(
            &[
                "update".to_string(),
                child_id.clone(),
                "--parent".to_string(),
                parent_id.clone(),
            ],
            &dir,
        )
        .expect("update sets parent");

        let child = tasks::find_task(&dir, &child_id)
            .expect("find")
            .expect("child exists");
        assert_eq!(child.frontmatter.parent.as_deref(), Some(parent_id.as_str()));

        // `what children <pid>` is the whole point of setting parent after the fact.
        let children = run(&["children".to_string(), parent_id.clone()], &dir).expect("children");
        assert!(
            children.contains(&child_id),
            "children output should list the child: {children}"
        );

        run(
            &[
                "update".to_string(),
                child_id.clone(),
                "--parent".to_string(),
                String::new(),
            ],
            &dir,
        )
        .expect("update clears parent");
        let child = tasks::find_task(&dir, &child_id)
            .expect("find")
            .expect("child exists");
        assert_eq!(child.frontmatter.parent, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_update_rejects_unknown_parent_and_self_parent() {
        let dir = temp_tasks_dir();
        let id = add_silent(&dir, "Lonely task");

        let err = run(
            &[
                "update".to_string(),
                id.clone(),
                "--parent".to_string(),
                "aaaaaa".to_string(),
            ],
            &dir,
        )
        .expect_err("unknown parent must fail");
        assert!(
            err.to_string().contains("aaaaaa"),
            "error should name the missing parent: {err}"
        );

        let err = run(
            &[
                "update".to_string(),
                id.clone(),
                "--parent".to_string(),
                id.clone(),
            ],
            &dir,
        )
        .expect_err("self parent must fail");
        assert!(
            err.to_string().contains("own parent"),
            "error should explain self-parenting: {err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_update_list_accepts_slug_or_display_name() {
        let dir = temp_tasks_dir();
        run(
            &[
                "lists".to_string(),
                "add".to_string(),
                "cleanup".to_string(),
                "Phase: Cleanup — one-off fixes".to_string(),
            ],
            &dir,
        )
        .expect("lists add");

        let by_slug = add_silent(&dir, "Moved by slug");
        run(
            &[
                "update".to_string(),
                by_slug.clone(),
                "--list".to_string(),
                "cleanup".to_string(),
            ],
            &dir,
        )
        .expect("update by slug");
        let task = tasks::find_task(&dir, &by_slug)
            .expect("find")
            .expect("task exists");
        assert_eq!(task.frontmatter.list, "Phase: Cleanup — one-off fixes");

        let by_name = add_silent(&dir, "Moved by display name");
        run(
            &[
                "update".to_string(),
                by_name.clone(),
                "--list".to_string(),
                "Phase: Cleanup — one-off fixes".to_string(),
            ],
            &dir,
        )
        .expect("update by display name");
        let task = tasks::find_task(&dir, &by_name)
            .expect("find")
            .expect("task exists");
        assert_eq!(task.frontmatter.list, "Phase: Cleanup — one-off fixes");

        // add takes the slug too, not just the display name.
        let created = run(
            &[
                "add".to_string(),
                "Created on slug".to_string(),
                "--list".to_string(),
                "cleanup".to_string(),
                "--silent".to_string(),
            ],
            &dir,
        )
        .expect("add by slug");
        let task = tasks::find_task(&dir, created.trim())
            .expect("find")
            .expect("task exists");
        assert_eq!(task.frontmatter.list, "Phase: Cleanup — one-off fixes");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_unmatched_list_errors_instead_of_silently_using_inbox() {
        let dir = temp_tasks_dir();
        let id = add_silent(&dir, "Stays put");

        let err = run(
            &[
                "update".to_string(),
                id.clone(),
                "--list".to_string(),
                "nope".to_string(),
            ],
            &dir,
        )
        .expect_err("unknown list must fail");
        assert!(
            err.to_string().contains("nope"),
            "error should name the unmatched list: {err}"
        );

        // The failed update must not have moved or otherwise touched the task.
        let task = tasks::find_task(&dir, &id)
            .expect("find")
            .expect("task exists");
        assert_eq!(task.frontmatter.list, "Inbox");

        let err = run(
            &[
                "add".to_string(),
                "Never created".to_string(),
                "--list".to_string(),
                "nope".to_string(),
            ],
            &dir,
        )
        .expect_err("unknown list must fail on add too");
        assert!(err.to_string().contains("nope"), "error should name it: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
