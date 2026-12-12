//! Compare lifecycle metadata only. An OpenCode child can outlive its T3 receipt.
use super::{LtgResult, Path, PathBuf, error, read_only};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use std::{env, fs};

fn path() -> LtgResult<PathBuf> {
    if let Some(path) = env::var_os("LTG_OPENCODE_STATE_DB").filter(|p| !p.is_empty()) {
        return Ok(path.into());
    }
    let data = env::var_os("XDG_DATA_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("USERPROFILE")
                .or_else(|| env::var_os("HOME"))
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
        .ok_or_else(|| error("OpenCode state path unavailable"))?;
    Ok(data.join("opencode/opencode.db"))
}

// A suspended session can be awaiting a live shell. Idle, on its own, is insufficient.
const BUSY: &str = "s.time_suspended IS NOT NULL
    OR COALESCE(s.time_busy,0)>COALESCE(s.time_idle,0)
    OR EXISTS (SELECT 1 FROM session_inbox i WHERE i.session_id=s.id)
    OR EXISTS (SELECT 1 FROM session_part p WHERE p.session_id=s.id AND p.type='tool'
               AND json_extract(p.data,'$.state.status') IN ('running','pending'))";

pub(super) fn restart_check() -> LtgResult<serde_json::Value> {
    let db = read_only(&path()?)?;
    let count: i64 = db.query_row(
        &format!("SELECT count(*) FROM session_v2 s WHERE {BUSY}"),
        [],
        |r| r.get(0),
    )?;
    if count != 0 {
        return Err(error(&format!(
            "OpenCode restart blocked: {count} busy, suspended or pending sessions across workspaces"
        )));
    }
    Ok(serde_json::json!({"opencode_busy":0,"scope":"shared_database","restart_performed":false}))
}

#[derive(Default, Serialize, Debug)]
pub(super) struct Health {
    pub busy: usize,
    pub untracked_busy: usize,
    pub stale_receipts: usize,
    pub duplicate_completions: usize,
    pub ahead: bool,
    pub unavailable: bool,
}

impl Health {
    pub fn conflict(&self) -> bool {
        self.unavailable || self.stale_receipts > 0 || self.untracked_busy > 0 || self.ahead
    }
}

// Use the active provider binding, not the most recent OpenCode session on the PC.
pub(super) fn inspect(
    t3: &Connection,
    thread: &str,
    root: &Path,
    end: u64,
) -> LtgResult<Option<Health>> {
    let (provider, driver, session, tasks): (String, Option<String>, Option<String>, String) =
        t3.query_row(
            "SELECT t.provider_instance_id,p.driver,json_extract(p.payload_json,'$.nativeThreadRef.nativeId'),
             COALESCE(json_extract(p.payload_json,'$.pendingBackgroundTasks'),'[]')
             FROM orchestration_v2_projection_threads t
             LEFT JOIN orchestration_v2_projection_provider_threads p
             ON p.provider_thread_id=t.active_provider_thread_id AND p.thread_id=t.thread_id
             WHERE t.thread_id=?1",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    if driver.as_deref() != Some("opencode") && provider != "opencode" {
        return Ok(None);
    }
    let session = session
        .filter(|s| s.starts_with("ses_"))
        .ok_or_else(|| error("OpenCode binding missing"))?;
    let db = read_only(&path()?)?;
    let tx = db.unchecked_transaction()?;
    let directory: String = tx.query_row(
        "SELECT directory FROM session_v2 WHERE id=?1 AND time_archived IS NULL",
        [&session],
        |r| r.get(0),
    )?;
    if fs::canonicalize(directory)? != fs::canonicalize(root)? {
        return Err(error("OpenCode workspace mismatch"));
    }
    let mut receipts = t3.prepare(
        "SELECT json_extract(value,'$.taskId') FROM json_each(?1)
         WHERE json_extract(value,'$.kind')='subagent'
         UNION SELECT json_extract(payload_json,'$.nativeTaskRef.nativeId')
         FROM orchestration_v2_projection_subagents
         WHERE thread_id=?2 AND origin='provider_native' AND completed_at IS NULL",
    )?;
    let mut children = std::collections::HashSet::new();
    for id in receipts.query_map([&tasks, thread], |r| r.get::<_, String>(0))? {
        let child: Option<String> = tx.query_row(
            "SELECT json_extract(data,'$.state.metadata.sessionID') FROM session_part
             WHERE session_id=?1 AND call_id=?2 AND type='tool' AND json_extract(data,'$.name')='subagent'",
            [&session, &id?], |r| r.get(0)
        ).optional()?;
        children.insert(child.ok_or_else(|| error("unmatched OpenCode task"))?);
    }
    let mut health = Health::default();
    let mut stmt = tx.prepare(&format!(
        "WITH RECURSIVE family(id) AS (SELECT ?1 UNION SELECT v.id FROM session_v2 v JOIN family f ON v.parent_id=f.id)
         SELECT s.id, ({BUSY}),s.time_updated,s.time_idle,s.idle_outcome
         FROM session_v2 s JOIN family f ON s.id=f.id"
    ))?;
    let mut rows = stmt.query([&session])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let busy: bool = row.get(1)?;
        let updated: u64 = row.get(2)?;
        let idle: Option<u64> = row.get(3)?;
        let outcome: Option<String> = row.get(4)?;
        let tracked = children.remove(&id);
        if busy {
            health.busy += 1;
            if !tracked {
                health.untracked_busy += 1;
            }
        } else if tracked && idle.is_some() && outcome.is_some() {
            health.stale_receipts += 1;
            let duplicate: bool = tx.query_row(
                "SELECT count(*)=2 AND sum(type='idle')=2 FROM
                 (SELECT type FROM session_message WHERE session_id=?1 ORDER BY seq DESC LIMIT 2)",
                [&id],
                |r| r.get(0),
            )?;
            health.duplicate_completions += usize::from(duplicate);
        }
        if id == session && updated / 1000 > end.saturating_add(super::GRACE) {
            health.ahead = true;
        }
    }
    health.stale_receipts += children.len();
    Ok(Some(health))
}
