//! An opt-in T3 liveness guard. Read-only projections are hints, never permission
//! to run a driver. A trusted receiver rechecks the host immediately before delivery.
mod native;
use crate::{
    common::{self, LtgError, LtgResult, RepoLayout, TrustState},
    doctor, git, win,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const FILE: &str = "driver-guard.json";
const GRACE: u64 = 120;
const RETRY: u64 = 900;
// How long a due scheduled wake may lag before the guard stops deferring to it.
const SCHEDULE_SLACK: u64 = 600;
// A running driver turn with no recorded progress for this long gets a check.
const STALL: u64 = 3600;
const CHECK_RETRY: u64 = 3600;
const CHECK_MESSAGE: &str = "ltg check: this turn has recorded no progress for over an hour. \
If you are waiting on a command, task or callback, check its real status now. If it has \
finished, failed or will never report back, stop waiting and continue from your frontier. \
If the wait is intentional and healthy, say so in one line and keep going.";

#[derive(Serialize, Deserialize, Debug)]
struct Guard {
    root: PathBuf,
    project: String,
    thread: String,
    human: String,
    hold: bool,
    #[serde(default)]
    receipts: Vec<(String, u64)>,
    #[serde(default)]
    conflict_alert: Option<(String, u64)>,
    #[serde(default)]
    checks: Vec<(String, u64)>,
}

#[derive(Debug)]
struct Snapshot {
    project: String,
    human: String,
    run: String,
    status: String,
    end: Option<u64>,
    blocked: bool,
    wake_at: Option<u64>,
    // The running turn and its last recorded progress, when nothing else explains a pause.
    stall: Option<(String, u64)>,
}

fn error(msg: &str) -> LtgError {
    LtgError::new("guard", msg)
}

fn read_only(path: &Path) -> LtgResult<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.pragma_update(None, "query_only", true)?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(db)
}

// One consistent statement. Never read message bodies, provider outputs or settings.
fn observe(db: &Connection, thread: &str) -> LtgResult<Snapshot> {
    Ok(db.query_row(
        "SELECT t.project_id, r.run_id, r.status, unixepoch(r.completed_at),
         COALESCE((SELECT m.message_id FROM orchestration_v2_projection_messages m
         WHERE m.thread_id=t.thread_id AND m.role='user'
         AND json_extract(m.payload_json,'$.createdBy') IS NOT 'agent'
         ORDER BY m.created_at DESC, m.rowid DESC LIMIT 1),''),
         t.deleted_at IS NOT NULL OR t.archived_at IS NOT NULL OR t.interaction_mode IS NOT 'default'
         OR json_extract(t.payload_json,'$.settledAt') IS NOT NULL
         OR json_extract(t.payload_json,'$.settledOverride') IS TRUE
         OR json_extract(t.payload_json,'$.snoozedAt') IS NOT NULL
         OR json_extract(t.payload_json,'$.snoozedUntil') IS NOT NULL
         OR EXISTS (SELECT 1 FROM orchestration_v2_projection_runs a WHERE a.thread_id=t.thread_id
                    AND (a.completed_at IS NULL OR a.status NOT IN ('completed','failed','interrupted','cancelled','rolled_back')))
         OR EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests p
                    WHERE p.thread_id=t.thread_id AND p.resolved_at IS NULL)
         OR EXISTS (SELECT 1 FROM orchestration_v2_projection_subagents s
                    WHERE s.thread_id=t.thread_id AND s.completed_at IS NULL)
         FROM orchestration_v2_projection_threads t JOIN orchestration_v2_projection_runs r
         ON r.thread_id=t.thread_id WHERE t.thread_id=?1 ORDER BY r.ordinal DESC LIMIT 1",
        [thread], |row| Ok(Snapshot{
            project:row.get(0)?, run:row.get(1)?, status:row.get(2)?,
            end:row.get(3)?, human:row.get(4)?, blocked:row.get(5)?, wake_at:None, stall:None
        })
    )
    .and_then(|mut s| {
        s.wake_at = scheduled_wake(db, thread)?;
        s.stall = running_turn(db, thread)?;
        Ok(s)
    })?)
}

