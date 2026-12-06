// SPDX-License-Identifier: MIT OR Apache-2.0
//! Render tasks as Markdown that an agent (and a human) can read at a glance.

use crate::models::Task;
use crate::store::Stats;

/// Truncate a title to `max` characters (`0` = unlimited), appending `…` when
/// it is cut. The result is at most `max` characters.
///
/// Returns the title and whether it was cut, so the caller can add
/// `title_truncated: true` to a structured row. Shared by `list --max-title`
/// and `get_active_tasks` so neither cuts a title silently.
pub fn truncate_title(title: &str, max: usize) -> (String, bool) {
    if max == 0 || title.chars().count() <= max {
        return (title.to_string(), false);
    }
    let mut out: String = title.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    (out, true)
}

fn status_mark(status: &str) -> &'static str {
    match status {
        "todo" => "[ ]",
        "in_progress" => "[~]",
        "blocked" => "[!]",
        "done" => "[x]",
        "archived" => "[-]",
        _ => "[?]",
    }
}

/// Render a single task as a Markdown bullet line.
pub fn render_task_line(task: &Task, depth: usize) -> String {
    let indent = "  ".repeat(depth);
    let mut line = format!(
        "{indent}- {} **#{}** {}",
        status_mark(&task.status),
        task.id,
        task.title
    );
    let mut meta: Vec<String> = Vec::new();
    if task.priority != "medium" {
        meta.push(format!("priority:{}", task.priority));
    }
    if let Some(due) = &task.due {
        meta.push(format!("due:{due}"));
    }
    if let Some(assignee) = &task.assignee {
        meta.push(format!("@{assignee}"));
    }
    if !task.tags.is_empty() {
        meta.push(
            task.tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    if !meta.is_empty() {
        line.push_str("  ");
        line.push_str(&meta.join(" "));
    }
    if let Some(description) = &task.description {
        line.push_str(&format!("\n{indent}  > {description}"));
    }
    line
}

fn render_recursive(task: &Task, depth: usize, out: &mut Vec<String>) {
    out.push(render_task_line(task, depth));
    for child in &task.children {
        render_recursive(child, depth + 1, out);
    }
}

/// Render a list of tasks as a Markdown tree.
pub fn render_tree(tasks: &[Task], title: Option<&str>) -> String {
    let mut out = Vec::new();
    if let Some(title) = title {
        out.push(title.to_string());
        out.push(String::new());
    }
    if tasks.is_empty() {
        out.push("_(no tasks)_".to_string());
        return out.join("\n");
    }
    for task in tasks {
        render_recursive(task, 0, &mut out);
    }
    out.join("\n")
}

/// Render one task in full detail, including notes and subtasks.
pub fn render_task_detail(task: &Task) -> String {
    let mut out = vec![
        format!("# #{} {}", task.id, task.title),
        String::new(),
        format!("- status: {}", task.status),
        format!("- priority: {}", task.priority),
    ];
    if let Some(due) = &task.due {
        out.push(format!("- due: {due}"));
    }
    if let Some(assignee) = &task.assignee {
        out.push(format!("- assignee: {assignee}"));
    }
    if !task.tags.is_empty() {
        out.push(format!(
            "- tags: {}",
            task.tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    out.push(format!("- created: {}", task.created_at));
    out.push(format!("- updated: {}", task.updated_at));
    out.push(format!("- version: {}", task.version));
    if let Some(deleted_at) = &task.deleted_at {
        out.push(format!("- deleted: {deleted_at}"));
    }
    if let Some(completed_at) = &task.completed_at {
        out.push(format!("- completed: {completed_at}"));
    }
    if let Some(description) = &task.description {
        out.push(String::new());
        out.push("## Description".to_string());
        out.push(description.clone());
    }
    if !task.notes.is_empty() {
        out.push(String::new());
        out.push("## Notes".to_string());
        for note in &task.notes {
            out.push(format!("- ({}) {}", note.created_at, note.body));
        }
    }
    if !task.children.is_empty() {
        out.push(String::new());
        out.push("## Subtasks".to_string());
        out.push(render_tree(&task.children, None));
    }
    out.join("\n")
}

/// Render aggregated statistics.
pub fn render_stats(stats: &Stats) -> String {
    let mut out = vec![format!(
        "total: {}  open: {}  done: {}  archived: {}",
        stats.total, stats.open, stats.done, stats.archived
    )];
    if !stats.by_status.is_empty() {
        let joined = stats
            .by_status
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!("by status: {joined}"));
    }
    if !stats.open_by_priority.is_empty() {
        let joined = stats
            .open_by_priority
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!("open by priority: {joined}"));
    }
    if !stats.tags.is_empty() {
        let joined = stats
            .tags
            .iter()
            .take(15)
            .map(|(tag, count)| format!("#{tag}({count})"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!("tags: {joined}"));
    }
    out.join("\n")
}
