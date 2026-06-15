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
  --list NAME                  Target list (default: Inbox)
  --status STATUS              Task status (default: backlog)
  --deps id1,id2               Initial dependencies
  --label LABEL                Label to apply (repeatable)
  --parent ID                  Parent task id
  --silent                     Print only task id on create

List / ready flags:
  --json                       Machine-readable output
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
    body_file: Option<String>,
    append_body_file: Option<String>,
    list: Option<String>,
    status: Option<String>,
    deps: Vec<String>,
    labels: Vec<String>,
    parent: Option<String>,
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
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" => flags.json = true,
            "--silent" => flags.silent = true,
            "--stdin" => flags.stdin = true,
            "--with-comments" => flags.with_comments = true,
            "--body-file" => {
                flags.body_file = Some(next_flag_value(&mut iter, "--body-file")?);
            }
            "--append-body-file" => {
                flags.append_body_file = Some(next_flag_value(&mut iter, "--append-body-file")?);
            }
            "--list" => flags.list = Some(next_flag_value(&mut iter, "--list")?),
            "--status" => flags.status = Some(next_flag_value(&mut iter, "--status")?),
            "--deps" => {
                let value = next_flag_value(&mut iter, "--deps")?;
                flags.deps = parse_csv_ids(&value);
            }
            "--label" => flags.labels.push(next_flag_value(&mut iter, "--label")?),
            "--parent" => flags.parent = Some(next_flag_value(&mut iter, "--parent")?),
            other => bail!("Unknown flag `{other}`"),
        }
    }
    Ok(flags)
}

fn next_flag_value<'a, I>(iter: &mut I, flag: &str) -> Result<String>
where
    I: Iterator<Item = &'a String>,
{
    iter.next()
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("Missing value for {flag}"))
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
    parent: Option<&'a str>,
}

fn task_list_row(task: &TaskDocument) -> TaskListRow<'_> {
    TaskListRow {
        id: &task.frontmatter.id,
        title: &task.frontmatter.title,
        status: task.frontmatter.status,
        list: &task.frontmatter.list,
        labels: &task.frontmatter.labels,
        depends_on: &task.frontmatter.depends_on,
        parent: task.frontmatter.parent.as_deref(),
    }
}

fn format_task_dependencies(
    task: &TaskDocument,
    all_tasks: &[TaskDocument],
    json: bool,
) -> Result<String> {
    #[derive(Serialize)]
    struct DepRow {
        id: String,
        title: String,
        status: tasks::Status,
    }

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
        .map(|dep_id| {
            all_tasks
                .iter()
                .find(|t| t.frontmatter.id == *dep_id)
                .map(|t| DepRow {
                    id: t.frontmatter.id.clone(),
                    title: t.frontmatter.title.clone(),
                    status: t.frontmatter.status,
                })
                .unwrap_or_else(|| DepRow {
                    id: dep_id.clone(),
                    title: "(missing)".to_string(),
                    status: tasks::Status::Backlog,
                })
        })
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
        "{} {} ({})\n",
        task.frontmatter.id,
        task.frontmatter.title,
        task.frontmatter.status.as_header()
    );
    if dep_rows.is_empty() {
        out.push_str("(no dependencies)\n");
    } else {
        for dep in dep_rows {
            out.push_str(&format!(
                "  {} {} ({})\n",
                dep.id,
                dep.title,
                dep.status.as_header()
            ));
        }
    }
    Ok(out)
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
                let rows: Vec<TaskListRow<'_>> = filtered.iter().map(|t| task_list_row(t)).collect();
                out.push_str(&serde_json::to_string_pretty(&rows)?);
                out.push('\n');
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
            let task = tasks::update_task(
                tasks_dir,
                id,
                UpdateTaskOptions {
                    body,
                    append_body,
                    status,
                    list: flags.list,
                    add_labels: flags.labels,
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
                let rows: Vec<TaskListRow<'_>> = ready.iter().map(|t| task_list_row(t)).collect();
                out.push_str(&serde_json::to_string_pretty(&rows)?);
                out.push('\n');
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
                let rows: Vec<TaskListRow<'_>> = children.iter().map(|t| task_list_row(t)).collect();
                out.push_str(&serde_json::to_string_pretty(&rows)?);
                out.push('\n');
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
}
