use crate::common::{LtgResult, is_valid_id, utc_now_iso};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;

const SUBAGENTS: &str = "orchestration_v2_projection_subagents";
const TURNS: &str = "orchestration_v2_projection_provider_turns";
const ITEMS: &str = "orchestration_v2_projection_turn_items";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IngestReport {
    pub stale: bool,
    pub schema_drift: Vec<String>,
    pub subagents_seen: usize,
    pub turns_seen: usize,
    pub attempts_updated: usize,
    pub driver_session_turns: i64,
    pub driver_last_prompt_tok: i64,
    pub driver_cum_in_tok: i64,
    #[serde(default)]
    pub driver_provider_thread_id: Option<String>,
    pub note: Option<String>,
}

pub fn ingest_t3_trace(
    state_conn: &mut Connection,
    t3_db_path: Option<&Path>,
    driver_thread_id: Option<&str>,
) -> LtgResult<IngestReport> {
    let stale = |note| {
        Ok(IngestReport {
            stale: true,
            note: Some(note),
            ..Default::default()
        })
    };
    let missing = || stale("t3 statev2.sqlite not found".into());
    let Some(path) = t3_db_path else {
        return missing();
    };
    let path = match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return missing(),
        Err(e) => return stale(e.to_string()),
    };
    let cursor: Option<String> = state_conn
        .query_row(
            "SELECT value_json FROM meta WHERE key = 'trace_cursor'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let cursor = cursor
        .as_deref()
        .and_then(|value| serde_json::from_str::<Cursor>(value).ok())
        .unwrap_or_default();
    let open_task_ids: Vec<String> = {
        let mut stmt = state_conn.prepare(
            "SELECT t3_task_id FROM attempts
             WHERE status IN ('reserved', 'running') AND t3_task_id IS NOT NULL
             ORDER BY created_at DESC LIMIT 64",
        )?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut report = IngestReport::default();
    let batch = match read_trace(
        &path,
        &cursor,
        driver_thread_id,
        &open_task_ids,
        &mut report.schema_drift,
    ) {
        Ok(batch) => batch,
        Err(e) => return stale(e.to_string()),
    };
    report.subagents_seen = batch.subagents.iter().filter(|s| !s.reconcile_only).count();
    report.turns_seen = batch.turns.len();
    let mut tokens = HashMap::<&str, Tokens>::new();
    let mut counters = HashMap::<&str, (i64, i64)>::new();
    for turn in &batch.turns {
        let usage = Tokens::from_payload(&turn.payload);
        tokens.entry(&turn.thread).or_default().add(usage);
    }
    let driver_source: &[ProviderTurn] = if !batch.driver_turns.is_empty() {
        &batch.driver_turns
    } else {
        &batch.turns
    };
    let latest_driver_session: Option<&str> = driver_thread_id.and_then(|dtid| {
        driver_source
            .iter()
            .filter(|t| t.thread == dtid)
            .max_by_key(|t| (t.rowid, t.ordinal))
            .map(|t| t.provider_thread.as_str())
    });
    if let Some(ptid) = latest_driver_session.filter(|s| !s.is_empty()) {
        report.driver_provider_thread_id = Some(ptid.to_string());
    }
    let mut last_driver_key: Option<(i64, i64)> = None;
    for turn in driver_source {
        if Some(turn.thread.as_str()) != driver_thread_id {
            continue;
        }
        if let Some(active_ptid) = latest_driver_session
            && !active_ptid.is_empty()
            && !turn.provider_thread.is_empty()
            && turn.provider_thread != active_ptid
        {
            continue;
        }
        let usage = Tokens::from_payload(&turn.payload);
        report.driver_session_turns += 1;
        report.driver_cum_in_tok = report.driver_cum_in_tok.saturating_add(usage.input);
        let key = (turn.ordinal, turn.rowid);
        if usage.input > 0 && last_driver_key.is_none_or(|last| key > last) {
            report.driver_last_prompt_tok = usage.input;
            last_driver_key = Some(key);
        }
    }
    for item in &batch.items {
        let (big_stdout, policy_reread) = counters.entry(&item.thread).or_default();
        if item.kind == "command_execution" && item.payload.len() > 20_480 {
            *big_stdout += 1;
        }
        if matches!(item.kind.as_str(), "file_search" | "dynamic_tool")
            && [
                "CORE_PLAYBOOK.md",
                "MODEL_ROSTER",
                "ORCHESTRATOR.md",
                "STATE.md",
            ]
            .iter()
            .any(|name| item.payload.contains(name))
        {
            *policy_reread += 1;
        }
    }

    let tx = state_conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let repo_id: Option<String> = tx
        .query_row("SELECT value_json FROM meta WHERE key = 'repo_id'", [], |row| row.get::<_, String>(0))
        .ok()
        .and_then(|raw| serde_json::from_str::<String>(&raw).ok())
        .filter(|s| !s.is_empty());
    let mut updated = HashSet::<String>::new();
    for agent in &batch.subagents {
        let payload: Value = serde_json::from_str(&agent.payload).unwrap_or_default();
        let prompt_str = payload["prompt"].as_str().unwrap_or("");
        let repo_matches = match repo_id.as_deref() {
            Some(rid) => prompt_str.contains(rid) || prompt_str.contains(&format!("ltg-{}-", &rid[..rid.len().min(8)])),
            None => true,
        };
        let attempt_id = if repo_matches {
            attempt_marker(prompt_str)
        } else {
            None
        };
        let task = payload["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or(&agent.id);
        let child = payload["childThreadId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .or(agent.child.as_deref());
        let status = payload["status"].as_str().unwrap_or(&agent.status);
        let completed_at = payload["completedAt"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(agent.completed_at.as_deref())
            .map(str::to_owned)
            .unwrap_or_else(utc_now_iso);
        let mut statement = tx.prepare_cached(
            "UPDATE attempts
             SET t3_task_id = COALESCE(t3_task_id, ?1), t3_thread_id = COALESCE(t3_thread_id, ?2),
                 status = CASE
                     WHEN ?3 = 'running' AND status = 'reserved' THEN 'running'
                     WHEN ?3 = 'completed' AND status IN ('reserved', 'running') THEN 'closed'
                     WHEN ?3 IN ('failed', 'interrupted') AND status IN ('reserved', 'running') THEN 'infra_stall'
                     ELSE status END,
                 closed_at = CASE
                     WHEN ?3 = 'completed' AND status IN ('reserved', 'running') THEN COALESCE(closed_at, ?5)
                     ELSE closed_at END
             WHERE (id = ?4 OR t3_task_id = ?1)
               AND (t3_task_id IS NULL OR t3_task_id = ?1)
               AND (t3_thread_id IS NULL OR ?2 IS NULL OR t3_thread_id = ?2)
               AND (t3_task_id IS NULL OR (t3_thread_id IS NULL AND ?2 IS NOT NULL)
                    OR (?3 = 'running' AND status = 'reserved')
                    OR (?3 = 'completed' AND status IN ('reserved', 'running'))
                    OR (?3 IN ('failed', 'interrupted') AND status IN ('reserved', 'running')))
             RETURNING id",
        )?;
        for id in statement.query_map(params![task, child, status, attempt_id, completed_at], |row| row.get(0))? {
            updated.insert(id?);
        }
    }
    {
        let mut write_tokens = tx.prepare_cached(
            "UPDATE attempts SET uncached_in_tok = ?2, cached_in_tok = ?3, billed_out_tok = ?4, cw_tok = ?5
             WHERE t3_thread_id = ?1 AND (uncached_in_tok, cached_in_tok, billed_out_tok, cw_tok) <> (?2, ?3, ?4, ?5)
             RETURNING id",
        )?;
        for (thread, total) in tokens {
            for id in write_tokens.query_map(
                params![
                    thread,
                    total.uncached,
                    total.cached,
                    total.output,
                    total.weighted
                ],
                |row| row.get(0),
            )? {
                updated.insert(id?);
            }
        }
        let mut write_counts = tx.prepare_cached(
            "UPDATE attempts SET big_stdout_cnt = ?2, policy_reread_cnt = ?3
             WHERE t3_thread_id = ?1 AND (big_stdout_cnt, policy_reread_cnt) <> (?2, ?3) RETURNING id",
        )?;
        for (thread, (big_stdout, policy_reread)) in counters {
            for id in write_counts
                .query_map(params![thread, big_stdout, policy_reread], |row| row.get(0))?
            {
                updated.insert(id?);
            }
        }
    }
    if let Some(last) = batch.subagents.iter().rfind(|a| !a.reconcile_only) {
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value_json, updated_at) VALUES ('trace_cursor', ?1, ?2)",
            params![serde_json::to_string(&last.cursor)?, utc_now_iso()],
        )?;
    }
    tx.commit()?;
    report.attempts_updated = updated.len();
    Ok(report)
}

pub fn percent_encode_sqlite_ro_uri(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(&path)
        .replace('\\', "/");
    let mut uri = String::from("file:///");
    for b in path.trim_start_matches('/').bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            uri.push(char::from(b));
        } else {
            write!(uri, "%{b:02X}").expect("writing to String cannot fail");
        }
    }
    uri.push_str("?mode=ro");
    uri
}

