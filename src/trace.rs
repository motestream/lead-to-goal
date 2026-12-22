use crate::common::{LtgResult, is_valid_id, parse_iso_to_epoch_secs, utc_now_iso};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;

const SUBAGENTS: &str = "orchestration_v2_projection_subagents";
const TURNS: &str = "orchestration_v2_projection_provider_turns";
const ITEMS: &str = "orchestration_v2_projection_turn_items";
const PROVIDER_THREADS: &str = "orchestration_v2_projection_provider_threads";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IngestReport {
    pub stale: bool,
    pub schema_drift: Vec<String>,
    pub subagents_seen: usize,
    pub turns_seen: usize,
    pub attempts_updated: usize,
    pub driver_session_turns: i64,
    pub driver_last_prompt_tok: i64,
    #[serde(default)]
    pub prompt_known: bool,
    pub driver_cum_in_tok: i64,
    #[serde(default)]
    pub driver_cum_uncached_in_tok: i64,
    #[serde(default)]
    pub driver_cache_unknown_turns: i64,
    #[serde(default)]
    pub driver_provider_thread_id: Option<String>,
    pub note: Option<String>,
}

impl IngestReport {
    fn add_driver_usage(&mut self, usage: &Tokens) {
        self.driver_session_turns += 1;
        if let Some(input) = usage.input {
            self.driver_cum_in_tok = self.driver_cum_in_tok.saturating_add(input);
            if let Some(cached) = usage.cached {
                self.driver_cum_uncached_in_tok = self.driver_cum_uncached_in_tok
                    .saturating_add(input - cached.min(input));
            } else if input > 0 {
                // Without a cache breakdown the prompt snapshot remains authoritative.
                self.driver_cache_unknown_turns += 1;
            }
        }
    }
}