// The earliest enabled host schedule that continues this thread. A driver that
// booked its own wake is waiting on purpose, not lost. Older hosts lack the table.
fn scheduled_wake(db: &Connection, thread: &str) -> rusqlite::Result<Option<u64>> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='scheduled_tasks')",
        [],
        |r| r.get(0),
    )?;
    if !present {
        return Ok(None);
    }
    db.query_row(
        "SELECT MIN(unixepoch(next_run_at)) FROM scheduled_tasks
         WHERE thread_id=?1 AND enabled=1 AND thread_mode='continue' AND next_run_at IS NOT NULL",
        [thread],
        |r| r.get(0),
    )
}

// Progress is the newest item of the running turn, or the end of the previous run
// for a turn that has not produced one yet. Queued input does not count. Pending
// approvals, native subagents and parked threads are explained pauses.
fn running_turn(db: &Connection, thread: &str) -> rusqlite::Result<Option<(String, u64)>> {
    db.query_row(
        "SELECT r.run_id, MAX(
           COALESCE((SELECT MAX(unixepoch(i.updated_at)) FROM orchestration_v2_projection_turn_items i
                     WHERE i.run_id=r.run_id), 0),
           COALESCE((SELECT MAX(unixepoch(p.completed_at)) FROM orchestration_v2_projection_runs p
                     WHERE p.thread_id=r.thread_id AND p.ordinal<r.ordinal), 0),
           COALESCE(unixepoch(r.requested_at), 0))
         FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_threads t
         ON t.thread_id=r.thread_id
         WHERE r.thread_id=?1 AND r.status='running' AND r.completed_at IS NULL
         AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.interaction_mode IS 'default'
         AND json_extract(t.payload_json,'$.settledAt') IS NULL
         AND json_extract(t.payload_json,'$.snoozedAt') IS NULL
         AND json_extract(t.payload_json,'$.snoozedUntil') IS NULL
         AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests q
                         WHERE q.thread_id=r.thread_id AND q.resolved_at IS NULL)
         AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_subagents a
                         WHERE a.thread_id=r.thread_id AND a.completed_at IS NULL)
         ORDER BY r.ordinal DESC LIMIT 1",
        [thread],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn has_next(layout: &RepoLayout) -> LtgResult<bool> {
    let conn = read_only(&layout.state_db)?;
    let frontier: String = conn.query_row(
        "SELECT value_json FROM meta WHERE key='frontier'",
        [],
        |r| r.get(0),
    )?;
    let text: String = serde_json::from_str(&frontier)?;
    let line = text.lines().next().unwrap_or_default().trim();
    Ok(line.strip_prefix("NEXT").is_some_and(|tail| {
        tail.starts_with([' ', ':', '：']) && !tail.trim_matches([' ', ':', '：']).is_empty()
    }))
}

fn reason(g: &Guard, s: &Snapshot, next: bool, now: u64) -> &'static str {
    if g.hold {
        return "held";
    }
    if s.project != g.project {
        return "project_changed";
    }
    if s.human != g.human {
        return "owner_input";
    }
    if s.stall.as_ref().is_some_and(|(_, at)| at.saturating_add(STALL) <= now) {
        return "stalled";
    }
    if !matches!(s.status.as_str(), "completed" | "failed") {
        return "not_recoverable";
    }
    if s.blocked {
        return "busy_or_blocked";
    }
    if s.wake_at.is_some_and(|at| at.saturating_add(SCHEDULE_SLACK) > now) {
        return "scheduled";
    }
    if !next {
        return "no_next";
    }
    if !s
        .end
        .is_some_and(|end| end > 0 && end.saturating_add(GRACE) <= now)
    {
        return "grace";
    }
    "ready"
}

pub fn valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:%".contains(&b))
}

fn trusted(layout: &RepoLayout, root: &Path) -> LtgResult<()> {
    if matches!(common::load_trust_state(root,layout)?,TrustState::Trusted{record,..} if record.repo_id==layout.repo_id)
    {
        Ok(())
    } else {
        Err(error("untrusted project"))
    }
}
fn store(layout: &RepoLayout, g: &Guard) -> LtgResult<()> {
    win::atomic_write_bytes(&layout.root.join(FILE), &serde_json::to_vec_pretty(g)?)
}