#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    timestamp: String,
    rowid: i64,
}

struct Subagent {
    id: String,
    child: Option<String>,
    status: String,
    completed_at: Option<String>,
    payload: String,
    cursor: Cursor,
    reconcile_only: bool,
}

struct ProviderTurn {
    rowid: i64,
    thread: String,
    provider_thread: String,
    ordinal: i64,
    payload: String,
}

struct TurnItem {
    thread: String,
    kind: String,
    payload: String,
}

#[derive(Default)]
struct TraceBatch {
    subagents: Vec<Subagent>,
    turns: Vec<ProviderTurn>,
    driver_turns: Vec<ProviderTurn>,
    items: Vec<TurnItem>,
}

fn read_trace(
    path: &Path,
    cursor: &Cursor,
    driver_thread_id: Option<&str>,
    open_task_ids: &[String],
    drift: &mut Vec<String>,
) -> rusqlite::Result<TraceBatch> {
    let conn = Connection::open_with_flags(
        percent_encode_sqlite_ro_uri(path),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 2000;")?;
    let mut batch = TraceBatch::default();
    if has_columns(
        &conn,
        SUBAGENTS,
        &[
            "subagent_id",
            "thread_id",
            "child_thread_id",
            "status",
            "updated_at",
            "completed_at",
            "provider_instance_id",
            "payload_json",
        ],
        drift,
    )? {
        let mut stmt = conn.prepare(
            "SELECT subagent_id, child_thread_id, COALESCE(status, ''), completed_at, COALESCE(payload_json, ''),
                    CAST(COALESCE(updated_at, '') AS TEXT), rowid
             FROM orchestration_v2_projection_subagents
             WHERE (CAST(COALESCE(updated_at, '') AS TEXT), rowid) > (?1, ?2)
             ORDER BY CAST(COALESCE(updated_at, '') AS TEXT) ASC, rowid ASC LIMIT 500",
        )?;
        batch.subagents = stmt
            .query_map(params![cursor.timestamp, cursor.rowid], |row| {
                Ok(Subagent {
                    id: row.get(0)?,
                    child: row.get(1)?,
                    status: row.get(2)?,
                    completed_at: row.get(3)?,
                    payload: row.get(4)?,
                    cursor: Cursor {
                        timestamp: row.get(5)?,
                        rowid: row.get(6)?,
                    },
                    reconcile_only: false,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let seen_ids: HashSet<String> = batch.subagents.iter().map(|s| s.id.clone()).collect();
        if !open_task_ids.is_empty() {
            let mut by_id = conn.prepare(
                "SELECT subagent_id, child_thread_id, COALESCE(status, ''), completed_at, COALESCE(payload_json, ''),
                        CAST(COALESCE(updated_at, '') AS TEXT), rowid
                 FROM orchestration_v2_projection_subagents
                 WHERE subagent_id = ?1 LIMIT 1",
            )?;
            for tid in open_task_ids {
                if seen_ids.contains(tid) {
                    continue;
                }
                if let Some(row) = by_id
                    .query_row(params![tid], |row| {
                        Ok(Subagent {
                            id: row.get(0)?,
                            child: row.get(1)?,
                            status: row.get(2)?,
                            completed_at: row.get(3)?,
                            payload: row.get(4)?,
                            cursor: Cursor {
                                timestamp: row.get(5)?,
                                rowid: row.get(6)?,
                            },
                            reconcile_only: true,
                        })
                    })
                    .optional()?
                {
                    batch.subagents.push(row);
                }
            }
        }
    }
    if has_columns(
        &conn,
        TURNS,
        &[
            "provider_turn_id",
            "thread_id",
            "ordinal",
            "status",
            "completed_at",
            "payload_json",
        ],
        drift,
    )? {
        let mut ptid_probe = Vec::new();
        let has_ptid = has_columns(&conn, TURNS, &["provider_thread_id"], &mut ptid_probe)?;
        let ptid_expr = if has_ptid {
            "COALESCE(provider_thread_id, '')"
        } else {
            "''"
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid, thread_id, {ptid_expr}, ordinal, COALESCE(payload_json, '')
             FROM orchestration_v2_projection_provider_turns ORDER BY rowid DESC LIMIT 500"
        ))?;
        batch.turns = stmt
            .query_map([], |row| {
                Ok(ProviderTurn {
                    rowid: row.get(0)?,
                    thread: row.get(1)?,
                    provider_thread: row.get(2)?,
                    ordinal: row.get(3)?,
                    payload: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if let Some(dtid) = driver_thread_id {
            let mut dstmt = conn.prepare(&format!(
                "SELECT rowid, thread_id, {ptid_expr}, ordinal, COALESCE(payload_json, '')
                 FROM orchestration_v2_projection_provider_turns
                 WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 200"
            ))?;
            batch.driver_turns = dstmt
                .query_map(params![dtid], |row| {
                    Ok(ProviderTurn {
                        rowid: row.get(0)?,
                        thread: row.get(1)?,
                        provider_thread: row.get(2)?,
                        ordinal: row.get(3)?,
                        payload: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
    }
    if has_columns(
        &conn,
        ITEMS,
        &[
            "turn_item_id",
            "thread_id",
            "type",
            "status",
            "updated_at",
            "payload_json",
        ],
        drift,
    )? {
        let mut stmt = conn.prepare(
            "SELECT thread_id, type, COALESCE(payload_json, '')
             FROM orchestration_v2_projection_turn_items ORDER BY rowid DESC LIMIT 500",
        )?;
        batch.items = stmt
            .query_map([], |row| {
                Ok(TurnItem {
                    thread: row.get(0)?,
                    kind: row.get(1)?,
                    payload: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(batch)
}

fn has_columns(
    conn: &Connection,
    table: &str,
    expected: &[&str],
    drift: &mut Vec<String>,
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns: HashSet<String> = stmt
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<_>>()?;
    let before = drift.len();
    if columns.is_empty() {
        drift.push(format!("{table}: missing table"));
    } else {
        for column in expected.iter().filter(|column| !columns.contains(**column)) {
            drift.push(format!("{table}.{column}: missing column"));
        }
    }
    Ok(drift.len() == before)
}

fn attempt_marker(prompt: &str) -> Option<&str> {
    prompt.split("[ltg:").skip(1).find_map(|suffix| {
        let (id, _) = suffix.split_once(']')?;
        is_valid_id(id).then_some(id)
    })
}

#[derive(Default)]
struct Tokens {
    input: i64,
    uncached: i64,
    cached: i64,
    output: i64,
    weighted: i64,
}

impl Tokens {
    fn add(&mut self, other: Self) {
        self.uncached = self.uncached.saturating_add(other.uncached);
        self.cached = self.cached.saturating_add(other.cached);
        self.output = self.output.saturating_add(other.output);
        self.weighted = self.weighted.saturating_add(other.weighted);
    }

    fn from_payload(payload: &str) -> Self {
        let payload: Value = serde_json::from_str(payload).unwrap_or_default();
        let usage = payload
            .get("tokenUsage")
            .filter(|value| value.is_object())
            .or_else(|| payload.get("turnTokenUsage"))
            .unwrap_or(&Value::Null);
        let token = |key: &str| usage[key].as_i64().unwrap_or_default().max(0);
        let input = token("inputTokens");
        let cached = token("cachedInputTokens");
        let uncached = input.saturating_sub(cached).max(0);
        let output = token("outputTokens")
            .max(token("reasoningOutputTokens"))
            .max(token("reasoningTokens"));
        let weighted = uncached
            .saturating_add(cached / 10)
            .saturating_add(output.saturating_mul(5));
        Self {
            input,
            uncached,
            cached,
            output,
            weighted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture {
        temp: PathBuf,
        path: PathBuf,
        state: Connection,
    }

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let temp = std::env::temp_dir().join(format!(
                "ltg-trace-{}-{}-{}",
                std::process::id(),
                crate::common::unix_now_ms(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&temp).unwrap();
            let path = temp.join("日本語 #% test.sqlite");
            let state = Connection::open_in_memory().unwrap();
            state.execute_batch(crate::common::SCHEMA_SQL).unwrap();
            Self { temp, path, state }
        }

        fn attempt(&self, id: &str, status: &str) {
            self.state.execute(
                "INSERT INTO attempts (id,epoch,generation,client_request_id,kind,underlying_vendor,
                    provider_instance,model,effort_key,effort_value,quota_pools_json,
                    isolation,base_oid,title,objective,status,created_at)
                 VALUES (?1,1,1,?1,'edit','openai','codex','test','effort','low','[]',
                    'worktree','base','title','objective',?2,'2026-05-01T00:00:00Z')",
                params![id, status],
            ).unwrap();
        }

        fn open_fixture_source(&self) -> Connection {
            let conn = Connection::open(&self.path).unwrap();
            conn.execute_batch(
                "CREATE TABLE orchestration_v2_projection_subagents (
                     subagent_id TEXT PRIMARY KEY, thread_id TEXT, child_thread_id TEXT, status TEXT,
                     updated_at TEXT, completed_at TEXT, provider_instance_id TEXT, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_provider_turns (
                     provider_turn_id TEXT PRIMARY KEY, thread_id TEXT, ordinal INTEGER, status TEXT,
                     completed_at TEXT, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_turn_items (
                     turn_item_id TEXT PRIMARY KEY, thread_id TEXT, type TEXT, status TEXT,
                     updated_at TEXT, payload_json TEXT);
                 CREATE TABLE scheduled_tasks (decoy TEXT);",
            ).unwrap();
            conn
        }

        fn ingest(&mut self) -> IngestReport {
            ingest_t3_trace(&mut self.state, Some(&self.path), Some("driver")).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.temp);
        }
    }

    #[test]
    fn sqlite_uri_percent_encodes_reserved_bytes_and_japanese() {
        let uri = percent_encode_sqlite_ro_uri(Path::new(r"\\?\C:\dir\日本 語#?%+_~-.db"));
        assert_eq!(
            uri,
            "file:///C:/dir/%E6%97%A5%E6%9C%AC%20%E8%AA%9E%23%3F%25%2B_~-.db?mode=ro"
        );
        assert!(!uri.contains("immutable=1"));
    }

    #[test]
    fn ingests_owned_projection_rows_idempotently_and_keeps_terminal_status() {
        let mut fx = Fixture::new();
        fx.attempt("a0001", "reserved");
        fx.attempt("a0002", "landed");
        let source = fx.open_fixture_source();
        for (attempt, task, child, status) in [
            ("a0001", "task-1", "child", "running"),
            ("a0002", "task-2", "child-2", "failed"),
        ] {
            let payload = json!({
                "id": task, "title": "fixture", "prompt": format!("start [ltg:{attempt}] work"),
                "childThreadId": child, "providerInstanceId": "codex", "status": status
            });
            source
                .execute(
                    "INSERT INTO orchestration_v2_projection_subagents VALUES
                    (?1, 'driver', NULL, ?2, '2026-05-01T12:00:00Z', NULL, 'codex', ?3)",
                    params![task, status, payload.to_string()],
                )
                .unwrap();
        }
        for (id, thread, ordinal, payload) in [
            (
                "turn-1",
                "child",
                1,
                json!({"tokenUsage": {
                    "inputTokens": 100, "cachedInputTokens": 40, "outputTokens": 20,
                    "reasoningOutputTokens": 12, "usedTokens": 120
                }}),
            ),
            (
                "turn-2",
                "child",
                2,
                json!({"turnTokenUsage": {
                    "inputTokens": 50, "cachedInputTokens": 10, "outputTokens": 2,
                    "reasoningOutputTokens": 5
                }}),
            ),
            (
                "turn-3",
                "driver",
                2,
                json!({"tokenUsage": {"inputTokens": 60}}),
            ),
            (
                "turn-4",
                "driver",
                1,
                json!({"tokenUsage": {"inputTokens": 25}}),
            ),
        ] {
            source.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns VALUES (?1,?2,?3,'completed',NULL,?4)",
                params![id, thread, ordinal, payload.to_string()],
            ).unwrap();
        }
        for (id, kind, payload) in [
            (
                "exec-1",
                "command_execution",
                json!({"output": "x".repeat(20_481)}),
            ),
            ("exec-2", "command_execution", json!({"output": "short"})),
            ("search", "file_search", json!({"file": "CORE_PLAYBOOK.md"})),
            (
                "tool",
                "dynamic_tool",
                json!({"file": "notes/MODEL_ROSTER"}),
            ),
        ] {
            source.execute(
                "INSERT INTO orchestration_v2_projection_turn_items VALUES (?1,'child',?2,'completed',NULL,?3)",
                params![id, kind, payload.to_string()],
            ).unwrap();
        }
        drop(source);

        let report = fx.ingest();
        assert!(!report.stale, "{report:?}");
        assert!(report.schema_drift.is_empty());
        assert_eq!(
            (
                report.subagents_seen,
                report.turns_seen,
                report.attempts_updated
            ),
            (2, 4, 2)
        );
        assert_eq!(
            (
                report.driver_session_turns,
                report.driver_last_prompt_tok,
                report.driver_cum_in_tok
            ),
            (2, 60, 85)
        );
        let read_attempt =
            |conn: &Connection, id| {
                conn.query_row(
            "SELECT t3_task_id, t3_thread_id, status, cw_tok, uncached_in_tok, cached_in_tok,
                    billed_out_tok, big_stdout_cnt, policy_reread_cnt FROM attempts WHERE id = ?1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?, r.get::<_, i64>(7)?, r.get::<_, i64>(8)?)),
        ).unwrap()
            };
        assert_eq!(
            read_attempt(&fx.state, "a0001"),
            (
                "task-1".into(),
                "child".into(),
                "running".into(),
                230,
                100,
                50,
                25,
                1,
                2,
            )
        );
        assert_eq!(read_attempt(&fx.state, "a0002").2, "landed");
        let cursor: String = fx
            .state
            .query_row(
                "SELECT value_json FROM meta WHERE key = 'trace_cursor'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Cursor>(&cursor).unwrap().timestamp,
            "2026-05-01T12:00:00Z"
        );
        let repeated = fx.ingest();
        assert_eq!((repeated.subagents_seen, repeated.attempts_updated), (0, 0));

        let source = Connection::open(&fx.path).unwrap();
        source
            .execute(
                "UPDATE orchestration_v2_projection_subagents
             SET status = 'interrupted', updated_at = '2026-05-01T12:00:01Z', payload_json = NULL
             WHERE subagent_id = 'task-1'",
                [],
            )
            .unwrap();
        drop(source);
        assert_eq!(fx.ingest().attempts_updated, 1);
        assert_eq!(read_attempt(&fx.state, "a0001").2, "infra_stall");
    }

    #[test]
    fn pages_across_identical_cursor_timestamps() {
        let mut fx = Fixture::new();
        let source = fx.open_fixture_source();
        source.execute_batch(
            "WITH RECURSIVE numbers(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM numbers WHERE n < 501)
             INSERT INTO orchestration_v2_projection_subagents (subagent_id, updated_at)
             SELECT CAST(n AS TEXT), '2026-05-01T12:00:00Z' FROM numbers;",
        ).unwrap();
        drop(source);
        assert_eq!(fx.ingest().subagents_seen, 500);
        assert_eq!(fx.ingest().subagents_seen, 1);
        assert_eq!(fx.ingest().subagents_seen, 0);
    }

    #[test]
    fn handles_missing_drifted_and_unreadable_sources() {
        let mut fx = Fixture::new();
        assert!(ingest_t3_trace(&mut fx.state, None, None).unwrap().stale);
        assert_eq!(
            fx.ingest().note.as_deref(),
            Some("t3 statev2.sqlite not found")
        );
        std::fs::write(&fx.path, "not SQLite").unwrap();
        assert!(fx.ingest().stale);
        std::fs::remove_file(&fx.path).unwrap();
        let source = fx.open_fixture_source();
        source
            .execute_batch(
                "ALTER TABLE orchestration_v2_projection_subagents DROP COLUMN payload_json;
             DROP TABLE orchestration_v2_projection_turn_items;
             INSERT INTO orchestration_v2_projection_provider_turns
                 VALUES ('turn','driver',1,'completed',NULL,'{}');",
            )
            .unwrap();
        drop(source);
        let report = fx.ingest();
        assert!(!report.stale);
        assert_eq!(report.turns_seen, 1);
        assert_eq!(
            report.schema_drift,
            [
                format!("{SUBAGENTS}.payload_json: missing column"),
                format!("{ITEMS}: missing table"),
            ]
        );
    }

    #[test]
    fn scopes_driver_session_by_provider_thread_and_skips_inflight_zero_usage() {
        let mut fx = Fixture::new();
        let source = fx.open_fixture_source();
        source
            .execute_batch(
                "ALTER TABLE orchestration_v2_projection_provider_turns ADD COLUMN provider_thread_id TEXT;",
            )
            .unwrap();
        // Old rolled-out session (10M tokens)
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t1', 'driver', 'pt-old', 1, 'completed', '2026-05-01T10:00:00Z', ?1)",
                params![json!({"turnTokenUsage":{"inputTokens":10_000_000,"cachedInputTokens":9_000_000,"outputTokens":1000}}).to_string()],
            )
            .unwrap();
        // New freshContext session: turn 1 completed (50K), turn 2 still running (0 usage)
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t2', 'driver', 'pt-new', 1, 'completed', '2026-05-01T11:00:00Z', ?1)",
                params![json!({"turnTokenUsage":{"inputTokens":50_000,"cachedInputTokens":40_000,"outputTokens":500,"reasoningTokens":200}}).to_string()],
            )
            .unwrap();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t3', 'driver', 'pt-new', 2, 'running', NULL, '{}')",
                [],
            )
            .unwrap();
        drop(source);

        let report = fx.ingest();
        assert_eq!(report.driver_provider_thread_id.as_deref(), Some("pt-new"));
        assert_eq!(report.driver_session_turns, 2);
        assert_eq!(report.driver_cum_in_tok, 50_000);
        assert_eq!(report.driver_last_prompt_tok, 50_000);
    }

    #[test]
    fn auto_closes_completed_subagent_even_past_cursor() {
        let mut fx = Fixture::new();
        fx.attempt("a0012", "reserved");
        let status_of = |conn: &Connection, id: &str| -> String {
            conn.query_row("SELECT status FROM attempts WHERE id = ?1", params![id], |r| r.get(0)).unwrap()
        };
        let source = fx.open_fixture_source();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_subagents
                 (subagent_id, thread_id, child_thread_id, status, updated_at, completed_at, provider_instance_id, payload_json)
                 VALUES ('task-12', 'driver', 'child-12', 'running', '2026-05-01T12:00:00Z', NULL, 'antigravity', ?1)",
                params![json!({"prompt":"[ltg:a0012] work","status":"running"}).to_string()],
            )
            .unwrap();
        drop(source);
        assert_eq!(fx.ingest().attempts_updated, 1);
        assert_eq!(status_of(&fx.state, "a0012"), "running");

        // Mark completed WITHOUT advancing updated_at past cursor (simulates upgrading ltg.exe mid-flight)
        let source = Connection::open(&fx.path).unwrap();
        source
            .execute(
                "UPDATE orchestration_v2_projection_subagents
                 SET status = 'completed', completed_at = '2026-05-01T12:05:00Z', payload_json = ?1
                 WHERE subagent_id = 'task-12'",
                params![json!({"prompt":"[ltg:a0012] work","status":"completed","completedAt":"2026-05-01T12:05:00Z"}).to_string()],
            )
            .unwrap();
        drop(source);

        assert_eq!(fx.ingest().attempts_updated, 1);
        assert_eq!(status_of(&fx.state, "a0012"), "closed");
    }
}
