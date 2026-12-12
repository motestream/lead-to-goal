use crate::common::{LtgError, LtgResult, utc_now_iso};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Row, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct EpochFence {
    pub epoch: i64,
    pub generation: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewAttempt {
    pub id: String,
    pub epoch: i64,
    pub generation: i64,
    pub client_request_id: String,
    pub parent_attempt_id: Option<String>,
    pub lineage_id: Option<String>,
    pub kind: String,
    pub rung: i64,
    pub underlying_vendor: String,
    pub provider_instance: String,
    pub model: String,
    pub effort_key: String,
    pub effort_value: String,
    pub quota_pools_json: String,
    pub is_override: bool,
    pub override_reason: Option<String>,
    pub isolation: String,
    pub base_oid: String,
    pub branch_name: Option<String>,
    pub worktree_path: Option<String>,
    pub title: String,
    pub objective: String,
    pub check_id: Option<String>,
    pub scope_json: String,
    pub brief_path: Option<String>,
    pub bound_card_ids_json: String,
    pub is_withheld_control: bool,
    pub bet_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptSummary {
    pub id: String,
    pub epoch: i64,
    pub generation: i64,
    pub client_request_id: String,
    pub t3_task_id: Option<String>,
    pub t3_thread_id: Option<String>,
    pub lineage_id: Option<String>,
    pub kind: String,
    pub rung: i64,
    pub underlying_vendor: String,
    pub provider_instance: String,
    pub model: String,
    pub effort_key: String,
    pub effort_value: String,
    pub is_override: bool,
    pub isolation: String,
    pub base_oid: String,
    pub branch_name: Option<String>,
    pub worktree_path: Option<String>,
    pub worktree_state: String,
    pub attic_ref: Option<String>,
    pub landed_oid: Option<String>,
    pub title: String,
    pub objective: String,
    pub check_id: Option<String>,
    pub status: String,
    pub has_code_mutation: bool,
    pub verify_class: String,
    pub verified_run_id: Option<i64>,
    pub summary_text: Option<String>,
    pub tool_calls: i64,
    pub cw_tok: i64,
    pub uncached_in_tok: i64,
    pub cached_in_tok: i64,
    pub billed_out_tok: i64,
    pub big_stdout_cnt: i64,
    pub policy_reread_cnt: i64,
    pub created_at: String,
    pub closed_at: Option<String>,
    pub settled_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewRun {
    pub attempt_id: Option<String>,
    pub phase: String,
    pub check_id: Option<String>,
    pub check_def_sha256: Option<String>,
    pub cmd_fingerprint: String,
    pub base_oid: Option<String>,
    pub pre_hash: Option<String>,
    pub post_hash: Option<String>,
    pub tree_clean_during: bool,
    pub is_independent: bool,
    pub is_holdout: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: Option<i64>,
    pub blob_sha256: Option<String>,
    pub blob_codec: Option<String>,
    pub raw_bytes: i64,
    pub stored_bytes: i64,
    pub redaction_count: i64,
    pub metrics_json: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedRunInfo {
    pub id: i64,
    pub check_id: String,
    pub check_def_sha256: String,
    pub post_hash: String,
    pub is_independent: bool,
    pub duration_ms: i64,
    pub blob_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewCard {
    pub id: String,
    pub attempt_id: Option<String>,
    pub lineage_id: Option<String>,
    pub failure_mode: String,
    pub insight: Option<String>,
    pub reopen_when: Option<String>,
    pub evidence_ref: String,
    pub binds_to_json: String,
    pub model_gen: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardRow {
    pub id: String,
    pub state: String,
    pub lineage_id: Option<String>,
    pub failure_mode: String,
    pub insight: Option<String>,
    pub reopen_when: Option<String>,
    pub evidence_ref: String,
    pub binds_to_json: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitSummary {
    pub id: String,
    pub attempt_id: Option<String>,
    pub lineage_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub label: String,
    pub review_by: Option<String>,
}

pub fn open_state_db(path: &Path) -> LtgResult<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut conn = Connection::open_with_flags(
        crate::win::to_win_io_path(path),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    for retry in 0..=5 {
        match conn.query_row("PRAGMA journal_mode = WAL;", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => break,
            Ok(mode) => {
                return Err(LtgError::new(
                    "sqlite_error",
                    format!("expected WAL, got {mode}"),
                ));
            }
            Err(err) if is_busy(&err) && retry < 5 => {
                let jitter = crate::common::unix_now_ms() as u64 % 11;
                std::thread::sleep(std::time::Duration::from_millis(10 + retry * 5 + jitter));
            }
            Err(err) => return Err(err.into()),
        }
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA wal_autocheckpoint = 1000;
         PRAGMA journal_size_limit = 67108864;
         PRAGMA foreign_keys = ON;",
    )?;
    conn.execute_batch(crate::common::SCHEMA_SQL)?;
    migrate_schema(&mut conn)?;
    ensure_title_compat_triggers(&conn)?;
    conn.execute(
        "INSERT OR IGNORE INTO meta VALUES ('fence', ?1, ?2)",
        params![r#"{"epoch":1,"generation":1}"#, utc_now_iso()],
    )?;
    conn.execute("INSERT INTO waits(id,attempt_id,lineage_id,kind,label,created_at)
      SELECT 'legacy-'||a.id,a.id,a.lineage_id,'human_decision',COALESCE(NULLIF(a.summary_text,''),a.title),COALESCE(a.closed_at,a.created_at)
      FROM attempts a WHERE a.status='waiting' AND NOT EXISTS(SELECT 1 FROM waits WHERE attempt_id=a.id)
      ON CONFLICT DO NOTHING", [])?;
    Ok(conn)
}

const DB_SCHEMA_VERSION: i64 = 5;

fn ensure_title_compat_triggers(conn: &Connection) -> LtgResult<()> {
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS trg_attempts_sync_title_to_ja
         AFTER INSERT ON attempts
         WHEN NEW.title_ja = '' AND NEW.title <> ''
         BEGIN
             UPDATE attempts SET title_ja = NEW.title WHERE id = NEW.id;
         END;
         CREATE TRIGGER IF NOT EXISTS trg_attempts_sync_title_from_ja
         AFTER INSERT ON attempts
         WHEN NEW.title = '' AND NEW.title_ja <> ''
         BEGIN
             UPDATE attempts SET title = NEW.title_ja WHERE id = NEW.id;
         END;",
    )?;
    Ok(())
}

fn migrate_schema(conn: &mut Connection) -> LtgResult<()> {
    let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let ddl: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'attempts'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(ddl) = ddl else {
        conn.execute_batch(&format!("PRAGMA user_version = {DB_SCHEMA_VERSION};"))?;
        return Ok(());
    };
    let mut has_title = false;
    let mut title_has_default = false;
    let mut has_title_ja = false;
    {
        let mut stmt = conn.prepare("PRAGMA table_info(attempts)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let dflt: Option<String> = row.get(4)?;
            if name == "title" {
                has_title = true;
                title_has_default = dflt.is_some();
            } else if name == "title_ja" {
                has_title_ja = true;
            }
        }
    }
    let has_legacy_kinds =
        ddl.contains("'council'") || ddl.contains("'visual'") || ddl.contains("'sweep'");
    let needs_rebuild = has_legacy_kinds || !has_title || !has_title_ja || !title_has_default;
    if ver >= DB_SCHEMA_VERSION && !needs_rebuild {
        return Ok(());
    }
    if !needs_rebuild {
        conn.execute_batch(&format!("PRAGMA user_version = {DB_SCHEMA_VERSION};"))?;
        return Ok(());
    }
    let ddl_no_pragmas: String = crate::common::SCHEMA_SQL
        .lines()
        .filter(|l| !l.trim_start().to_ascii_uppercase().starts_with("PRAGMA "))
        .collect::<Vec<_>>()
        .join("\n");
    let title_expr = match (has_title, has_title_ja) {
        (true, true) => "CASE WHEN title <> '' THEN title ELSE title_ja END",
        (true, false) => "title",
        (false, true) => "title_ja",
        (false, false) => "''",
    };
    let copy_sql = format!(
        "INSERT INTO attempts (
             id, epoch, generation, client_request_id, t3_task_id, t3_thread_id,
             parent_attempt_id, lineage_id, kind, rung, underlying_vendor, provider_instance,
             model, effort_key, effort_value, quota_pools_json, is_override, override_reason,
             isolation, base_oid, branch_name, worktree_path, worktree_state, attic_ref,
             landed_oid, title, title_ja, objective, check_id, scope_json, brief_path,
             bound_card_ids_json, is_withheld_control, bet_json, status, has_code_mutation,
             verify_class, verified_run_id, prosecutor_attempt_id, summary_text, tool_calls,
             uncached_in_tok, cached_in_tok, cache_create_tok, billed_out_tok, cw_tok,
             big_stdout_cnt, policy_reread_cnt, created_at, last_event_at, closed_at, settled_at
         )
         SELECT
             id, epoch, generation, client_request_id, t3_task_id, t3_thread_id,
             parent_attempt_id, lineage_id,
             CASE kind
                 WHEN 'visual' THEN 'view'
                 WHEN 'sweep' THEN 'read'
                 WHEN 'council' THEN 'design'
                 ELSE kind
             END,
             rung, underlying_vendor, provider_instance,
             model, effort_key, effort_value, quota_pools_json, is_override, override_reason,
             isolation, base_oid, branch_name, worktree_path, worktree_state, attic_ref,
             landed_oid, {title_expr}, {title_expr}, objective, check_id, scope_json, brief_path,
             bound_card_ids_json, is_withheld_control, bet_json, status, has_code_mutation,
             verify_class, verified_run_id, prosecutor_attempt_id, summary_text, tool_calls,
             uncached_in_tok, cached_in_tok, cache_create_tok, billed_out_tok, cw_tok,
             big_stdout_cnt, policy_reread_cnt, created_at, last_event_at, closed_at, settled_at
         FROM attempts_legacy_v2;
         DROP TABLE attempts_legacy_v2;"
    );
    conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = ON;")?;
    let migrate_res = (|| -> LtgResult<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "DROP TRIGGER IF EXISTS trg_attempts_sync_title_to_ja;
             DROP TRIGGER IF EXISTS trg_attempts_sync_title_from_ja;
             ALTER TABLE attempts RENAME TO attempts_legacy_v2;",
        )?;
        tx.execute_batch(&ddl_no_pragmas)?;
        tx.execute_batch(&copy_sql)?;
        // Recreate indexes after dropping the renamed legacy table so none remain attached to it.
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_attempts_status ON attempts(status, worktree_state, created_at);
             CREATE INDEX IF NOT EXISTS idx_attempts_lineage ON attempts(lineage_id, created_at);
             CREATE INDEX IF NOT EXISTS idx_attempts_epoch ON attempts(epoch, generation);
             CREATE INDEX IF NOT EXISTS idx_attempts_thread ON attempts(t3_thread_id);",
        )?;
        tx.commit()?;
        Ok(())
    })();
    let _ = conn.execute_batch("PRAGMA legacy_alter_table = OFF; PRAGMA foreign_keys = ON;");
    migrate_res?;
    conn.execute_batch(&format!("PRAGMA user_version = {DB_SCHEMA_VERSION};"))?;
    Ok(())
}

fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

pub fn with_immediate_tx<T, F>(conn: &mut Connection, f: F) -> LtgResult<T>
where
    F: FnOnce(&rusqlite::Transaction<'_>) -> LtgResult<T>,
{
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = f(&tx)?;
    tx.commit()?;
    Ok(result)
}

pub fn get_meta(conn: &Connection, key: &str) -> LtgResult<Option<Value>> {
    let raw: Option<String> = conn
        .query_row("SELECT value_json FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}

pub fn set_meta(conn: &Connection, key: &str, val: &Value) -> LtgResult<()> {
    conn.execute(
        "INSERT INTO meta VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![key, val.to_string(), utc_now_iso()],
    )?;
    Ok(())
}

pub fn get_fence(conn: &Connection) -> LtgResult<EpochFence> {
    let value = get_meta(conn, "fence")?
        .ok_or_else(|| LtgError::new("sqlite_error", "missing fence metadata"))?;
    Ok(serde_json::from_value(value)?)
}

pub fn assert_fence(conn: &Connection, expected: EpochFence) -> LtgResult<()> {
    let actual = get_fence(conn)?;
    if actual != expected {
        return Err(LtgError::new(
            "stale_fence",
            format!("expected {expected:?}, found {actual:?}"),
        ));
    }
    Ok(())
}

pub fn bump_generation(conn: &mut Connection, new_epoch: bool) -> LtgResult<EpochFence> {
    with_immediate_tx(conn, |tx| {
        let mut fence = get_fence(tx)?;
        if new_epoch {
            fence.epoch = increment(fence.epoch)?;
            fence.generation = 1;
        } else {
            fence.generation = increment(fence.generation)?;
        }
        set_meta(tx, "fence", &serde_json::to_value(fence)?)?;
        Ok(fence)
    })
}

fn increment(value: i64) -> LtgResult<i64> {
    value
        .checked_add(1)
        .ok_or_else(|| LtgError::new("sqlite_error", "fence counter overflow"))
}

pub fn next_seq_id(conn: &Connection, prefix: &str) -> LtgResult<String> {
    // One statement serializes increments in autocommit mode and also works inside an existing transaction.
    let mut stmt = conn.prepare(
        "INSERT INTO meta VALUES (?1, '1', ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = CAST(value_json + 1 AS TEXT),
             updated_at = excluded.updated_at
         WHERE json_type(value_json) = 'integer' AND value_json + 0 BETWEEN 0 AND 9223372036854775806
         RETURNING CAST(value_json AS INTEGER)",
    )?;
    let mut rows = stmt.query(params![format!("seq_{prefix}"), utc_now_iso()])?;
    let n: i64 = rows
        .next()?
        .ok_or_else(|| LtgError::new("sqlite_error", "invalid or exhausted sequence"))?
        .get(0)?;
    rows.next()?; // Finish the write and surface any commit error.
    Ok(format!("{prefix}{n:04}"))
}

pub fn insert_attempt(conn: &Connection, a: &NewAttempt) -> LtgResult<()> {
    let worktree_state = if a.worktree_path.is_some()
        && a.isolation == "worktree"
        && a.kind != "review"
    {
        "open"
    } else {
        "none"
    };
    conn.execute(
        "INSERT INTO attempts (
             id, epoch, generation, client_request_id, parent_attempt_id, lineage_id, kind, rung,
             underlying_vendor, provider_instance, model, effort_key, effort_value, quota_pools_json,
             is_override, override_reason, isolation, base_oid, branch_name, worktree_path,
             worktree_state, title, objective, check_id, scope_json, brief_path, bound_card_ids_json,
             is_withheld_control, bet_json, status, created_at
         ) VALUES (
             ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
             ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, 'reserved', ?30
         )",
        params![
            a.id, a.epoch, a.generation, a.client_request_id, a.parent_attempt_id, a.lineage_id,
            a.kind, a.rung, a.underlying_vendor, a.provider_instance, a.model, a.effort_key,
            a.effort_value, a.quota_pools_json, a.is_override, a.override_reason, a.isolation,
            a.base_oid, a.branch_name, a.worktree_path, worktree_state, a.title, a.objective,
            a.check_id, a.scope_json, a.brief_path, a.bound_card_ids_json, a.is_withheld_control,
            a.bet_json, utc_now_iso(),
        ],
    )?;
    Ok(())
}

const ATTEMPT_FIELDS: &str = "id, epoch, generation, client_request_id, t3_task_id, t3_thread_id,
    lineage_id, kind, rung, underlying_vendor, provider_instance, model, effort_key, effort_value,
    is_override, isolation, base_oid, branch_name, worktree_path, worktree_state, attic_ref,
    landed_oid, title, objective, check_id, status, has_code_mutation, verify_class,
    verified_run_id, summary_text, tool_calls, cw_tok, uncached_in_tok, cached_in_tok,
    billed_out_tok, big_stdout_cnt, policy_reread_cnt, created_at, closed_at, settled_at";

fn attempt_row(row: &Row<'_>) -> rusqlite::Result<AttemptSummary> {
    Ok(AttemptSummary {
        id: row.get("id")?,
        epoch: row.get("epoch")?,
        generation: row.get("generation")?,
        client_request_id: row.get("client_request_id")?,
        t3_task_id: row.get("t3_task_id")?,
        t3_thread_id: row.get("t3_thread_id")?,
        lineage_id: row.get("lineage_id")?,
        kind: row.get("kind")?,
        rung: row.get("rung")?,
        underlying_vendor: row.get("underlying_vendor")?,
        provider_instance: row.get("provider_instance")?,
        model: row.get("model")?,
        effort_key: row.get("effort_key")?,
        effort_value: row.get("effort_value")?,
        is_override: row.get("is_override")?,
        isolation: row.get("isolation")?,
        base_oid: row.get("base_oid")?,
        branch_name: row.get("branch_name")?,
        worktree_path: row.get("worktree_path")?,
        worktree_state: row.get("worktree_state")?,
        attic_ref: row.get("attic_ref")?,
        landed_oid: row.get("landed_oid")?,
        title: row.get("title")?,
        objective: row.get("objective")?,
        check_id: row.get("check_id")?,
        status: row.get("status")?,
        has_code_mutation: row.get("has_code_mutation")?,
        verify_class: row.get("verify_class")?,
        verified_run_id: row.get("verified_run_id")?,
        summary_text: row.get("summary_text")?,
        tool_calls: row.get("tool_calls")?,
        cw_tok: row.get("cw_tok")?,
        uncached_in_tok: row.get("uncached_in_tok")?,
        cached_in_tok: row.get("cached_in_tok")?,
        billed_out_tok: row.get("billed_out_tok")?,
        big_stdout_cnt: row.get("big_stdout_cnt")?,
        policy_reread_cnt: row.get("policy_reread_cnt")?,
        created_at: row.get("created_at")?,
        closed_at: row.get("closed_at")?,
        settled_at: row.get("settled_at")?,
    })
}

pub fn get_attempt(conn: &Connection, id: &str) -> LtgResult<Option<AttemptSummary>> {
    Ok(conn
        .query_row(
            &format!("SELECT {ATTEMPT_FIELDS} FROM attempts WHERE id = ?1"),
            [id],
            attempt_row,
        )
        .optional()?)
}

pub fn list_unfinished(conn: &Connection) -> LtgResult<Vec<AttemptSummary>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ATTEMPT_FIELDS} FROM attempts WHERE status IN ('reserved','running','waiting')
     OR (kind='edit' AND status='closed' AND settled_at IS NULL) ORDER BY created_at, rowid"
    ))?;
    Ok(stmt.query_map([], attempt_row)?.collect::<Result<_, _>>()?)
}

pub fn list_attempts_recent(conn: &Connection, limit: usize) -> LtgResult<Vec<AttemptSummary>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ATTEMPT_FIELDS} FROM attempts ORDER BY created_at DESC, rowid DESC LIMIT ?1"
    ))?;
    Ok(stmt
        .query_map([sql_limit(limit)], attempt_row)?
        .collect::<Result<_, _>>()?)
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

