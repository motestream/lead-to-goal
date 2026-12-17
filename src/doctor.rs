use crate::common::{
    LtgError, LtgResult, parse_iso_to_epoch_secs, unix_now_secs, utc_now_iso,
};
use crate::redact::redact_short_label;
use crate::route::{detect_new_models, detect_removed_models, ensure_models_toml};
use crate::trace::percent_encode_sqlite_ro_uri;
use crate::win::{atomic_write_bytes, random_hex};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const DEDUPE_WINDOW_SECS: u64 = 24 * 3600;
const MAX_ISSUES_TAIL_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessIssue {
    pub id: String,
    pub ts: String,
    pub kind: String,
    pub source: String,
    pub repo_id: Option<String>,
    pub dedupe_key: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub detail: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DoctorAck {
    pub acked_at: String,
    pub issues_lines: usize,
    pub panic_log_bytes: u64,
    #[serde(default)]
    pub known_new_models: Vec<String>,
    #[serde(default)]
    pub known_removed_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoDoctorSummary {
    pub repo_id: String,
    pub repo_name: String,
    pub inventory_stale: bool,
    pub schema_drift: Vec<String>,
    pub new_models: Vec<String>,
    #[serde(default)]
    pub removed_models: Vec<String>,
    pub infra_stalls_7d: i64,
    pub overrides_7d: i64,
    pub attempts_7d: i64,
    pub open_reserved: i64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub checked_at: String,
    pub since_ack: bool,
    pub acked_at: Option<String>,
    pub has_actionable: bool,
    pub new_panic_bytes: u64,
    pub panic_tail: Option<String>,
    pub new_models: Vec<String>,
    #[serde(default)]
    pub removed_models: Vec<String>,
    pub issues: Vec<HarnessIssue>,
    pub repos: Vec<RepoDoctorSummary>,
    pub text: String,
}

fn issues_path(ltg_home: &Path) -> std::path::PathBuf {
    ltg_home.join("logs").join("harness_issues.jsonl")
}

fn ack_path(ltg_home: &Path) -> std::path::PathBuf {
    ltg_home.join("logs").join("doctor_ack.json")
}

fn panic_log_path(ltg_home: &Path) -> std::path::PathBuf {
    ltg_home.join("logs").join("panic.log")
}

fn webhook_config_path(ltg_home: &Path) -> std::path::PathBuf {
    ltg_home.join("webhook.json")
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
struct WebhookConfig {
    url: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn escape_curl_cfg_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\r' | '\n' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

fn build_curl_webhook_stdin(url: &str, body_json: &str) -> String {
    format!(
        "url = \"{}\"\nrequest = \"POST\"\nheader = \"Content-Type: application/json\"\ndata = \"{}\"\n",
        escape_curl_cfg_str(url),
        escape_curl_cfg_str(body_json)
    )
}

fn post_webhook_curl(url: &str, body_json: &str, max_time_s: u64) {
    let valid = url.starts_with("https://")
        || url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:");
    if !valid {
        return;
    }
    let curl = if cfg!(windows) {
        r"C:\Windows\System32\curl.exe"
    } else {
        "curl"
    };
    let stdin_cfg = build_curl_webhook_stdin(url, body_json);
    let mut cmd = Command::new(curl);
    cmd.args([
        "--silent",
        "--show-error",
        "--max-time",
        &max_time_s.to_string(),
        "--output",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
        "--config",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    if let Ok(mut child) = cmd.spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(stdin_cfg.as_bytes());
        }
        let _ = child.wait();
    }
}

pub(crate) fn fire_webhook(
    ltg_home: &Path,
    issue_id: &str,
    kind: &str,
    source: &str,
    repo_id: Option<&str>,
    blocking: bool,
) {
    if std::env::var("LTG_DISABLE_WEBHOOK").ok().as_deref() == Some("1") {
        return;
    }
    let Ok(bytes) = fs::read(webhook_config_path(ltg_home)) else {
        return;
    };
    let Ok(cfg) = serde_json::from_slice::<WebhookConfig>(&bytes) else {
        return;
    };
    if !cfg.enabled || cfg.url.trim().is_empty() {
        return;
    }
    let body = serde_json::json!({
        "issue_id": issue_id,
        "kind": kind,
        "source": source,
        "repo_id": repo_id,
    })
    .to_string();
    let url = cfg.url.trim().to_string();
    if blocking {
        post_webhook_curl(&url, &body, 5);
    } else {
        let _ = std::thread::Builder::new()
            .name("ltg-webhook".into())
            .spawn(move || post_webhook_curl(&url, &body, 8));
    }
}

pub fn notify_panic_webhook(ltg_home: &Path) {
    fire_webhook(ltg_home, "panic", "panic", "panic_hook", None, true);
}

fn read_all_issues(ltg_home: &Path) -> Vec<HarnessIssue> {
    let path = issues_path(ltg_home);
    let Ok(bytes) = fs::read(&path) else {
        return Vec::new();
    };
    let slice = if bytes.len() > MAX_ISSUES_TAIL_BYTES {
        let start = bytes.len() - MAX_ISSUES_TAIL_BYTES;
        let offset = bytes[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(start, |i| start + i + 1);
        &bytes[offset..]
    } else {
        &bytes[..]
    };
    String::from_utf8_lossy(slice)
        .lines()
        .filter_map(|line| serde_json::from_str::<HarnessIssue>(line).ok())
        .collect()
}

fn count_lines(path: &Path) -> usize {
    fs::read(path)
        .map(|b| b.iter().filter(|&&c| c == b'\n').count())
        .unwrap_or(0)
}

/// Append a redacted harness issue to `%LOCALAPPDATA%\ltg\logs\harness_issues.jsonl`.
/// When `dedupe_key` is `Some`, duplicate keys emitted within the last 24h are suppressed.
pub fn append_harness_issue(
    ltg_home: &Path,
    kind: &str,
    source: &str,
    repo_id: Option<&str>,
    dedupe_key: Option<&str>,
    summary: &str,
    detail: Value,
) -> LtgResult<Option<String>> {
    let now = unix_now_secs();
    if let Some(key) = dedupe_key {
        let recent = read_all_issues(ltg_home);
        let duplicate = recent.iter().rev().take(200).any(|item| {
            item.dedupe_key.as_deref() == Some(key)
                && parse_iso_to_epoch_secs(&item.ts)
                    .is_some_and(|ts| now.saturating_sub(ts) < DEDUPE_WINDOW_SECS)
        });
        if duplicate {
            return Ok(None);
        }
    }
    let path = issues_path(ltg_home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let id = format!("iss-{}", random_hex(5));
    let safe_kind: String = kind
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(48)
        .collect();
    let safe_kind = if safe_kind.is_empty() {
        "other".to_string()
    } else {
        safe_kind
    };
    let safe_summary = redact_short_label(summary, 500);
    let safe_detail = redact_value(&detail);
    let issue = HarnessIssue {
        id: id.clone(),
        ts: utc_now_iso(),
        kind: safe_kind.clone(),
        source: source.to_string(),
        repo_id: repo_id.map(str::to_owned),
        dedupe_key: dedupe_key.map(str::to_owned),
        summary: safe_summary,
        detail: safe_detail,
    };
    let mut line = serde_json::to_string(&issue)?;
    line.push('\n');
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(line.as_bytes())?;
    fire_webhook(ltg_home, &id, &safe_kind, source, repo_id, source == "cli");
    Ok(Some(id))
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    ["password", "passwd", "secret", "token", "api_key", "apikey", "auth", "cookie", "bearer", "credential", "private_key"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn redact_value(val: &Value) -> Value {
    match val {
        Value::String(s) => Value::String(redact_short_label(s, 300)),
        Value::Array(arr) => Value::Array(arr.iter().take(20).map(redact_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .take(20)
                .map(|(k, v)| {
                    if is_sensitive_key(k) {
                        (k.clone(), Value::String("[REDACTED]".to_string()))
                    } else {
                        (k.clone(), redact_value(v))
                    }
                })
                .collect(),
        ),
        _ => val.clone(),
    }
}

fn load_ack(ltg_home: &Path) -> Option<DoctorAck> {
    let bytes = fs::read(ack_path(ltg_home)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn scan_repo_readonly(repo_dir: &Path, models_toml: &str) -> Option<RepoDoctorSummary> {
    let repo_id = repo_dir.file_name()?.to_string_lossy().into_owned();
    let db_path = repo_dir.join("state.db");
    if !db_path.is_file() {
        return None;
    }
    let repo_name = fs::read(repo_dir.join("trust.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["canonical_git_common_dir"].as_str().map(str::to_owned))
        .and_then(|p| {
            Path::new(&p)
                .parent()
                .and_then(|d| d.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| repo_id.clone());

    let uri = percent_encode_sqlite_ro_uri(&db_path);
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 1000;");

    let get_meta = |k: &str| -> Option<Value> {
        conn.query_row("SELECT value_json FROM meta WHERE key = ?1", [k], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    };

    let schema_drift: Vec<String> = get_meta("last_ingest")
        .and_then(|v| v["schema_drift"].as_array().cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let caps_val = get_meta("capabilities").filter(|_| {
        let host = if get_meta("capabilities_host") == Some(serde_json::json!("orca")) {
            crate::orca::HostKind::Orca
        } else {
            crate::orca::HostKind::T3
        };
        let stamp = crate::catalog::stamp(host, models_toml);
        !crate::catalog::refresh_due(&conn, host, &stamp).unwrap_or(true)
    });
    let new_models: Vec<String> = caps_val
        .as_ref()
        .map(|caps| {
            detect_new_models(models_toml, caps)
                .into_iter()
                .map(|(p, m)| format!("{p}/{m}"))
                .collect()
        })
        .unwrap_or_default();
    let removed_models: Vec<String> = caps_val
        .as_ref()
        .map(|caps| {
            detect_removed_models(models_toml, caps)
                .into_iter()
                .map(|(p, m)| format!("{p}/{m}"))
                .collect()
        })
        .unwrap_or_default();

    let cutoff = crate::common::epoch_secs_to_iso(unix_now_secs().saturating_sub(7 * 86_400));
    let (attempts_7d, overrides_7d, infra_stalls_7d): (i64, i64, i64) = conn
        .query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN is_override = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'infra_stall' THEN 1 ELSE 0 END), 0)
             FROM attempts WHERE created_at >= ?1",
            [&cutoff],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap_or((0, 0, 0));

    let open_reserved: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE status IN ('reserved', 'running')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let mut warnings = Vec::new();
    let home = repo_dir.parent()?.parent()?;
    let now = unix_now_secs();
    let layout = crate::common::RepoLayout::for_repo(home, &repo_id);
    let trust = fs::read(&layout.trust_json)
        .ok()
        .and_then(|b| serde_json::from_slice::<crate::common::TrustRecord>(&b).ok());
    let root = trust
        .as_ref()
        .and_then(|r| Path::new(&r.canonical_git_common_dir).parent());
    if let Some(root) = root
        && let Ok(crate::common::TrustState::Trusted { config, .. }) =
            crate::common::load_trust_state(root, &layout)
    {
        let branch = config.default_branch.as_deref().unwrap_or("main");
        if !config.checks.contains_key("fast") {
            let generated = crate::common::render_default_toml(branch, root);
            let proposal = generated
                .split_once("[checks.fast]")
                .map_or("define a deterministic offline command", |(_, s)| s.trim());
            warnings.push(format!(
                "missing [checks.fast]. Review {proposal}, commit and run ltg trust"
            ));
        }
        if crate::git::protected_matcher(&config.protected_globs).is_err()
            || crate::git::protected_matcher(&config.frozen_check_globs).is_err()
        {
            warnings.push("invalid protection glob".into());
        }
        if config.opt_in_line_ratchet {
            warnings.push("opt_in_line_ratchet unsupported".into());
        }
        if let Some(cap) = config.daily_cw_tok_budget {
            let used=conn.query_row("SELECT SUM(cw_tok) FROM turn_usage WHERE COALESCE(finished_at,measured_at)>=?1",[crate::common::utc_today_ymd()],|r|r.get::<_,Option<i64>>(0)).ok().flatten();
            if used.is_some_and(|n| n >= cap) {
                warnings.push("UTC daily cw_tok warning threshold reached".into());
            }
        }
        match crate::git::branch_oid(root, branch) {
            Ok(head) if get_meta("last_landed_oid") == Some(serde_json::json!(head)) => (),
            _ => warnings.push(format!("review {branch} drift before ltg baseline")),
        }
    } else {
        warnings.push("missing repository or untrusted configuration".into());
    }
    if let Ok(mut st)=conn.prepare("SELECT id,worktree_path FROM attempts WHERE worktree_state IN ('open','parked','pending_gc')") &&
       let Ok(rows)=st.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))){
        for (id,path) in rows.flatten(){
            if path.is_none_or(|p|!Path::new(&p).join(".git").is_file()){warnings.push(format!("{id} missing worktree. Reconcile before retry or cleanup"));}
        }
    }
    for (sql, label) in [
        (
            "SELECT COUNT(*) FROM attempts a LEFT JOIN evidence e ON a.id=e.attempt_id WHERE a.kind='edit' AND a.status='closed' AND a.settled_at IS NULL AND (a.worktree_path IS NULL OR e.closed_oid IS NULL)",
            "closed edits without a bound candidate",
        ),
        (
            "SELECT COUNT(*) FROM evidence WHERE json_extract(receipt_json,'$.mismatch')=1",
            "host route mismatches",
        ),
        (
            "SELECT COUNT(*) FROM attempts WHERE status='reserved' AND datetime(created_at)<=datetime('now','-30 minutes')",
            "reservations older than 30m",
        ),
        (
            "SELECT COUNT(*) FROM attempts WHERE status='waiting' AND NOT EXISTS(SELECT 1 FROM waits w WHERE w.attempt_id=attempts.id AND w.status='waiting' AND datetime(w.review_by)>datetime('now'))",
            "overdue or unscheduled waits",
        ),
        (
            "SELECT COUNT(*) FROM attempts WHERE status='running' AND t3_thread_id IS NULL AND t3_task_id IS NULL",
            "running attempts without host receipts",
        ),
    ] {
        match conn.query_row(sql, [], |r| r.get::<_, i64>(0)) {
            Ok(n) if n > 0 => warnings.push(format!("{n} {label}")),
            Err(_) => warnings.push(format!("cannot inspect {label}")),
            _ => (),
        }
    }
    if let Some(wake) = get_meta("last_wake")
        && wake["refresh_failed"] == true
        && caps_val.is_none()
        && wake["at"]
            .as_str()
            .and_then(crate::common::parse_iso_to_epoch_secs)
            .is_some_and(|t| now.saturating_sub(t) < 3600)
    {
        warnings.push("inventory refresh required on active host".into());
    }
    let entries = crate::quota::entries(&conn, home).unwrap_or_default();
    if let Ok(doc) = toml::from_str::<toml::Value>(models_toml)
        && let Some(pools) = doc.get("pools").and_then(|p| p.as_table())
    {
        let unknown: Vec<_> = pools
            .keys()
            .filter(|id| {
                !entries.iter().any(|e| {
                    e.pool == **id
                        && (e.is_exhausted_until_refresh()
                            || (crate::common::parse_iso_to_epoch_secs(&e.updated_at)
                                .is_some_and(|t| now.saturating_sub(t) <= 21600)
                                && crate::common::parse_iso_to_epoch_secs(&e.reset_at)
                                    .is_some_and(|t| t > now)))
                })
            })
            .cloned()
            .collect();
        if !unknown.is_empty() {
            warnings.push(format!("quota unknown or stale ({})", unknown.join(", ")));
        }
    }
    Some(RepoDoctorSummary {
        warnings,
        repo_id,
        repo_name,
        inventory_stale: caps_val.is_none(),
        schema_drift,
        new_models,
        removed_models,
        infra_stalls_7d,
        overrides_7d,
        attempts_7d,
        open_reserved,
    })
}

pub fn run_doctor(ltg_home: &Path, since_ack: bool) -> LtgResult<DoctorReport> {
    let models_path = ensure_models_toml(ltg_home)?;
    let models_toml = fs::read_to_string(&models_path)?;
    let ack = load_ack(ltg_home);

    let all_issues = read_all_issues(ltg_home);
    let issues: Vec<HarnessIssue> = if since_ack {
        if let Some(ref a) = ack {
            all_issues
                .into_iter()
                .filter(|i| i.ts.as_str() > a.acked_at.as_str())
                .collect()
        } else {
            all_issues
        }
    } else {
        all_issues
    };

    let panic_path = panic_log_path(ltg_home);
    let panic_bytes = fs::metadata(&panic_path).map(|m| m.len()).unwrap_or(0);
    let prev_panic_bytes = if since_ack {
        ack.as_ref().map_or(0, |a| a.panic_log_bytes)
    } else {
        0
    };
    let new_panic_bytes = panic_bytes.saturating_sub(prev_panic_bytes);
    let panic_tail = if new_panic_bytes > 0 {
        fs::read_to_string(&panic_path).ok().map(|s| {
            let tail: Vec<&str> = s.lines().rev().take(10).collect();
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        })
    } else {
        None
    };

    let mut repos = Vec::new();
    let mut new_models_set = BTreeSet::new();
    let mut removed_models_set = BTreeSet::new();
    let repos_root = ltg_home.join("repos");
    if let Ok(entries) = fs::read_dir(&repos_root) {
        for entry in entries.flatten() {
            if entry.path().is_dir()
                && let Some(summary) = scan_repo_readonly(&entry.path(), &models_toml)
            {
                for nm in &summary.new_models {
                    new_models_set.insert(nm.clone());
                }
                for rm in &summary.removed_models {
                    removed_models_set.insert(rm.clone());
                }
                repos.push(summary);
            }
        }
    }
    repos.sort_by(|a, b| a.repo_name.cmp(&b.repo_name));

    let acked_models: BTreeSet<&str> = if since_ack {
        ack.as_ref()
            .map(|a| a.known_new_models.iter().map(String::as_str).collect())
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let acked_removed: BTreeSet<&str> = if since_ack {
        ack.as_ref()
            .map(|a| a.known_removed_models.iter().map(String::as_str).collect())
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let new_models: Vec<String> = new_models_set
        .into_iter()
        .filter(|m| !acked_models.contains(m.as_str()))
        .collect();
    let removed_models: Vec<String> = removed_models_set
        .into_iter()
        .filter(|m| !acked_removed.contains(m.as_str()))
        .collect();

    let has_actionable = is_actionable(
        issues.len(),
        new_panic_bytes,
        new_models.len() + removed_models.len(),
        &repos,
    );

    let mut lines = vec![format!(
        "LTG DOCTOR · actionable={} · issues={} · new_models={} · removed_models={} · new_panic_bytes={} · repos={}",
        has_actionable,
        issues.len(),
        new_models.len(),
        removed_models.len(),
        new_panic_bytes,
        repos.len()
    )];
    if !new_models.is_empty() {
        lines.push(format!("NEW_MODELS     {}", new_models.join(", ")));
    }
    if !removed_models.is_empty() {
        lines.push(format!("REMOVED_MODELS {}", removed_models.join(", ")));
    }
    for r in &repos {
        let drift_str = if r.schema_drift.is_empty() {
            "ok".to_string()
        } else {
            format!("DRIFT({})", r.schema_drift.join("; "))
        };
        lines.push(format!(
            "REPO        {} ({}) · 7d attempts={} overrides={} stalls={} open={} · t3_schema={} · inventory={}",
            r.repo_name,
            &r.repo_id[..r.repo_id.len().min(8)],
            r.attempts_7d,
            r.overrides_7d,
            r.infra_stalls_7d,
            r.open_reserved,
            drift_str,
            if r.inventory_stale { "stale" } else { "fresh" }
        ));
    }
    for repo in &repos {
        for w in &repo.warnings {
            lines.push(format!("WARN {} {w}", repo.repo_name));
        }
    }
    for iss in issues.iter().take(20) {
        lines.push(format!(
            "ISSUE       [{} | {} | {}] {} — {}",
            iss.id,
            iss.kind,
            iss.source,
            iss.repo_id.as_deref().unwrap_or("global"),
            iss.summary
        ));
    }
    if let Some(ref tail) = panic_tail {
        lines.push(format!("PANIC_TAIL\n{tail}"));
    }

    Ok(DoctorReport {
        checked_at: utc_now_iso(),
        since_ack,
        acked_at: ack.map(|a| a.acked_at),
        has_actionable,
        new_panic_bytes,
        panic_tail,
        new_models,
        removed_models,
        issues,
        repos,
        text: lines.join("\n"),
    })
}

// Warnings describe current operational state that `--ack` cannot clear, so
// they stay visible in the report but never make it actionable.
fn is_actionable(
    issues: usize,
    new_panic_bytes: u64,
    model_changes: usize,
    repos: &[RepoDoctorSummary],
) -> bool {
    issues > 0
        || new_panic_bytes > 0
        || model_changes > 0
        || repos.iter().any(|r| !r.schema_drift.is_empty())
}

pub fn ack_doctor(ltg_home: &Path) -> LtgResult<DoctorAck> {
    let report = run_doctor(ltg_home, false)?;
    let ack = DoctorAck {
        acked_at: utc_now_iso(),
        issues_lines: count_lines(&issues_path(ltg_home)),
        panic_log_bytes: fs::metadata(panic_log_path(ltg_home))
            .map(|m| m.len())
            .unwrap_or(0),
        known_new_models: report.new_models,
        known_removed_models: report.removed_models,
    };
    atomic_write_bytes(&ack_path(ltg_home), &serde_json::to_vec_pretty(&ack)?)?;
    Ok(ack)
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let token = raw
        .trim()
        .strip_prefix("ltg")
        .map(str::trim)
        .unwrap_or_else(|| raw.trim());
    let core = token.split(['-', '+', ' ']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn format_semver((major, minor, patch): (u64, u64, u64)) -> String {
    format!("{major}.{minor}.{patch}")
}

fn probe_ltg_version(exe: &Path) -> Option<(u64, u64, u64)> {
    let mut cmd = Command::new(exe);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_semver(&String::from_utf8_lossy(&out.stdout))
}

fn installed_version_record(bin_dir: &Path) -> Option<(u64, u64, u64)> {
    let raw = fs::read_to_string(bin_dir.join("installed.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    parse_semver(val["version"].as_str()?)
}

fn check_install_version(
    installed: Option<(u64, u64, u64)>,
    candidate: Option<(u64, u64, u64)>,
    from_exe: &Path,
    force: bool,
) -> LtgResult<()> {
    if !force
        && let (Some(cur), Some(new)) = (installed, candidate)
        && new < cur
    {
        return Err(LtgError::new(
            "downgrade_blocked",
            format!(
                "refusing to downgrade installed ltg {} to {} from {} (re-run from latest main, or pass --force)",
                format_semver(cur),
                format_semver(new),
                from_exe.display()
            ),
        ));
    }
    Ok(())
}

/// Hot-swap `%LOCALAPPDATA%\ltg\bin\ltg.exe` without killing running MCP processes.
pub fn self_install(ltg_home: &Path, from_exe: &Path) -> LtgResult<String> {
    self_install_with_force(ltg_home, from_exe, false)
}

/// Hot-swap `%LOCALAPPDATA%\ltg\bin\ltg.exe` with downgrade protection unless `force` is true.
pub fn self_install_with_force(ltg_home: &Path, from_exe: &Path, force: bool) -> LtgResult<String> {
    if !from_exe.is_file() {
        return Err(LtgError::new(
            "missing_binary",
            format!("source binary not found: {}", from_exe.display()),
        ));
    }
    let bin_dir = ltg_home.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let dst = bin_dir.join("ltg.exe");
    let installed_ver = if dst.is_file() {
        probe_ltg_version(&dst).or_else(|| installed_version_record(&bin_dir))
    } else {
        None
    };
    let candidate_ver = probe_ltg_version(from_exe);
    check_install_version(installed_ver, candidate_ver, from_exe, force)?;
    let staged = bin_dir.join(format!("ltg.exe.new.{}", std::process::id()));
    fs::copy(from_exe, &staged)?;
    let bytes = fs::metadata(&staged)?.len();
    let old_path = if dst.exists() {
        let old = bin_dir.join(format!("ltg.exe.old.{}.{}", std::process::id(), random_hex(3)));
        if let Err(e) = fs::rename(&dst, &old) {
            let _ = fs::remove_file(&staged);
            return Err(LtgError::new(
                "install_rename_old",
                format!("failed to move running ltg.exe aside: {e}"),
            ));
        }
        Some(old)
    } else {
        None
    };
    if let Err(e) = fs::rename(&staged, &dst) {
        let _ = fs::remove_file(&staged);
        if let Some(ref old) = old_path {
            let _ = fs::rename(old, &dst);
        }
        return Err(LtgError::new(
            "install_rename_new",
            format!("failed to activate new ltg.exe (rolled back): {e}"),
        ));
    }
    if let Some(ver) = candidate_ver {
        let rec = serde_json::json!({
            "version": format_semver(ver),
            "installed_at": utc_now_iso(),
        });
        let _ = atomic_write_bytes(&bin_dir.join("installed.json"), &serde_json::to_vec_pretty(&rec)?);
    }
    crate::catalog::sync_bundled(ltg_home)?;
    // Best-effort cleanup of previously retired binaries no longer held open.
    if let Ok(entries) = fs::read_dir(&bin_dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with("ltg.exe.old.") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    // Best-effort schema migration of existing repo DBs so running MCP servers immediately see
    // rolling-upgrade compatibility columns/triggers without waiting for a new CLI call.
    if let Ok(repos) = fs::read_dir(ltg_home.join("repos")) {
        for entry in repos.flatten() {
            let db_path = entry.path().join("state.db");
            if db_path.is_file() {
                let _ = crate::db::open_state_db(&db_path);
            }
        }
    }
    Ok(format!("Installed {} ({bytes} bytes)", dst.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tmp_home(tag: &str) -> std::path::PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ltg-doc-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn issue_append_redacts_dedupes_and_acks() {
        let home = tmp_home("issues");
        let id1 = append_harness_issue(
            &home,
            "bug",
            "agent",
            Some("repo1234"),
            Some("dup-key-1"),
            "Crash with Authorization: Bearer supersecretvalue1234567890",
            json!({"token": "sk-testsecretkey1234567890abcdef"}),
        )
        .unwrap();
        assert!(id1.is_some());

        // Same dedupe key within 24h is suppressed.
        let id2 = append_harness_issue(
            &home,
            "bug",
            "agent",
            Some("repo1234"),
            Some("dup-key-1"),
            "repeated",
            json!({}),
        )
        .unwrap();
        assert!(id2.is_none());

        let rep = run_doctor(&home, true).unwrap();
        assert!(rep.has_actionable);
        assert_eq!(rep.issues.len(), 1);
        assert!(!rep.issues[0].summary.contains("supersecretvalue1234567890"));
        assert!(!rep.issues[0].detail.to_string().contains("sk-testsecretkey1234567890abcdef"));

        ack_doctor(&home).unwrap();
        let rep2 = run_doctor(&home, true).unwrap();
        assert!(!rep2.has_actionable);
        assert!(rep2.issues.is_empty());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn warnings_alone_are_not_actionable_but_schema_drift_is() {
        let repo = |drift: &[&str], warnings: &[&str]| RepoDoctorSummary {
            repo_id: "r".into(),
            repo_name: "r".into(),
            inventory_stale: true,
            schema_drift: drift.iter().map(|s| s.to_string()).collect(),
            new_models: vec![],
            removed_models: vec![],
            infra_stalls_7d: 0,
            overrides_7d: 0,
            attempts_7d: 0,
            open_reserved: 0,
            warnings: warnings.iter().map(|s| s.to_string()).collect(),
        };
        let warned = [repo(&[], &["quota unknown or stale (pool)"])];
        assert!(!is_actionable(0, 0, 0, &warned));
        assert!(is_actionable(1, 0, 0, &warned));
        assert!(is_actionable(0, 1, 0, &warned));
        assert!(is_actionable(0, 0, 1, &warned));
        assert!(is_actionable(0, 0, 0, &[repo(&["t3 schema"], &[])]));
    }

    #[test]
    fn install_updates_only_unmodified_defaults() {
        let home = tmp_home("catalog");
        let models = home.join("models.toml");
        let old = "schema = 3\n# prior release";
        fs::write(&models, old).unwrap();
        fs::write(home.join("bundled.sha256"), crate::catalog::revision(old)).unwrap();
        crate::catalog::sync_bundled(&home).unwrap();
        assert_eq!(
            fs::read_to_string(&models).unwrap(),
            crate::common::DEFAULT_MODELS_TOML
        );
        assert_eq!(
            fs::read_to_string(home.join("models.toml.previous")).unwrap(),
            old
        );
        fs::write(&models, "custom!").unwrap();
        crate::catalog::sync_bundled(&home).unwrap();
        assert_eq!(fs::read_to_string(&models).unwrap(), "custom!");
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn self_install_swaps_existing_binary() {
        let home = tmp_home("install");
        let src1 = home.join("v1.exe");
        let src2 = home.join("v2.exe");
        fs::write(&src1, b"binary-v1").unwrap();
        fs::write(&src2, b"binary-v2-longer").unwrap();

        self_install(&home, &src1).unwrap();
        assert_eq!(fs::read(home.join("bin").join("ltg.exe")).unwrap(), b"binary-v1");

        self_install(&home, &src2).unwrap();
        assert_eq!(fs::read(home.join("bin").join("ltg.exe")).unwrap(), b"binary-v2-longer");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn self_install_blocks_downgrade_unless_forced() {
        assert_eq!(parse_semver("ltg 2.3.0\r\n"), Some((2, 3, 0)));
        assert_eq!(parse_semver("2.2.3-rc1"), Some((2, 2, 3)));
        assert_eq!(parse_semver("invalid"), None);

        let src = Path::new("target/release/ltg.exe");
        let err = check_install_version(Some((2, 3, 0)), Some((2, 2, 3)), src, false).unwrap_err();
        assert_eq!(err.code, "downgrade_blocked");
        assert!(check_install_version(Some((2, 3, 0)), Some((2, 2, 3)), src, true).is_ok());
        assert!(check_install_version(Some((2, 3, 0)), Some((2, 3, 0)), src, false).is_ok());
        assert!(check_install_version(Some((2, 2, 3)), Some((2, 3, 0)), src, false).is_ok());
        assert!(check_install_version(None, Some((2, 2, 3)), src, false).is_ok());
    }

    #[test]
    fn curl_webhook_stdin_escapes_quotes_and_newlines() {
        let cfg = build_curl_webhook_stdin(
            "https://hooks.example.com/v1/webhooks/demo",
            r#"{"kind":"bug","id":"iss-1"}"#,
        );
        assert!(cfg.contains("url = \"https://hooks.example.com/v1/webhooks/demo\""));
        assert!(cfg.contains("request = \"POST\""));
        assert!(cfg.contains(r#"data = "{\"kind\":\"bug\",\"id\":\"iss-1\"}""#));
    }
}