/// End-of-turn advice must not advance trace cursors, reconcile tasks or change fences.
pub fn driver_snapshot(path: &Path, thread: &str, session: &str) -> Option<IngestReport> {
    if thread.is_empty() || session.is_empty() {
        return None;
    }
    let conn = Connection::open_with_flags(
        percent_encode_sqlite_ro_uri(&path.canonicalize().ok()?),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ).ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(100)).ok()?;
    let mut stmt = conn.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_provider_turns
         WHERE thread_id=?1 AND provider_thread_id=?2 AND ?2=(
            SELECT provider_thread_id FROM orchestration_v2_projection_provider_turns
            WHERE thread_id=?1 ORDER BY rowid DESC LIMIT 1)
         ORDER BY ordinal DESC, rowid DESC"
    ).ok()?;
    let mut rows = stmt.query(params![thread, session]).ok()?;
    let mut report = IngestReport::default();
    while let Some(row) = rows.next().ok()? {
        let payload: Option<String> = row.get(0).ok()?;
        let usage = Tokens::from_payload(payload.as_deref().unwrap_or_default());
        report.add_driver_usage(&usage);
        if !report.prompt_known && let Some(n) = usage.prompt.filter(|n| *n > 0) {
            report.driver_last_prompt_tok = n;
            report.prompt_known = true;
        }
    }
    if !report.prompt_known
        && report.driver_session_turns > 0
        && let Some(tokens) = provider_thread_context_tokens(&conn, thread, session)
    {
        report.driver_last_prompt_tok = tokens;
        report.prompt_known = true;
    }
    (report.prompt_known || report.driver_cum_uncached_in_tok > 0).then_some(report)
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
            "SELECT a.t3_task_id FROM attempts a LEFT JOIN evidence e ON e.attempt_id=a.id
             WHERE a.t3_task_id IS NOT NULL AND COALESCE(e.host,'t3')='t3' AND
             (a.status IN ('reserved', 'running') OR json_extract(e.receipt_json,'$.terminal') IS NOT 1)
             ORDER BY a.created_at DESC",
        )?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let children=state_conn.prepare("SELECT t3_thread_id FROM attempts WHERE t3_thread_id IS NOT NULL AND t3_task_id IS NOT NULL")?
        .query_map([],|row| row.get::<_,String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?;
    let repo_id =
        crate::db::get_meta(state_conn, "repo_id")?.and_then(|v| v.as_str().map(str::to_string));
    let mut report = IngestReport::default();
    let batch = match read_trace(
        &path,
        &cursor,
        driver_thread_id,
        &open_task_ids,
        children,
        repo_id.as_deref(),
        &mut report.schema_drift,
    ) {
        Ok(batch) => batch,
        Err(e) => return stale(e.to_string()),
    };
    report.subagents_seen = batch.subagents.iter().filter(|s| !s.reconcile_only).count();
    report.turns_seen = batch.turns.len();
    let driver_source = &batch.turns;
    let latest_driver_session = latest_driver_session(driver_source, driver_thread_id);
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
        report.add_driver_usage(&usage);
        let key = (turn.ordinal, turn.rowid);
        if let Some(prompt) = usage.prompt.filter(|n| *n > 0)
            && last_driver_key.is_none_or(|last| key > last)
        {
            report.driver_last_prompt_tok = prompt;
            report.prompt_known = true;
            last_driver_key = Some(key);
        }
    }
    if !report.prompt_known
        && let Some(tokens) = batch.driver_context_tokens.filter(|n| *n > 0)
    {
        report.driver_last_prompt_tok = tokens;
        report.prompt_known = true;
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
    // Host evidence is separate from the requested route. Never copy prompts or results.
    for agent in &batch.subagents {
        let payload: Value = serde_json::from_str(&agent.payload).unwrap_or_default();
        let model = &payload["modelSelection"];
        let task = payload["id"].as_str().unwrap_or(&agent.id);
        let actual = payload["status"].as_str().unwrap_or(&agent.status);
        let owned:Option<(String,String,String,String,String)>=tx.query_row(
            "SELECT id,provider_instance,model,effort_key,effort_value FROM attempts WHERE t3_task_id=?1",
            [task],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
        let Some((id, provider, expected, key, effort)) = owned else {
            continue;
        };
        let actual_provider = model["instanceId"]
            .as_str()
            .or_else(|| payload["providerInstanceId"].as_str());
        let actual_model = model["model"]
            .as_str()
            .or_else(|| payload["model"].as_str());
        let actual_effort = model["options"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["id"] == key)
            .and_then(|o| o["value"].as_str());
        let mismatch = actual_provider.is_some_and(|v| v != provider)
            || actual_model.is_some_and(|v| v != expected)
            || actual_effort.is_some_and(|v| v != effort);
        let mut receipt = serde_json::json!({"task_id":task,"host_status":actual,"terminal":matches!(actual,"completed"|"failed"|"interrupted"|"cancelled"),
            "observed_provider":actual_provider,"observed_model":actual_model,"observed_effort":actual_effort,"mismatch":mismatch});
        receipt.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        tx.execute("INSERT INTO evidence(attempt_id,host,receipt_json) VALUES(?1,'t3',?2) ON CONFLICT(attempt_id)
          DO UPDATE SET receipt_json=json_patch(COALESCE(receipt_json,'{}'),excluded.receipt_json) WHERE COALESCE(host,'t3')='t3'",params![id,receipt.to_string()])?;
    }
    let mut owned=tx.prepare("SELECT t3_thread_id FROM attempts WHERE t3_thread_id IS NOT NULL AND t3_task_id IS NOT NULL")?
        .query_map([],|row|row.get::<_,String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?;
    if let Some(d) = driver_thread_id {
        owned.insert(d.to_string());
    }
    let now = utc_now_iso();
    let mut affected = HashSet::new();
    for t in &batch.turns {
        if !owned.contains(&t.thread) {
            continue;
        }
        let v = Tokens::from_payload(&t.payload);
        let changed=tx.prepare_cached("INSERT INTO turn_usage(host,thread_id,turn_id,driver,session_id,prompt_tok,input_tok,cached_tok,cache_write_tok,output_tok,cw_tok,context_limit,finished_at,measured_at)
        VALUES('t3',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
        ON CONFLICT(host,thread_id,turn_id) DO UPDATE SET prompt_tok=excluded.prompt_tok,input_tok=excluded.input_tok,cached_tok=excluded.cached_tok,
        cache_write_tok=excluded.cache_write_tok,output_tok=excluded.output_tok,cw_tok=excluded.cw_tok,context_limit=excluded.context_limit,finished_at=excluded.finished_at,measured_at=excluded.measured_at
        WHERE (excluded.input_tok IS NOT NULL OR input_tok IS NULL)
        AND (prompt_tok,input_tok,cached_tok,cache_write_tok,output_tok,context_limit,finished_at) IS NOT
        (excluded.prompt_tok,excluded.input_tok,excluded.cached_tok,excluded.cache_write_tok,excluded.output_tok,excluded.context_limit,excluded.finished_at)")?
        .execute(params![t.thread,t.id,Some(t.thread.as_str())==driver_thread_id,t.provider_thread,v.prompt,v.input,v.cached,v.created,v.output,v.weighted,v.limit,t.finished,now])?;
        if changed > 0 {
            affected.insert(t.thread.clone());
        }
    }
    for item in &batch.items {
        if !owned.contains(&item.thread) {
            continue;
        }
        let changed=tx.prepare_cached("INSERT INTO tool_usage VALUES('t3',?1,?2,?3,?4)
          ON CONFLICT(host,thread_id,item_id) DO UPDATE SET big=excluded.big,reread=excluded.reread WHERE big!=excluded.big OR reread!=excluded.reread")?
          .execute(params![item.thread,item.id,item.big,item.reread])?;
        if changed > 0 {
            affected.insert(item.thread.clone());
        }
    }
    for thread in affected {
        let mut stmt=tx.prepare_cached("UPDATE attempts SET
          (uncached_in_tok,cached_in_tok,cache_create_tok,billed_out_tok,cw_tok)=(SELECT COALESCE(SUM(MAX(input_tok-COALESCE(cached_tok,0),0)),0),COALESCE(SUM(cached_tok),0),COALESCE(SUM(cache_write_tok),0),COALESCE(SUM(output_tok),0),COALESCE(SUM(cw_tok),0) FROM turn_usage WHERE host='t3' AND thread_id=?1),
          (tool_calls,big_stdout_cnt,policy_reread_cnt)=(SELECT COUNT(*),COALESCE(SUM(big),0),COALESCE(SUM(reread),0) FROM tool_usage WHERE host='t3' AND thread_id=?1)
          WHERE t3_thread_id=?1 RETURNING id")?;
        for id in stmt.query_map([thread], |r| r.get::<_, String>(0))? {
            updated.insert(id?);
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

/// The latest unfiltered `orchestrator_capabilities` result T3 recorded in this thread, with the
/// time T3 returned it. Drivers retype several kilobytes into `capabilities_json` and corrupt
/// model ids, so the host's own record outranks their copy.
pub fn recorded_t3_capabilities(t3_db: Option<&Path>, thread: Option<&str>) -> Option<(Value, u64)> {
    let db = Connection::open_with_flags(
        t3_db?,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    db.busy_timeout(std::time::Duration::from_secs(2)).ok()?;
    let mut stmt = db
        .prepare(&format!(
            "SELECT updated_at, payload_json FROM {ITEMS} WHERE thread_id=?1 AND type='dynamic_tool'
             AND status='completed' AND payload_json LIKE '%orchestrator_capabilities%'
             ORDER BY ordinal DESC"
        ))
        .ok()?;
    let mut rows = stmt.query([thread?]).ok()?;
    while let Ok(Some(row)) = rows.next() {
        let (Ok(at), Ok(raw)) = (row.get::<_, String>(0), row.get::<_, String>(1)) else { continue };
        let Ok(item) = serde_json::from_str::<Value>(&raw) else { continue };
        // A search result or another machine's list is not this host's inventory.
        if !item["toolName"].as_str().is_some_and(|n| n.ends_with("orchestrator_capabilities"))
            || ["search", "environmentId"].iter().any(|k| item["input"][k].as_str().is_some_and(|v| !v.is_empty()))
        {
            continue;
        }
        if let (Some(caps), Some(at)) = (provider_list(&item["output"]), parse_iso_to_epoch_secs(&at)) {
            return Some((caps, at));
        }
    }
    None
}

/// Unwrap the result shapes of the different providers: an object, JSON text or MCP content.
fn provider_list(output: &Value) -> Option<Value> {
    match output {
        Value::String(text) => provider_list(&serde_json::from_str(text).ok()?),
        Value::Array(parts) => parts.iter().find_map(provider_list),
        Value::Object(map) if map.get("providers").is_some_and(Value::is_array) => Some(output.clone()),
        Value::Object(map) => ["structuredContent", "content", "text", "result"]
            .iter()
            .find_map(|k| provider_list(map.get(*k)?)),
        _ => None,
    }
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
    id: String,
    finished: Option<String>,
    rowid: i64,
    thread: String,
    provider_thread: String,
    ordinal: i64,
    payload: String,
}

struct TurnItem {
    thread: String,
    id: String,
    big: bool,
    reread: bool,
}

#[derive(Default)]
struct TraceBatch {
    subagents: Vec<Subagent>,
    turns: Vec<ProviderTurn>,
    driver_context_tokens: Option<i64>,
    items: Vec<TurnItem>,
}

fn latest_driver_session<'a>(
    turns: &'a [ProviderTurn],
    driver_thread_id: Option<&str>,
) -> Option<&'a str> {
    let dtid = driver_thread_id?;
    turns
        .iter()
        .filter(|t| t.thread == dtid)
        .max_by_key(|t| (t.rowid, t.ordinal))
        .map(|t| t.provider_thread.as_str())
}

fn context_usage_tokens(payload: &str) -> Option<i64> {
    let data: Value = serde_json::from_str(payload).ok()?;
    let ctx = &data["contextUsage"];
    ctx["inputTokens"]
        .as_i64()
        .or_else(|| ctx["usedTokens"].as_i64())
        .filter(|n| *n > 0)
}

/// Optional fallback for providers (e.g. Antigravity) that report current context size
/// on the provider-thread projection instead of per-turn `tokenUsage`.
fn provider_thread_context_tokens(
    conn: &Connection,
    thread_id: &str,
    provider_thread_id: &str,
) -> Option<i64> {
    if thread_id.is_empty() || provider_thread_id.is_empty() {
        return None;
    }
    let mut stmt = conn
        .prepare(&format!(
            "SELECT payload_json FROM {PROVIDER_THREADS}
             WHERE thread_id = ?1 AND provider_thread_id = ?2
             LIMIT 1"
        ))
        .ok()?;
    let payload: Option<String> = stmt
        .query_row(params![thread_id, provider_thread_id], |row| row.get(0))
        .optional()
        .ok()??;
    context_usage_tokens(payload.as_deref()?)
}

fn read_trace(
    path: &Path,
    cursor: &Cursor,
    driver_thread_id: Option<&str>,
    open_task_ids: &[String],
    mut threads: HashSet<String>,
    repo_id: Option<&str>,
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
    if let Some(id) = driver_thread_id {
        threads.insert(id.into());
    }
    for agent in &batch.subagents {
        if repo_id.is_some_and(|rid| {
            !agent.payload.contains(rid)
                && !agent
                    .payload
                    .contains(&format!("ltg-{}-", &rid[..rid.len().min(8)]))
        }) && !open_task_ids.contains(&agent.id)
        {
            continue;
        }
        if let Some(id) = &agent.child {
            threads.insert(id.clone());
        }
        if let Ok(payload) = serde_json::from_str::<Value>(&agent.payload)
            && let Some(id) = payload["childThreadId"].as_str()
        {
            threads.insert(id.to_owned());
        }
    }
    let scope = serde_json::to_string(&threads).unwrap_or_default();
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
            "SELECT rowid, thread_id, {ptid_expr}, ordinal, COALESCE(payload_json,''), provider_turn_id, completed_at
             FROM orchestration_v2_projection_provider_turns WHERE thread_id IN (SELECT value FROM json_each(?1))"
        ))?;
        batch.turns = stmt
            .query_map([&scope], |row| {
                Ok(ProviderTurn {
                    rowid: row.get(0)?,
                    thread: row.get(1)?,
                    provider_thread: row.get(2)?,
                    ordinal: row.get(3)?,
                    payload: row.get(4)?,
                    id: row.get(5)?,
                    finished: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if let Some(dtid) = driver_thread_id
            && let Some(ptid) = latest_driver_session(&batch.turns, Some(dtid))
        {
            batch.driver_context_tokens = provider_thread_context_tokens(&conn, dtid, ptid);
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
            "SELECT thread_id,turn_item_id,
             type='command_execution' AND length(CAST(COALESCE(payload_json,'') AS BLOB))>20480,
             type IN ('file_search','dynamic_tool') AND COALESCE((instr(payload_json,'CORE_PLAYBOOK.md') OR instr(payload_json,'MODEL_ROSTER') OR instr(payload_json,'ORCHESTRATOR.md') OR instr(payload_json,'STATE.md')),0)
             FROM orchestration_v2_projection_turn_items WHERE thread_id IN (SELECT value FROM json_each(?1))
             AND type IN ('command_execution','dynamic_tool','file_search','file_change','web_search')"
        )?;
        batch.items = stmt
            .query_map([&scope], |r| {
                Ok(TurnItem {
                    thread: r.get(0)?,
                    id: r.get(1)?,
                    big: r.get(2)?,
                    reread: r.get(3)?,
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
    prompt: Option<i64>,
    limit: Option<i64>,
    input: Option<i64>,
    cached: Option<i64>,
    created: Option<i64>,
    output: Option<i64>,
    weighted: Option<i64>,
}
impl Tokens {
    fn from_payload(payload: &str) -> Self {
        let data: Value = serde_json::from_str(payload).unwrap_or_default();
        let snapshot = &data["tokenUsage"];
        let total = &data["turnTokenUsage"];
        let count = |v: &Value| v.as_i64().filter(|n| *n >= 0);
        let prompt = count(&snapshot["inputTokens"]);
        let limit = count(&snapshot["maxTokens"]);
        let input = count(&total["inputTokens"]);
        let cached = count(&total["cachedInputTokens"]);
        let created = count(&total["cacheCreationTokens"]);
        let output = count(&total["outputTokens"])
            .max(count(&total["reasoningOutputTokens"]))
            .max(count(&total["reasoningTokens"]));
        let weighted = input.zip(output).map(|(n, out)| {
            let cache = cached.unwrap_or_default().min(n);
            (n - cache)
                .saturating_add(cache / 10)
                .saturating_add(out.saturating_mul(5))
        });
        Self {
            prompt,
            limit,
            input,
            cached,
            created,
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

    #[test]
    fn repeated_cache_reads_are_not_new_driver_input() {
        let mut report = IngestReport::default();
        for counts in [
            json!({"inputTokens":5282595,"cachedInputTokens":5212672}),
            json!({"inputTokens":30,"cachedInputTokens":33}),
            json!({"inputTokens":3000000}),
        ] {
            report.add_driver_usage(&Tokens::from_payload(&json!({"turnTokenUsage":counts}).to_string()));
        }
        assert_eq!(report.driver_cum_in_tok, 8_282_625);
        assert_eq!(report.driver_cum_uncached_in_tok, 69_923);
        assert_eq!(report.driver_cache_unknown_turns, 1);
    }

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
    fn reads_the_capabilities_t3_recorded_instead_of_a_search_or_a_copy() {
        let fx = Fixture::new();
        let db = fx.open_fixture_source();
        db.execute_batch("ALTER TABLE orchestration_v2_projection_turn_items ADD COLUMN ordinal INTEGER;").unwrap();
        let read = || recorded_t3_capabilities(Some(&fx.path), Some("driver"));
        let add = |n: i64, thread: &str, tool: &str, input: Value, output: Value| {
            let payload = serde_json::json!({"toolName":tool,"input":input,"output":output}).to_string();
            db.execute(
                "INSERT INTO orchestration_v2_projection_turn_items VALUES (?1,?2,'dynamic_tool','completed',?3,?4,?1)",
                params![n, thread, format!("2026-12-22T03:08:{n:02}.462Z"), payload],
            ).unwrap();
        };
        let list = |id: &str| serde_json::json!({"providers":[{"providerInstanceId":"codex","models":[{"id":id}]}]});
        let none = || serde_json::json!({});
        assert!(read().is_none());
        // Providers store an object, JSON text or wrapped content.
        add(1, "driver", "t3-code.orchestrator_capabilities", none(), list("object"));
        assert_eq!(read().unwrap().0, list("object"));
        add(2, "driver", "mcp__t3-code__orchestrator_capabilities", none(), serde_json::json!({"content":list("wrapped").to_string()}));
        assert_eq!(read().unwrap().0, list("wrapped"));
        add(3, "driver", "t3-code.orchestrator_capabilities", serde_json::json!({"refresh":true}), Value::String(list("gpt-6-luna").to_string()));
        // Searches, other hosts, other threads, wakes and broken output are not this inventory.
        add(4, "driver", "t3-code.orchestrator_capabilities", serde_json::json!({"search":"luna"}), list("search"));
        add(5, "driver", "t3-code.orchestrator_capabilities", serde_json::json!({"environmentId":"vps"}), list("remote"));
        add(6, "other", "t3-code.orchestrator_capabilities", none(), list("other"));
        add(7, "driver", "ltg.ltg_wake", serde_json::json!({"capabilities_json":list("gpt-6.1-luna"),"note":"orchestrator_capabilities"}), list("wake"));
        add(8, "driver", "t3-code.orchestrator_capabilities", none(), Value::String("{".into()));
        assert_eq!(read(), Some((list("gpt-6-luna"), parse_iso_to_epoch_secs("2026-12-22T03:08:03Z").unwrap())));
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
                json!({"tokenUsage":{"inputTokens":50},"turnTokenUsage": {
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
                json!({"tokenUsage": {"inputTokens": 60},"turnTokenUsage":{"inputTokens":100}}),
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
        source.execute_batch("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<550)
        INSERT INTO orchestration_v2_projection_turn_items SELECT 'more'||i,'child','command_execution','completed',NULL,'{}' FROM n;").unwrap();
        drop(source);

        let report = fx.ingest();
        assert_eq!(
            fx.state
                .query_row("SELECT COUNT(*) FROM tool_usage", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            554
        );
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
            (2, 60, 100)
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
        assert_eq!(report.driver_cum_uncached_in_tok, 10_000);
        let snapshot = driver_snapshot(&fx.path, "driver", "pt-new").unwrap();
        assert_eq!(snapshot.driver_cum_uncached_in_tok, 10_000);
        assert!(driver_snapshot(&fx.path, "driver", "pt-old").is_none());
        assert!(driver_snapshot(&fx.path, "other", "pt-new").is_none());
        assert_eq!(report.driver_last_prompt_tok, 0);
        assert!(!report.prompt_known);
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

    #[test]
    fn falls_back_to_provider_thread_context_usage_when_turn_prompt_is_absent() {
        let mut fx = Fixture::new();
        let source = fx.open_fixture_source();
        source
            .execute_batch(
                "ALTER TABLE orchestration_v2_projection_provider_turns ADD COLUMN provider_thread_id TEXT;
                 CREATE TABLE orchestration_v2_projection_provider_threads (
                     provider_thread_id TEXT PRIMARY KEY,
                     thread_id TEXT,
                     payload_json TEXT
                 );",
            )
            .unwrap();
        // Old rolled-out session with huge contextUsage (must be ignored once pt-cur is active).
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t0', 'driver', 'pt-old', 1, 'completed', '2026-05-01T10:00:00Z', ?1)",
                params![json!({"turnTokenUsage":{"inputTokens":900_000,"cachedInputTokens":850_000}}).to_string()],
            )
            .unwrap();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('pt-old', 'driver', ?1)",
                params![json!({"contextUsage":{"usedTokens":500_000,"maxTokens":1_048_576}}).to_string()],
            )
            .unwrap();
        // Active Antigravity-style session: no per-turn tokenUsage, only provider_threads.contextUsage.
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t1', 'driver', 'pt-cur', 1, 'completed', '2026-05-01T11:00:00Z', ?1)",
                params![json!({"turnTokenUsage":{"inputTokens":1_200_000,"cachedInputTokens":1_150_000,"outputTokens":4_000}}).to_string()],
            )
            .unwrap();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('pt-cur', 'driver', ?1)",
                params![json!({"contextUsage":{"usedTokens":277_161,"maxTokens":1_048_576}}).to_string()],
            )
            .unwrap();
        drop(source);

        let report = fx.ingest();
        assert!(report.schema_drift.is_empty());
        assert_eq!(report.driver_provider_thread_id.as_deref(), Some("pt-cur"));
        assert!(report.prompt_known);
        assert_eq!(report.driver_last_prompt_tok, 277_161);
        assert_eq!(report.driver_cum_uncached_in_tok, 50_000);

        let snap = driver_snapshot(&fx.path, "driver", "pt-cur").unwrap();
        assert!(snap.prompt_known);
        assert_eq!(snap.driver_last_prompt_tok, 277_161);
        assert!(driver_snapshot(&fx.path, "driver", "pt-old").is_none());

        // Turn-level tokenUsage takes precedence over provider_threads.contextUsage when present.
        let source = Connection::open(&fx.path).unwrap();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t2', 'driver', 'pt-cur', 2, 'completed', '2026-05-01T11:05:00Z', ?1)",
                params![json!({"tokenUsage":{"inputTokens":180_500},"turnTokenUsage":{"inputTokens":200_000,"cachedInputTokens":180_000}}).to_string()],
            )
            .unwrap();
        drop(source);

        let report = fx.ingest();
        assert!(report.prompt_known);
        assert_eq!(report.driver_last_prompt_tok, 180_500);
        let snap = driver_snapshot(&fx.path, "driver", "pt-cur").unwrap();
        assert_eq!(snap.driver_last_prompt_tok, 180_500);

        // Fresh session with usedTokens = 0 keeps prompt_known = false.
        let source = Connection::open(&fx.path).unwrap();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id, thread_id, provider_thread_id, ordinal, status, completed_at, payload_json)
                 VALUES ('t3', 'driver', 'pt-fresh', 1, 'running', NULL, '{}')",
                [],
            )
            .unwrap();
        source
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('pt-fresh', 'driver', ?1)",
                params![json!({"contextUsage":{"usedTokens":0,"maxTokens":1_048_576}}).to_string()],
            )
            .unwrap();
        drop(source);

        let report = fx.ingest();
        assert_eq!(report.driver_provider_thread_id.as_deref(), Some("pt-fresh"));
        assert!(!report.prompt_known);
        assert_eq!(report.driver_last_prompt_tok, 0);
        assert!(driver_snapshot(&fx.path, "driver", "pt-fresh").is_none());
    }
}
