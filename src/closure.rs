//! The reverse dependency closure used by the blocked/todo recompute.
//!
//! A change to a task's status or blocker edges can affect two groups:
//!
//! - tasks that (transitively) depend on it through `task_blockers`
//!   (axis A, walked backwards), and
//! - descendants through `parent_id` of every task in that group
//!   (axis B, walked forwards).
//!
//! Both axes are evaluated in a single recursive CTE with a hard depth limit.
//! When the limit is hit and the last level still has unexpanded neighbours,
//! the closure is reported as truncated so callers can warn instead of
//! silently leaving stale `blocked`/`todo` states behind.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use rusqlite::{params_from_iter, Connection};

/// Maximum hops along either axis.
pub const RECOMPUTE_MAX_DEPTH: u8 = 16;

/// Prefix of the warning emitted when the closure is truncated.
pub const RECOMPUTE_TRUNCATED: &str = "warn: recompute truncated at 16";

// Per-thread call counter (tests run in parallel; a global would cross-talk).
thread_local! {
    static CLOSURE_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// A process-wide counter, kept only so a stray global use is detectable.
static GLOBAL_CALLS: AtomicUsize = AtomicUsize::new(0);

/// How many times [`reverse_closure`] has run on this thread. Used by tests to
/// prove that `apply` never re-derives the closure.
pub fn call_count() -> usize {
    CLOSURE_CALLS.with(Cell::get)
}

/// Total calls across all threads (diagnostics only).
pub fn global_call_count() -> usize {
    GLOBAL_CALLS.load(Ordering::Relaxed)
}

/// A resolved recompute set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Closure {
    /// Task ids in `id_sort` order.
    pub ids: Vec<String>,
    /// True when the depth limit stopped the walk before it was exhausted.
    pub truncated: bool,
}

/// Warning text for a truncated closure of *evaluated* tasks.
pub fn truncated_warning(evaluated: usize) -> String {
    format!(
        "{RECOMPUTE_TRUNCATED} ({evaluated} task(s) evaluated); \
         run `tsumugi recompute --all` to finish"
    )
}

/// Build the closure of *seeds*.
///
/// Seeds are always included, even when soft-deleted: the caller is about to
/// change them (restore/purge), and the plan-time set must match the apply-time
/// set. Every other deleted task is excluded; archived tasks are included
/// because they still occupy their parent slot.
pub fn reverse_closure(conn: &Connection, project_id: i64, seeds: &[String]) -> Result<Closure> {
    CLOSURE_CALLS.with(|c| c.set(c.get() + 1));
    GLOBAL_CALLS.fetch_add(1, Ordering::Relaxed);
    if seeds.is_empty() {
        return Ok(Closure::default());
    }

    let depth = RECOMPUTE_MAX_DEPTH;
    let list_sql = list_sql(seeds.len(), depth);
    let mut stmt = conn.prepare(&list_sql)?;
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
    for seed in seeds {
        args.push(seed);
    }
    let ids: Vec<String> = stmt
        .query_map(params_from_iter(args), |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    // One EXISTS over the whole set: is any depth-limit row still holding an
    // unexpanded neighbour on either axis?
    let truncated_sql = truncated_sql(seeds.len(), depth);
    let mut stmt = conn.prepare(&truncated_sql)?;
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
    for seed in seeds {
        args.push(seed);
    }
    let truncated: bool = stmt.query_row(params_from_iter(args), |r| r.get(0))?;

    Ok(Closure { ids, truncated })
}

/// `EXPLAIN QUERY PLAN` for the closure walk, as one string per row. Used to
/// pin the index usage in tests (spec B4-16-5).
pub fn query_plan(conn: &Connection, project_id: i64, seeds: &[String]) -> Result<Vec<String>> {
    let sql = format!(
        "EXPLAIN QUERY PLAN {}",
        list_sql(seeds.len(), RECOMPUTE_MAX_DEPTH)
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&project_id];
    for seed in seeds {
        args.push(seed);
    }
    let rows = stmt
        .query_map(params_from_iter(args), |r| r.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn cte(seed_count: usize, depth: u8) -> String {
    let values = (0..seed_count)
        .map(|i| format!("(?{})", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "WITH RECURSIVE
           seed(id) AS (VALUES {values}),
           rev(id, depth) AS (
               SELECT t.id, 0
                 FROM seed s
                 JOIN tasks t ON t.project_id = ?1 AND t.id = s.id
               UNION
               SELECT tb.task_id, rev.depth + 1
                 FROM rev
                 JOIN task_blockers tb INDEXED BY idx_blockers_blocker
                   ON tb.project_id = ?1 AND tb.blocker_id = rev.id
                 JOIN tasks t
                   ON t.project_id = ?1 AND t.id = tb.task_id
                WHERE rev.depth < {depth} AND t.deleted_at IS NULL
           ),
           down(id, depth) AS (
               SELECT id, 0 FROM rev
               UNION
               SELECT t.id, down.depth + 1
                 FROM down
                 JOIN tasks t INDEXED BY idx_tasks_parent
                   ON t.project_id = ?1 AND t.parent_id = down.id
                WHERE down.depth < {depth} AND t.deleted_at IS NULL
           )"
    )
}

fn list_sql(seed_count: usize, depth: u8) -> String {
    format!(
        "{}
         SELECT DISTINCT d.id, t.id_sort
           FROM down d
           JOIN tasks t ON t.project_id = ?1 AND t.id = d.id
          ORDER BY t.id_sort, t.id",
        cte(seed_count, depth)
    )
}

fn truncated_sql(seed_count: usize, depth: u8) -> String {
    // A depth-limit row still holds a neighbour that the walk never reached
    // (i.e. one that is not already in the reachable set). Seeding "everything"
    // therefore cannot truncate, and a genuinely deep chain does.
    format!(
        "{}
         SELECT
           EXISTS(
             SELECT 1 FROM rev r
              WHERE r.depth >= {depth}
                AND EXISTS(
                  SELECT 1 FROM task_blockers tb
                    JOIN tasks t
                      ON t.project_id = ?1 AND t.id = tb.task_id AND t.deleted_at IS NULL
                   WHERE tb.project_id = ?1 AND tb.blocker_id = r.id
                     AND tb.task_id NOT IN (SELECT id FROM rev)
                )
           )
           OR EXISTS(
             SELECT 1 FROM down d
              WHERE d.depth >= {depth}
                AND EXISTS(
                  SELECT 1 FROM tasks t
                   WHERE t.project_id = ?1 AND t.parent_id = d.id AND t.deleted_at IS NULL
                     AND t.id NOT IN (SELECT id FROM down)
                )
           )",
        cte(seed_count, depth)
    )
}