// The monitor can only raise a fixed diagnostic flag. It cannot supply a prompt
// or turn an explicit pause into permission to start a driver. What it watches
// belongs to the project, so only the project's own receiver is told.
fn alert(home: &Path, cwd: &Path) -> LtgResult<Value> {
    let (id, root, _) = git::compute_repo_id(cwd)?;
    let layout = RepoLayout::for_repo(home, &id);
    trusted(&layout, &root)?;
    let path = layout.root.join("guard-alert.json");
    let now = common::unix_now_secs();
    // Fail before recording, so a retry is not mistaken for a duplicate.
    let receiver = doctor::project_receiver(&layout.root).ok_or_else(|| {
        error("this project has no alert receiver. Set one with ltg guard receiver")
    })?;
    {
        let _lock = win::lock_file_exclusive(&layout.root.join("guard.lock"))?;
        let g: Guard = serde_json::from_slice(&fs::read(layout.root.join(FILE))?)?;
        if snapshot(&g)?.project != g.project {
            return Err(error("project mismatch"));
        }
        if recent_alert(&layout, now) {
            return Ok(json!({"deduplicated":true}));
        }
        win::atomic_write_bytes(&path, &serde_json::to_vec(&now)?)?;
    }
    Ok(json!({"notification_attempted":doctor::fire_project_alert(&receiver, &id)}))
}

// The URL comes from stdin so its token stays out of process listings.
fn receiver(home: &Path, cwd: &Path) -> LtgResult<Value> {
    let (id, root, _) = git::compute_repo_id(cwd)?;
    let layout = RepoLayout::for_repo(home, &id);
    trusted(&layout, &root)?;
    let mut url = String::new();
    std::io::stdin().lock().take(4096).read_to_string(&mut url)?;
    doctor::set_project_receiver(&layout.root, url.trim_start_matches('\u{feff}'))?;
    Ok(json!({"repo":id,"receiver":"set"}))
}