const NORM_WT_SQL: &str =
    r#"LOWER(REPLACE(REPLACE(worktree_path, '\\?\', ''), '\', '/'))"#;

fn normalize_worktree_key(path: &str) -> String {
    let stripped = path.strip_prefix(r"\\?\").unwrap_or(path);
    stripped.replace('\\', "/").to_ascii_lowercase()
}

pub fn count_open_worktrees(conn: &Connection) -> LtgResult<usize> {
    let sql = format!(
        "SELECT COUNT(DISTINCT COALESCE(NULLIF({NORM_WT_SQL}, ''), id))
         FROM attempts
         WHERE worktree_state = 'open' AND kind != 'review'"
    );
    Ok(conn.query_row(&sql, [], |row| row.get(0))?)
}

pub fn sync_worktree_state_for_path(
    conn: &Connection,
    worktree_path: &str,
    new_state: &str,
) -> LtgResult<usize> {
    let key = normalize_worktree_key(worktree_path);
    if key.is_empty() {
        return Ok(0);
    }
    let sql = match new_state {
        "removed" => format!(
            "UPDATE attempts
             SET worktree_state = 'removed'
             WHERE worktree_path IS NOT NULL
               AND {NORM_WT_SQL} = ?1
               AND worktree_state IN ('open', 'pending_gc')"
        ),
        "pending_gc" => format!(
            "UPDATE attempts
             SET worktree_state = 'pending_gc'
             WHERE worktree_path IS NOT NULL
               AND {NORM_WT_SQL} = ?1
               AND worktree_state = 'open'"
        ),
        _ => return Ok(0),
    };
    Ok(conn.execute(&sql, [key])?)
}

pub fn count_recent_model_uses(
    conn: &Connection,
    kind: &str,
    since_iso: &str,
) -> LtgResult<std::collections::HashMap<String, usize>> {
    let mut stmt = conn.prepare(
        "SELECT model, COUNT(*) FROM attempts
         WHERE kind = ?1 AND created_at >= ?2
         GROUP BY model",
    )?;
    let mut map = std::collections::HashMap::new();
    let rows = stmt.query_map(params![kind, since_iso], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (model, cnt) = row?;
        map.insert(model, cnt.max(0) as usize);
    }
    Ok(map)
}

pub fn close_attempt_idempotent(
    conn: &mut Connection,
    id: &str,
    status: &str,
    summary: &str,
    has_code_mutation: Option<bool>,
) -> LtgResult<bool> {
    with_immediate_tx(conn, |tx| {
        close_in_tx(tx, id, status, summary, has_code_mutation, None)
    })
}

pub fn close_in_tx(
    tx: &Connection,
    id: &str,
    status: &str,
    summary: &str,
    has_code_mutation: Option<bool>,
    review_by: Option<&str>,
) -> LtgResult<bool> {
    let current: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT status, summary_text FROM attempts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((current_status, current_summary)) = current else {
        return Ok(false);
    };
    if matches!(
        current_status.as_str(),
        "landed" | "abandoned" | "parked" | "cancelled"
    ) || (current_status == "closed"
        && matches!(status, "closed" | "done")
        && current_summary.as_deref() == Some(summary))
    {
        return Ok(false);
    }
    let status = match status {
        "done" | "closed" => "closed",
        "failed" | "gate_fail" => "gate_fail",
        "waiting" | "infra_stall" => status,
        _ => {
            return Err(LtgError::new(
                "invalid_status",
                format!("invalid close status: {status}"),
            ));
        }
    };
        tx.execute(
            "UPDATE attempts SET status = ?2, summary_text = ?3,
             has_code_mutation = COALESCE(?4, has_code_mutation), closed_at = ?5, last_event_at = ?5
             WHERE id = ?1",
        params![id, status, summary, has_code_mutation, utc_now_iso()],
    )?;
    if status == "waiting" {
        let label = if summary.is_empty() {
            "Waiting for follow-up"
        } else {
            summary
        };
        if tx.execute("UPDATE waits SET label=?2, review_by=COALESCE(?3,review_by) WHERE attempt_id=?1 AND status='waiting'",params![id,label,review_by])?==0 {
                let wait=next_seq_id(tx,"w")?;
                tx.execute("INSERT INTO waits(id,attempt_id,lineage_id,kind,label,review_by,created_at)
                 SELECT ?1,id,lineage_id,?2,?3,?4,?5 FROM attempts WHERE id=?6",
                 params![wait,if review_by.is_some() {"delayed_date"} else {"human_decision"},label,review_by,utc_now_iso(),id])?;
            }
    } else {
        tx.execute("UPDATE waits SET status='resolved',resolution_text=?2,resolved_at=?3 WHERE attempt_id=?1 AND status='waiting'",params![id,summary,utc_now_iso()])?;
    }
    Ok(true)
}

pub fn insert_run(conn: &Connection, r: &NewRun) -> LtgResult<i64> {
    conn.execute(
        "INSERT INTO runs (
             attempt_id, phase, check_id, check_def_sha256, cmd_fingerprint, base_oid, pre_hash,
             post_hash, tree_clean_during, is_independent, is_holdout, exit_code, timed_out,
             duration_ms, blob_sha256, blob_codec, raw_bytes, stored_bytes, redaction_count,
             metrics_json, created_at, finished_at
         ) VALUES (
             ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
             ?18, ?19, ?20, ?21, ?22
         )",
        params![
            r.attempt_id,
            r.phase,
            r.check_id,
            r.check_def_sha256,
            r.cmd_fingerprint,
            r.base_oid,
            r.pre_hash,
            r.post_hash,
            r.tree_clean_during,
            r.is_independent,
            r.is_holdout,
            r.exit_code,
            r.timed_out,
            r.duration_ms,
            r.blob_sha256,
            r.blob_codec,
            r.raw_bytes,
            r.stored_bytes,
            r.redaction_count,
            r.metrics_json,
            r.created_at,
            r.finished_at,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn latest_verified_run(
    conn: &Connection,
    attempt_id: &str,
    check_id: &str,
    check_def_sha256: &str,
    post_hash: &str,
) -> LtgResult<Option<VerifiedRunInfo>> {
    Ok(conn.query_row(
        "SELECT id, check_id, check_def_sha256, post_hash, is_independent, COALESCE(duration_ms, 0), blob_sha256
         FROM runs WHERE attempt_id = ?1 AND check_id = ?2 AND check_def_sha256 = ?3 AND post_hash = ?4
             AND exit_code = 0 AND tree_clean_during = 1 AND pre_hash = post_hash
         ORDER BY id DESC LIMIT 1",
        params![attempt_id, check_id, check_def_sha256, post_hash],
        |row| Ok(VerifiedRunInfo {
            id: row.get(0)?, check_id: row.get(1)?, check_def_sha256: row.get(2)?,
            post_hash: row.get(3)?, is_independent: row.get(4)?, duration_ms: row.get(5)?,
            blob_sha256: row.get(6)?,
        }),
    ).optional()?)
}

pub fn insert_card(conn: &Connection, c: &NewCard) -> LtgResult<()> {
    conn.execute(
        "INSERT INTO cards (id, attempt_id, lineage_id, failure_mode, insight, reopen_when,
             evidence_ref, binds_to_json, model_gen, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
        params![
            c.id,
            c.attempt_id,
            c.lineage_id,
            c.failure_mode,
            c.insight,
            c.reopen_when,
            c.evidence_ref,
            c.binds_to_json,
            c.model_gen,
            utc_now_iso()
        ],
    )?;
    Ok(())
}

pub fn list_active_cards(conn: &Connection, limit: usize) -> LtgResult<Vec<CardRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, state, lineage_id, failure_mode, insight, reopen_when, evidence_ref, binds_to_json,
             created_at, updated_at FROM cards WHERE state IN ('active', 'reopened')
         ORDER BY updated_at DESC, rowid DESC LIMIT ?1",
    )?;
    Ok(stmt
        .query_map([sql_limit(limit)], |row| {
            Ok(CardRow {
                id: row.get(0)?,
                state: row.get(1)?,
                lineage_id: row.get(2)?,
                failure_mode: row.get(3)?,
                insight: row.get(4)?,
                reopen_when: row.get(5)?,
                evidence_ref: row.get(6)?,
                binds_to_json: row.get(7)?,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

pub fn list_open_waits(conn: &Connection, limit: usize) -> LtgResult<Vec<WaitSummary>> {
    let mut stmt = conn.prepare(
        "SELECT id, attempt_id, lineage_id, kind, status, label, review_by FROM waits
         WHERE status = 'waiting' ORDER BY review_by IS NULL, review_by, created_at, rowid LIMIT ?1",
    )?;
    Ok(stmt
        .query_map([sql_limit(limit)], |row| {
            Ok(WaitSummary {
                id: row.get(0)?,
                attempt_id: row.get(1)?,
                lineage_id: row.get(2)?,
                kind: row.get(3)?,
                status: row.get(4)?,
                label: row.get(5)?,
                review_by: row.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

pub fn resolve_wait(
    conn: &Connection,
    id: &str,
    status: &str,
    resolution: &str,
) -> LtgResult<bool> {
    if !matches!(status, "resolved" | "expired" | "cancelled") {
        return Err(LtgError::new(
            "invalid_status",
            "expected resolved, expired or cancelled",
        ));
    }
    let changed = conn.execute(
        "UPDATE waits SET status = ?2, resolution_text = ?3, resolved_at = ?4
         WHERE id = ?1 AND status = 'waiting'",
        params![id, status, resolution, utc_now_iso()],
    )? != 0;
    if changed {
        conn.execute("UPDATE attempts SET status=?2, last_event_at=?3, closed_at=?3, summary_text=?4 WHERE id=(SELECT attempt_id FROM waits WHERE id=?1)
        AND status='waiting' AND NOT EXISTS(SELECT 1 FROM waits WHERE attempt_id=attempts.id AND status='waiting')",
        params![id,if status=="resolved" {"closed"} else {"cancelled"},utc_now_iso(),resolution])?;
    }
    Ok(changed)
}

pub fn record_table_read(conn: &Connection, table: &str) {
    // Telemetry is best-effort. An atomic merge preserves concurrent reads of other tables.
    let _ = conn.execute(
        "INSERT INTO meta VALUES ('table_reads', json_object(?1, ?2), ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = json_patch(value_json, excluded.value_json),
             updated_at = excluded.updated_at",
        params![table, utc_now_iso()],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDb {
        conn: Option<Connection>,
        dir: std::path::PathBuf,
    }

    impl TestDb {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ltg-db-{}", crate::win::random_hex(12)));
            let conn = open_state_db(&dir.join("state.db")).unwrap();
            Self {
                conn: Some(conn),
                dir,
            }
        }

        fn conn(&mut self) -> &mut Connection {
            self.conn.as_mut().unwrap()
        }
    }

    impl Drop for TestDb {
        fn drop(&mut self) {
            drop(self.conn.take());
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn attempt(id: &str) -> NewAttempt {
        NewAttempt {
            id: id.into(),
            epoch: 1,
            generation: 1,
            client_request_id: format!("request-{id}"),
            parent_attempt_id: None,
            lineage_id: Some("lineage".into()),
            kind: "edit".into(),
            rung: 1,
            underlying_vendor: "openai".into(),
            provider_instance: "codex".into(),
            model: "model".into(),
            effort_key: "effort".into(),
            effort_value: "medium".into(),
            quota_pools_json: "[]".into(),
            is_override: false,
            override_reason: None,
            isolation: "worktree".into(),
            base_oid: "base".into(),
            branch_name: Some("feature".into()),
            worktree_path: Some("worktree".into()),
            title: "title".into(),
            objective: "objective".into(),
            check_id: Some("fast".into()),
            scope_json: "[]".into(),
            brief_path: None,
            bound_card_ids_json: "[]".into(),
            is_withheld_control: false,
            bet_json: None,
        }
    }

    #[test]
    fn opens_wal_and_bootstraps_schema() {
        let mut db = TestDb::new();
        let conn = db.conn();
        assert_eq!(
            conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        for (pragma, value) in [
            ("busy_timeout", 5000),
            ("synchronous", 1),
            ("wal_autocheckpoint", 1000),
            ("journal_size_limit", 67_108_864),
            ("foreign_keys", 1),
        ] {
            assert_eq!(
                conn.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                value
            );
        }
        for table in ["meta", "attempts", "runs", "cards", "waits"] {
            assert!(
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                    [table],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap(),
                "{table}"
            );
        }
    }

    #[test]
    fn immediate_fence_cas_and_epoch_reset() {
        let mut db = TestDb::new();
        let initial = EpochFence {
            epoch: 1,
            generation: 1,
        };
        let next = EpochFence {
            epoch: 1,
            generation: 2,
        };
        assert_fence(db.conn(), initial).unwrap();
        let mut peer = open_state_db(&db.dir.join("state.db")).unwrap();
        assert_eq!(bump_generation(db.conn(), false).unwrap(), next);
        let stale = with_immediate_tx(&mut peer, |tx| {
            set_meta(tx, "rollback", &serde_json::json!(true))?;
            assert_fence(tx, initial)
        })
        .unwrap_err();
        assert_eq!(stale.code, "stale_fence");
        assert_eq!(get_meta(db.conn(), "rollback").unwrap(), None);
        with_immediate_tx(&mut peer, |tx| assert_fence(tx, next)).unwrap();
        let fresh = EpochFence {
            epoch: 2,
            generation: 1,
        };
        assert_eq!(bump_generation(&mut peer, true).unwrap(), fresh);
        assert_eq!(get_fence(db.conn()).unwrap(), fresh);
        let reopened = open_state_db(&db.dir.join("state.db")).unwrap();
        assert_eq!(get_fence(&reopened).unwrap(), fresh);
    }

    #[test]
    fn sequence_supports_transactions_and_distinct_prefixes() {
        let mut db = TestDb::new();
        let conn = db.conn();
        assert_eq!(next_seq_id(conn, "a").unwrap(), "a0001");
        with_immediate_tx(conn, |tx| {
            assert_eq!(next_seq_id(tx, "a")?, "a0002");
            assert_eq!(next_seq_id(tx, "c")?, "c0001");
            Ok(())
        })
        .unwrap();
        let err = with_immediate_tx::<(), _>(conn, |tx| {
            assert_eq!(next_seq_id(tx, "a")?, "a0003");
            Err(LtgError::new("rollback", "test rollback"))
        })
        .unwrap_err();
        assert_eq!(err.code, "rollback");
        assert_eq!(next_seq_id(conn, "a").unwrap(), "a0003");
        assert_eq!(get_meta(conn, "seq_a").unwrap(), Some(serde_json::json!(3)));
    }

    #[test]
    fn attempts_insert_list_and_close_idempotently() {
        let mut db = TestDb::new();
        let conn = db.conn();
        insert_attempt(conn, &attempt("a0001")).unwrap();
        let mut shared = attempt("a0002");
        shared.isolation = "shared".into();
        shared.worktree_path = None;
        insert_attempt(conn, &shared).unwrap();
        let reserved = get_attempt(conn, "a0001").unwrap().unwrap();
        assert_eq!(reserved.status, "reserved");
        assert_eq!(reserved.objective, "objective");
        assert_eq!(reserved.worktree_state, "open");
        assert_eq!(count_open_worktrees(conn).unwrap(), 1);
        assert_eq!(list_attempts_recent(conn, 1).unwrap()[0].id, "a0002");
        assert!(!close_attempt_idempotent(conn, "missing", "done", "missing", None).unwrap());
        assert!(close_attempt_idempotent(conn, "a0001", "done", "complete", Some(true)).unwrap());
        assert!(!close_attempt_idempotent(conn, "a0001", "done", "complete", Some(false)).unwrap());
        let closed = get_attempt(conn, "a0001").unwrap().unwrap();
        assert_eq!(closed.status, "closed");
        assert!(closed.closed_at.is_some());
        assert!(closed.has_code_mutation);
        assert!(close_attempt_idempotent(conn, "a0001", "failed", "check failed", None).unwrap());
        let failed = get_attempt(conn, "a0001").unwrap().unwrap();
        assert_eq!(failed.status, "gate_fail");
        assert!(failed.has_code_mutation);
        for status in ["landed", "abandoned", "parked", "cancelled"] {
            conn.execute(
                "UPDATE attempts SET status = ?1 WHERE id = 'a0001'",
                [status],
            )
            .unwrap();
            assert!(!close_attempt_idempotent(conn, "a0001", "done", "overwrite", None).unwrap());
            let terminal = get_attempt(conn, "a0001").unwrap().unwrap();
            assert_eq!(terminal.status, status);
            assert_eq!(terminal.summary_text.as_deref(), Some("check failed"));
        }
    }

    #[test]
    fn verified_runs_require_unchanged_tree_and_current_check_definition() {
        let mut db = TestDb::new();
        let conn = db.conn();
        insert_attempt(conn, &attempt("a0001")).unwrap();
        let mut run = NewRun {
            attempt_id: Some("a0001".into()),
            phase: "child".into(),
            check_id: Some("fast".into()),
            check_def_sha256: Some("current".into()),
            cmd_fingerprint: "run fast".into(),
            base_oid: None,
            pre_hash: Some("tree".into()),
            post_hash: Some("tree".into()),
            tree_clean_during: true,
            is_independent: true,
            is_holdout: false,
            exit_code: Some(0),
            timed_out: false,
            duration_ms: Some(42),
            blob_sha256: None,
            blob_codec: None,
            raw_bytes: 0,
            stored_bytes: 0,
            redaction_count: 0,
            metrics_json: None,
            created_at: utc_now_iso(),
            finished_at: Some(utc_now_iso()),
        };
        insert_run(conn, &run).unwrap();
        let expected = insert_run(conn, &run).unwrap();
        let mut edited = run.clone();
        edited.pre_hash = Some("different".into());
        insert_run(conn, &edited).unwrap();
        let mut dirty = run.clone();
        dirty.tree_clean_during = false;
        insert_run(conn, &dirty).unwrap();
        let mut failed = run.clone();
        failed.exit_code = Some(1);
        insert_run(conn, &failed).unwrap();
        run.check_def_sha256 = Some("outdated".into());
        insert_run(conn, &run).unwrap();
        let result = latest_verified_run(conn, "a0001", "fast", "current", "tree")
            .unwrap()
            .unwrap();
        assert_eq!(result.id, expected);
        assert_eq!(result.duration_ms, 42);
        assert!(result.is_independent);
        assert!(
            latest_verified_run(conn, "a0001", "fast", "missing", "tree")
                .unwrap()
                .is_none()
        );
        assert!(
            latest_verified_run(conn, "a0001", "fast", "current", "missing")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn filters_cards_and_waits_and_records_table_reads() {
        let mut db = TestDb::new();
        let conn = db.conn();
        let mut card = NewCard {
            id: "c0001".into(),
            attempt_id: None,
            lineage_id: Some("lineage".into()),
            failure_mode: "failure mode".into(),
            insight: None,
            reopen_when: None,
            evidence_ref: "commit:base".into(),
            binds_to_json: "[]".into(),
            model_gen: None,
        };
        insert_card(conn, &card).unwrap();
        card.id = "c0002".into();
        insert_card(conn, &card).unwrap();
        conn.execute("UPDATE cards SET state = 'closed' WHERE id = 'c0001'", [])
            .unwrap();
        conn.execute("UPDATE cards SET state = 'reopened' WHERE id = 'c0002'", [])
            .unwrap();
        let cards = list_active_cards(conn, 10).unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "c0002");
        assert_eq!(cards[0].state, "reopened");

        conn.execute(
            "INSERT INTO waits (id, kind, label, created_at) VALUES ('w0001', 'human_decision', 'Pick', ?1)",
            [utc_now_iso()],
        ).unwrap();
        assert_eq!(list_open_waits(conn, 1).unwrap()[0].id, "w0001");
        assert!(resolve_wait(conn, "w0001", "resolved", "approved").unwrap());
        assert!(!resolve_wait(conn, "w0001", "cancelled", "late").unwrap());
        assert!(list_open_waits(conn, 10).unwrap().is_empty());
        let resolution: String = conn
            .query_row("SELECT resolution_text FROM waits", [], |row| row.get(0))
            .unwrap();
        assert_eq!(resolution, "approved");

        record_table_read(conn, "cards");
        record_table_read(conn, "waits");
        let reads = get_meta(conn, "table_reads").unwrap().unwrap();
        assert!(reads["cards"].is_string());
        assert!(reads["waits"].is_string());
    }

    #[test]
    fn open_worktree_count_ignores_reviews_dedups_paths_and_syncs_removals() {
        let mut db = TestDb::new();
        let conn = db.conn();

        let mut edit1 = attempt("a0001");
        edit1.worktree_path = Some(r"\\?\C:\Users\demo\.t3\worktrees\repo\wt-1".into());
        insert_attempt(conn, &edit1).unwrap();

        let mut edit1_dup = attempt("a0002");
        edit1_dup.worktree_path = Some("c:/users/demo/.t3/worktrees/repo/wt-1".into());
        insert_attempt(conn, &edit1_dup).unwrap();

        let mut review = attempt("a0003");
        review.kind = "review".into();
        review.worktree_path = Some(r"\\?\C:\Users\demo\.t3\worktrees\repo\wt-1".into());
        insert_attempt(conn, &review).unwrap();
        assert_eq!(get_attempt(conn, "a0003").unwrap().unwrap().worktree_state, "none");

        // Simulate legacy review row already marked open on a different worktree path.
        let mut legacy_rev = attempt("a0004");
        legacy_rev.kind = "review".into();
        legacy_rev.worktree_path = Some(r"\\?\C:\Users\demo\.t3\worktrees\repo\wt-gone".into());
        insert_attempt(conn, &legacy_rev).unwrap();
        conn.execute("UPDATE attempts SET worktree_state = 'open' WHERE id = 'a0004'", [])
            .unwrap();

        // Only one distinct non-review open worktree exists.
        assert_eq!(count_open_worktrees(conn).unwrap(), 1);

        // Removing wt-1 syncs all rows sharing that normalized path.
        let synced = sync_worktree_state_for_path(
            conn,
            r"C:\Users\demo\.t3\worktrees\repo\wt-1",
            "removed",
        )
        .unwrap();
        assert_eq!(synced, 2);
        assert_eq!(count_open_worktrees(conn).unwrap(), 0);
        assert_eq!(get_attempt(conn, "a0001").unwrap().unwrap().worktree_state, "removed");
        assert_eq!(get_attempt(conn, "a0002").unwrap().unwrap().worktree_state, "removed");
    }

    #[test]
    fn migrates_legacy_attempts_kind_and_title_ja_to_v3() {
        let path = std::env::temp_dir().join(format!("ltg_migrate_v3_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let raw = Connection::open(&path).unwrap();
            let legacy_sql = crate::common::SCHEMA_SQL
                .replace(
                    "CHECK (kind IN ('read', 'run', 'edit', 'experiment', 'view', 'review', 'design'))",
                    "CHECK (kind IN ('read', 'run', 'edit', 'experiment', 'sweep', 'visual', 'review', 'council'))",
                )
                .replace(
                    "title                   TEXT NOT NULL DEFAULT '',\n    title_ja                TEXT NOT NULL DEFAULT '',      -- Rolling-upgrade compatibility alias for pre-v2.0 MCP servers",
                    "title_ja                TEXT NOT NULL,",
                );
            raw.execute_batch(&legacy_sql).unwrap();
            for (id, kind) in [("a0001", "edit"), ("a0002", "visual"), ("a0003", "sweep"), ("a0004", "council")] {
                raw.execute(
                    "INSERT INTO attempts (
                         id, epoch, generation, client_request_id, kind, rung, underlying_vendor,
                         provider_instance, model, effort_key, effort_value, quota_pools_json,
                         isolation, base_oid, title_ja, objective, status, created_at
                     ) VALUES (?1, 1, 1, ?2, ?3, 1, 'openai', 'codex', 'gpt-6.2-sol',
                         'reasoningEffort', 'medium', '[\"codex-weekly\"]', 'shared', 'abc',
                         'legacy title', 'obj', 'closed', '2026-12-01T00:00:00Z')",
                    params![id, format!("req-{id}"), kind],
                )
                .unwrap();
            }
        }
        let conn = open_state_db(&path).unwrap();
        assert_eq!(get_attempt(&conn, "a0001").unwrap().unwrap().kind, "edit");
        assert_eq!(get_attempt(&conn, "a0002").unwrap().unwrap().kind, "view");
        assert_eq!(get_attempt(&conn, "a0003").unwrap().unwrap().kind, "read");
        assert_eq!(get_attempt(&conn, "a0004").unwrap().unwrap().kind, "design");
        assert_eq!(get_attempt(&conn, "a0001").unwrap().unwrap().title, "legacy title");
        let mut d = attempt("a0005");
        d.kind = "design".into();
        insert_attempt(&conn, &d).unwrap();
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn title_ja_compat_migrates_v3_and_supports_legacy_readers_and_writers() {
        let path = std::env::temp_dir().join(format!("ltg_title_ja_compat_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            // Simulate an ea90d54 (v3) database where `title_ja` was dropped and `title` had no DEFAULT.
            let raw = Connection::open(&path).unwrap();
            let v3_sql = crate::common::SCHEMA_SQL.replace(
                "title                   TEXT NOT NULL DEFAULT '',\n    title_ja                TEXT NOT NULL DEFAULT '',      -- Rolling-upgrade compatibility alias for pre-v2.0 MCP servers",
                "title                   TEXT NOT NULL,",
            );
            raw.execute_batch(&v3_sql).unwrap();
            raw.execute_batch("PRAGMA user_version = 3;").unwrap();
            raw.execute(
                "INSERT INTO attempts (
                     id, epoch, generation, client_request_id, kind, rung, underlying_vendor,
                     provider_instance, model, effort_key, effort_value, quota_pools_json,
                     isolation, base_oid, title, objective, status, created_at
                 ) VALUES ('a0001', 1, 1, 'req-1', 'edit', 1, 'openai', 'codex', 'gpt-6.2-sol',
                     'reasoningEffort', 'medium', '[\"codex-weekly\"]', 'shared', 'abc',
                     'v3 title', 'obj', 'closed', '2026-12-11T17:38:00Z')",
                [],
            )
            .unwrap();
        }
        let conn = open_state_db(&path).unwrap();
        // Legacy pre-ea90d54 MCP processes still SELECT title_ja.
        let legacy_read: String = conn
            .query_row("SELECT title_ja FROM attempts WHERE id = 'a0001'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy_read, "v3 title");

        // New writes populate both title and title_ja.
        let mut a2 = attempt("a0002");
        a2.title = "new binary title".into();
        insert_attempt(&conn, &a2).unwrap();
        let legacy_read_2: String = conn
            .query_row("SELECT title_ja FROM attempts WHERE id = 'a0002'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy_read_2, "new binary title");

        // Legacy writes inserting title_ja (without title) succeed and sync into title.
        conn.execute(
            "INSERT INTO attempts (
                 id, epoch, generation, client_request_id, kind, rung, underlying_vendor,
                 provider_instance, model, effort_key, effort_value, quota_pools_json,
                 isolation, base_oid, title_ja, objective, status, created_at
             ) VALUES ('a0003', 1, 1, 'req-3', 'edit', 1, 'openai', 'codex', 'gpt-6.2-sol',
                 'reasoningEffort', 'medium', '[\"codex-weekly\"]', 'shared', 'abc',
                 'legacy writer title', 'obj', 'reserved', '2026-12-11T17:41:00Z')",
            [],
        )
        .unwrap();
        assert_eq!(
            get_attempt(&conn, "a0003").unwrap().unwrap().title,
            "legacy writer title"
        );
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }
}