fn recent_alert(layout: &RepoLayout, now: u64) -> bool {
    fs::read(layout.root.join("guard-alert.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<u64>(&b).ok())
        .is_some_and(|at| at <= now && now - at < RETRY)
}

fn t3() -> LtgResult<Connection> {
    read_only(&common::default_t3_state_db().ok_or_else(|| error("no T3 database"))?)
}
fn snapshot(g: &Guard) -> LtgResult<Snapshot> {
    let db = t3()?;
    bound_snapshot(&db, g)
}

fn bound_snapshot(db: &Connection, g: &Guard) -> LtgResult<Snapshot> {
    let root: String = db.query_row(
        "SELECT workspace_root FROM projection_projects
        WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",
        [&g.project],
        |row| row.get(0),
    )?;
    if fs::canonicalize(root)? != fs::canonicalize(&g.root)? {
        return Err(error("workspace mismatch"));
    }
    observe(db, &g.thread)
}
fn setup(
    mode: &str,
    home: &Path,
    cwd: &Path,
    project: Option<&str>,
    thread: Option<&str>,
) -> LtgResult<Value> {
    let (id, root, _) = git::compute_repo_id(cwd)?;
    let layout = RepoLayout::for_repo(home, &id);
    let _lock = win::lock_file_exclusive(&layout.root.join("guard.lock"))?;
    let path = layout.root.join(FILE);
    let mut g: Guard = if mode == "enable" {
        trusted(&layout, &root)?;
        let project = project
            .filter(|s| valid(s))
            .ok_or_else(|| error("invalid project"))?;
        let thread = thread
            .filter(|s| valid(s))
            .ok_or_else(|| error("invalid thread"))?;
        Guard {
            root,
            project: project.into(),
            thread: thread.into(),
            human: String::new(),
            hold: false,
            receipts: vec![],
            conflict_alert: None,
            checks: vec![],
        }
    } else {
        serde_json::from_slice(&fs::read(path)?)?
    };
    g.hold = mode == "hold";
    if !g.hold {
        trusted(&layout, &g.root)?;
        let s = snapshot(&g)?;
        if s.project != g.project {
            return Err(error("project mismatch"));
        }
        g.human = s.human;
    }
    store(&layout, &g)?;
    Ok(json!({"repo":id,"thread":g.thread,"held":g.hold}))
}

// Retry a lost webhook once. Every delivery for the same host run shares
// one clientRequestId, even across monitor restarts.
fn signal(g: &mut Guard, run: &str, now: u64) -> bool {
    let attempts: Vec<_> = g.receipts.iter().filter(|(id, _)| id == run).collect();
    if attempts.len() >= 2
        || attempts
            .last()
            .is_some_and(|(_, at)| now.saturating_sub(*at) < RETRY)
        || g.receipts
            .iter()
            .filter(|(_, at)| now.saturating_sub(*at) < 3600)
            .count()
            >= 4
    {
        return false;
    }
    g.receipts
        .retain(|(id, at)| id == run || now.saturating_sub(*at) < 3600);
    g.receipts.push((run.to_owned(), now));
    true
}

// At most two checks per stalled turn, an hour apart.
fn check_signal(g: &mut Guard, run: &str, now: u64) -> bool {
    let sent: Vec<_> = g.checks.iter().filter(|(id, _)| id == run).collect();
    if sent.len() >= 2
        || sent
            .last()
            .is_some_and(|(_, at)| now.saturating_sub(*at) < CHECK_RETRY)
    {
        return false;
    }
    g.checks
        .retain(|(id, at)| id == run || now.saturating_sub(*at) < 86_400);
    g.checks.push((run.to_owned(), now));
    true
}

fn evaluate(layout: &RepoLayout, mode: &str, now: u64) -> LtgResult<(Value, bool)> {
    let _lock = win::lock_file_exclusive(&layout.root.join("guard.lock"))?;
    let mut g: Guard = serde_json::from_slice(&fs::read(layout.root.join(FILE))?)?;
    // `pending` is the harness receiver's work list. A project's monitor alert is not on it.
    let alert = mode != "pending" && recent_alert(layout, now);
    if g.hold {
        return Ok((
            json!({"repo":layout.repo_id,"state":"held","alert":alert,"thread":g.thread,"project":g.project}),
            false,
        ));
    }
    trusted(layout, &g.root)?;
    let db = t3()?;
    let tx = db.unchecked_transaction()?;
    let snapshot = bound_snapshot(&tx, &g)?;
    let next = has_next(layout)?;
    let mut state = reason(&g, &snapshot, next, now);
    let mut native = None;
    let mut diagnostic = false;
    if matches!(state, "ready" | "busy_or_blocked" | "no_next" | "scheduled")
        && let Some(end) = snapshot.end
        && end.saturating_add(GRACE) <= now
    {
        native = native::inspect(&tx, &g.thread, &g.root, end)
            .unwrap_or_else(|_| Some(native::Health { unavailable: true, ..Default::default() }));
        if let Some(health) = &native {
            if health.conflict() {
                state = if health.unavailable { "provider_unverified" } else { "provider_conflict" };
                // A discrepancy is only an alert. It must never consume a wake receipt.
                diagnostic = true;
            } else if health.busy > 0 {
                state = "busy_or_blocked";
            }
        }
    }
    drop(tx);
    let ready = state == "ready";
    let stalled_run = (state == "stalled")
        .then(|| snapshot.stall.as_ref().map(|(run, _)| run.clone()))
        .flatten();
    let prior = g.conflict_alert.as_ref().filter(|(run, _)| run == &snapshot.run);
    let notify_conflict = diagnostic && prior.is_none();
    let report_conflict = diagnostic && (mode != "pending" ||
        prior.is_some_and(|(_, at)| now.saturating_sub(*at) < RETRY));
    let send = mode == "scan"
        && (notify_conflict
            || (ready && signal(&mut g, &snapshot.run, now))
            || stalled_run
                .as_ref()
                .is_some_and(|run| check_signal(&mut g, run, now)));
    if send && diagnostic {
        g.conflict_alert = Some((snapshot.run.clone(), now));
    }
    if send {
        store(layout, &g)?;
    }
    let pending = ready
        && g.receipts
            .iter()
            .any(|(r, at)| r == &snapshot.run && *at <= now && now - at < RETRY);
    let checks: Vec<_> = stalled_run
        .as_ref()
        .map(|run| g.checks.iter().filter(|(id, _)| id == run).collect())
        .unwrap_or_default();
    let check_pending = checks
        .last()
        .is_some_and(|(_, at)| *at <= now && now - at < RETRY);
    let key = common::sha256_hex(snapshot.run.as_bytes());
    let (action, request_id) = match &stalled_run {
        Some(run) => (
            "check",
            format!(
                "ltg-check-{}",
                common::sha256_hex(format!("{run}:{}", checks.len()).as_bytes())
            ),
        ),
        None => ("wake", format!("ltg-recover-{key}")),
    };
    let pending = pending || check_pending;
    let mut row = json!({"repo":layout.repo_id, "thread":g.thread,"project":g.project,
        "run":snapshot.run,"status":snapshot.status,"state":state,"next":next,"wake_at":snapshot.wake_at,
        "provider_health":native,"alert":alert || report_conflict,"pending":pending,"signal":send,
        "action":action,"clientRequestId":request_id});
    if let (Some(run), Some((_, at))) = (&stalled_run, &snapshot.stall) {
        row["stalled_run"] = json!(run);
        row["idle_minutes"] = json!(now.saturating_sub(*at) / 60);
        row["message"] = json!(CHECK_MESSAGE);
    }
    Ok((row, send))
}

/// Read-only guard status hint for `ltg_wake` (returns `Some("held"|"owner_input")` when
/// recovery is configured for this repo but currently paused).
pub fn paused_state(layout: &RepoLayout) -> Option<&'static str> {
    let g: Guard = serde_json::from_slice(&fs::read(layout.root.join(FILE)).ok()?).ok()?;
    if g.hold {
        return Some("held");
    }
    let s = snapshot(&g).ok()?;
    if s.project != g.project {
        return Some("project_changed");
    }
    if s.human != g.human {
        return Some("owner_input");
    }
    None
}

/// Id and time of the newest message a human wrote in `thread`. Never reads its text.
pub fn last_human_message(thread: &str) -> LtgResult<Option<(String, u64)>> {
    Ok(newest_human_message(&t3()?, thread)?)
}

fn newest_human_message(db: &Connection, thread: &str) -> rusqlite::Result<Option<(String, u64)>> {
    db.query_row(
        "SELECT message_id, unixepoch(created_at) FROM orchestration_v2_projection_messages
         WHERE thread_id=?1 AND role='user' AND json_extract(payload_json,'$.createdBy') IS NOT 'agent'
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
        [thread],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

pub fn driver_thread(layout: &RepoLayout) -> LtgResult<Option<String>> {
    let path = layout.root.join(FILE);
    if !path.try_exists()? { return Ok(None); }
    Ok(Some(serde_json::from_slice::<Guard>(&fs::read(path)?)?.thread))
}

pub fn command(
    mode: &str,
    cwd: &Path,
    project: Option<&str>,
    thread: Option<&str>,
) -> LtgResult<Value> {
    let home = common::ltg_home_dir()?;
    match mode {
        "restart-check" => return native::restart_check(),
        "alert" => return alert(&home, cwd),
        "receiver" => return receiver(&home, cwd),
        "enable" | "resume" | "hold" => return setup(mode, &home, cwd, project, thread),
        "scan" | "pending" | "status" => {}
        _ => {
            return Err(error(
                "expected enable, resume, hold, receiver, alert, scan, pending, restart-check or status",
            ));
        }
    }
    let mut states = vec![];
    let mut notify = false;
    let now = common::unix_now_secs();
    let repos = home.join("repos");
    if repos.try_exists()? {
        for dir in fs::read_dir(repos)? {
            let entry = dir?;
            let id = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_dir()
                || !common::is_valid_id(&id)
                || !entry.path().join(FILE).is_file()
            {
                continue;
            }
            let layout = RepoLayout::for_repo(&home, &id);
            let (row, send) = evaluate(&layout, mode, now).unwrap_or_else(|e| {
                (
                    json!({"repo":id,"state":"unavailable","error":e.code}),
                    false,
                )
            });
            notify |= send;
            if mode != "pending" || row["pending"] == true || row["alert"] == true {
                states.push(row)
            }
        }
    }
    if notify {
        doctor::fire_webhook(&home, "driver-guard", "driver_recovery", "cli", None, true);
    }
    Ok(json!({"drivers":states,"notification_attempted":notify}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Connection, Guard) {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,archived_at,deleted_at,interaction_mode,payload_json);
        CREATE TABLE orchestration_v2_projection_runs(thread_id,run_id,ordinal,status,completed_at,requested_at);
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id,run_id,updated_at);
        CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id,resolved_at);
        CREATE TABLE orchestration_v2_projection_messages(thread_id,message_id,role,created_at,payload_json);
        CREATE TABLE orchestration_v2_projection_subagents(thread_id,completed_at);
        INSERT INTO orchestration_v2_projection_threads VALUES('t','p',NULL,NULL,'default','{}');
        INSERT INTO orchestration_v2_projection_runs VALUES('t','r',1,'completed','1970-01-01T00:16:40.000Z','1970-01-01T00:10:00.000Z');").unwrap();
        (
            c,
            Guard {
                root: ".".into(),
                thread: "t".into(),
                project: "p".into(),
                human: String::new(),
                hold: false,
                receipts: vec![],
                conflict_alert: None,
                checks: vec![],
            },
        )
    }
    #[test]
    fn newest_human_message_skips_agents_and_other_threads() {
        let (c, _) = fixture();
        assert_eq!(newest_human_message(&c, "t").unwrap(), None);
        c.execute_batch(
            r#"INSERT INTO orchestration_v2_projection_messages VALUES
            ('t','old','user','2026-12-22T00:00:00.000Z','{"createdBy":"user"}'),
            ('t','new','user','2026-12-23T00:00:00.500Z','{"createdBy":"user"}'),
            ('t','relay','user','2026-12-23T01:00:00.000Z','{"createdBy":"agent"}'),
            ('t','reply','assistant','2026-12-23T02:00:00.000Z','{}'),
            ('u','other','user','2026-12-23T03:00:00.000Z','{"createdBy":"user"}');"#,
        )
        .unwrap();
        let at = common::parse_iso_to_epoch_secs("2026-12-23T00:00:00Z").unwrap();
        assert_eq!(newest_human_message(&c, "t").unwrap(), Some(("new".into(), at)));
    }

    #[test]
    fn interrupted_is_not_a_crash() {
        let (c, mut g) = fixture();
        let s = observe(&c, "t").unwrap();
        assert_eq!(reason(&g, &s, true, 1119), "grace");
        assert_eq!(reason(&g, &s, true, 1120), "ready");
        assert_eq!(reason(&g, &s, false, 1200), "no_next");
        g.hold = true;
        assert_eq!(reason(&g, &s, true, 1200), "held");
        g.hold = false;
        for status in [
            "interrupted",
            "cancelled",
            "rolled_back",
            "unknown",
            "failed",
            "running",
            "waiting",
            "queued",
        ] {
            c.execute(
                "UPDATE orchestration_v2_projection_runs SET status=?1",
                [status],
            )
            .unwrap();
            assert_eq!(
                reason(&g, &observe(&c, "t").unwrap(), true, 1200) == "ready",
                status == "failed"
            );
        }
    }

    #[test]
    fn always_recheck_after_delivery() {
        for change in [
            "INSERT INTO orchestration_v2_projection_runs VALUES('t','q',2,'queued',NULL,NULL)",
            "INSERT INTO orchestration_v2_projection_runtime_requests VALUES('t',NULL)",
            "INSERT INTO orchestration_v2_projection_subagents VALUES('t',NULL)",
            "UPDATE orchestration_v2_projection_threads SET archived_at=1",
            "UPDATE orchestration_v2_projection_threads SET deleted_at=1",
            "UPDATE orchestration_v2_projection_threads SET interaction_mode='plan'",
            "UPDATE orchestration_v2_projection_threads SET project_id='other'",
            r#"UPDATE orchestration_v2_projection_threads SET payload_json='{"settledAt":1}'"#,
            r#"UPDATE orchestration_v2_projection_threads SET payload_json='{"snoozedAt":1}'"#,
            r#"INSERT INTO orchestration_v2_projection_messages VALUES('t','m','user',1,'{"createdBy":"user"}')"#,
        ] {
            let (c, g) = fixture();
            assert_eq!(reason(&g, &observe(&c, "t").unwrap(), true, 2000), "ready");
            c.execute_batch(change).unwrap();
            assert_ne!(
                reason(&g, &observe(&c, "t").unwrap(), true, 2000),
                "ready",
                "{change}"
            );
        }
    }

    #[test]
    fn booked_wake_defers_recovery_until_overdue() {
        let (c, g) = fixture();
        c.execute_batch(
            "CREATE TABLE scheduled_tasks(thread_id,enabled,thread_mode,next_run_at);
        INSERT INTO scheduled_tasks VALUES('t',1,'continue','1970-01-01T01:00:00.000Z');
        INSERT INTO scheduled_tasks VALUES('t',1,'new_thread','1970-01-01T00:30:00.000Z');
        INSERT INTO scheduled_tasks VALUES('other',1,'continue','1970-01-01T00:30:00.000Z');",
        )
        .unwrap();
        let s = observe(&c, "t").unwrap();
        assert_eq!(s.wake_at, Some(3600));
        assert_eq!(reason(&g, &s, true, 2000), "scheduled");
        assert_eq!(reason(&g, &s, false, 2000), "scheduled");
        assert_eq!(reason(&g, &s, true, 3600 + SCHEDULE_SLACK - 1), "scheduled");
        assert_eq!(reason(&g, &s, true, 3600 + SCHEDULE_SLACK), "ready");
        c.execute_batch("UPDATE scheduled_tasks SET enabled=0").unwrap();
        assert_eq!(reason(&g, &observe(&c, "t").unwrap(), true, 2000), "ready");
    }

    #[test]
    fn silent_running_turn_is_stalled_unless_explained() {
        let (c, mut g) = fixture();
        // Queued input after the running turn must not reset its progress clock.
        c.execute_batch("INSERT INTO orchestration_v2_projection_runs VALUES('t','s',2,'running',NULL,'1970-01-01T00:20:00.000Z');
        INSERT INTO orchestration_v2_projection_runs VALUES('t','q',3,'queued',NULL,'1970-01-01T05:00:00.000Z');
        INSERT INTO orchestration_v2_projection_turn_items VALUES('t','s','1970-01-01T00:30:00.000Z');
        INSERT INTO orchestration_v2_projection_turn_items VALUES('t','q','1970-01-01T05:00:00.000Z');").unwrap();
        let s = observe(&c, "t").unwrap();
        assert_eq!(s.stall, Some(("s".into(), 1800)));
        assert_eq!(reason(&g, &s, true, 1800 + STALL - 1), "not_recoverable");
        assert_eq!(reason(&g, &s, false, 1800 + STALL), "stalled");
        g.hold = true;
        assert_eq!(reason(&g, &s, true, 1800 + STALL), "held");
        g.hold = false;
        for explained in [
            "INSERT INTO orchestration_v2_projection_runtime_requests VALUES('t',NULL)",
            "INSERT INTO orchestration_v2_projection_subagents VALUES('t',NULL)",
            "UPDATE orchestration_v2_projection_threads SET interaction_mode='plan'",
            r#"UPDATE orchestration_v2_projection_threads SET payload_json='{"snoozedAt":1}'"#,
        ] {
            let (c, g) = fixture();
            c.execute_batch("INSERT INTO orchestration_v2_projection_runs VALUES('t','s',2,'running',NULL,'1970-01-01T00:20:00.000Z')").unwrap();
            c.execute_batch(explained).unwrap();
            assert_ne!(reason(&g, &observe(&c, "t").unwrap(), true, 99_999), "stalled", "{explained}");
        }
    }

    #[test]
    fn at_most_two_checks_per_stalled_turn() {
        let (_, mut g) = fixture();
        assert!(check_signal(&mut g, "s", 10_000));
        assert!(!check_signal(&mut g, "s", 10_000 + CHECK_RETRY - 1));
        assert!(check_signal(&mut g, "s", 10_000 + CHECK_RETRY));
        assert!(!check_signal(&mut g, "s", 99_000));
        assert!(check_signal(&mut g, "s2", 99_000));
        assert!(g.receipts.is_empty());
    }

    #[test]
    fn bounded_after_restart() {
        let (_, mut g) = fixture();
        assert!(signal(&mut g, "r", 2000));
        let mut g: Guard = serde_json::from_slice(&serde_json::to_vec(&g).unwrap()).unwrap();
        assert!(!signal(&mut g, "r", 2001));
        assert!(signal(&mut g, "r", 2900));
        assert!(!signal(&mut g, "r", 3800));
        assert!(signal(&mut g, "r2", 3900));
        assert!(signal(&mut g, "r3", 4100));
        assert!(!signal(&mut g, "r4", 4300));
        assert!(signal(&mut g, "r4", 8100));
    }
}
