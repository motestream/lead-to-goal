use crate::common::{LtgError, LtgResult, utc_now_iso};
use crate::db;
use crate::trace::IngestReport;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ORCA_ROLL_TURNS: i64 = 16;
const ORCA_CMD_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostKind {
    T3,
    Orca,
}

impl HostKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::T3 => "t3",
            Self::Orca => "orca",
        }
    }

    pub fn parse(s: &str) -> LtgResult<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "t3" => Ok(Self::T3),
            "orca" => Ok(Self::Orca),
            _ => Err(LtgError::new(
                "invalid_host",
                format!("unknown host '{s}'; expected 't3' or 'orca'"),
            )),
        }
    }
}

/// Detect whether the caller runs inside T3 Code or Orca.
/// Priority: explicit MCP arg -> `LTG_HOST` env var -> Orca env vars -> default `t3`.
pub fn detect_host(explicit: Option<&str>) -> LtgResult<HostKind> {
    if let Some(h) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return HostKind::parse(h);
    }
    if let Ok(env_host) = std::env::var("LTG_HOST")
        && !env_host.trim().is_empty()
    {
        return HostKind::parse(&env_host);
    }
    let has_t3 = std::env::var_os("T3CODE_THREAD_ID").is_some();
    let has_orca = [
        "ORCA_AGENT_SESSION_ID",
        "ORCA_TERMINAL_HANDLE",
        "ORCA_PANE_KEY",
        "ORCA_ENVIRONMENT",
        "ORCA_WORKSPACE_PATH",
    ]
    .iter()
    .any(|k| std::env::var_os(k).is_some());
    if has_orca && !has_t3 {
        Ok(HostKind::Orca)
    } else {
        Ok(HostKind::T3)
    }
}

pub fn find_orca_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LTG_ORCA_EXE").filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let candidate = PathBuf::from(local)
            .join("Programs")
            .join("orca")
            .join("resources")
            .join("bin")
            .join("orca.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for dir in std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
    {
        for name in ["orca.exe", "orca"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn provider_to_orca_agent(provider_instance: &str) -> &str {
    match provider_instance {
        "claudeAgent" | "claude" => "claude",
        "codex" => "codex",
        "antigravity" => "antigravity",
        "opencode" => "opencode",
        other => other,
    }
}

pub fn orca_agent_to_provider(agent: &str) -> &str {
    match agent {
        "claude" | "claudeAgent" => "claudeAgent",
        "codex" => "codex",
        "antigravity" => "antigravity",
        "opencode" => "opencode",
        other => other,
    }
}

fn ps1_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[allow(clippy::too_many_arguments)]
pub fn build_worker_start_args(
    orca_exe: Option<&Path>,
    repo_short: &str,
    attempt_id: &str,
    provider_instance: &str,
    model: &str,
    effort: &str,
    isolation: &str,
    display_title: &str,
    spec_file: &Path,
) -> Value {
    let exe_str = orca_exe
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "orca.exe".to_string());
    let agent = provider_to_orca_agent(provider_instance);
    let worktree_mode = if isolation == "worktree" {
        "new-child"
    } else {
        "current"
    };
    let spec_str = spec_file.to_string_lossy().into_owned();
    let tagged_title = format!("[ltg:{repo_short}:{attempt_id}] {display_title}");

    // Note: `--retry-request` is intentionally omitted on initial worker-start because
    // Orca >=1.4.305 requires an Orca-issued UUID from a previous request.
    let mut argv = vec![
        "orchestration".to_string(),
        "worker-start".to_string(),
        "--environment".to_string(),
        "local".to_string(),
        "--spec-file".to_string(),
        spec_str.clone(),
        "--agent".to_string(),
        agent.to_string(),
        "--model".to_string(),
        model.to_string(),
    ];
    // Per `orca orchestration worker-start --help`, OpenCode does not accept --effort.
    let emitted_effort = if agent == "opencode" {
        None
    } else {
        argv.push("--effort".to_string());
        argv.push(effort.to_string());
        Some(effort)
    };
    argv.push("--worktree".to_string());
    argv.push(worktree_mode.to_string());
    // Per `orca orchestration worker-start --help`, creation flags (--name, --display-name)
    // are valid only for new worktrees and rejected for `current`.
    if worktree_mode == "new-child" {
        argv.push("--name".to_string());
        argv.push(format!("ltg-{repo_short}-{attempt_id}"));
        argv.push("--display-name".to_string());
        argv.push(display_title.to_string());
    }
    argv.push("--task-title".to_string());
    argv.push(tagged_title.clone());
    argv.push("--json".to_string());

    let mut cmd_parts = vec!["&".to_string(), ps1_quote(&exe_str)];
    cmd_parts.extend(argv.iter().map(|a| ps1_quote(a)));
    let command_ps1 = cmd_parts.join(" ");

    json!({
        "exe": exe_str,
        "argv": argv,
        "command_ps1": command_ps1,
        "agent": agent,
        "model": model,
        "effort": emitted_effort,
        "worktree_mode": worktree_mode,
        "spec_file": spec_str,
        "task_title": tagged_title,
    })
}

pub fn build_roll_command(orca_exe: Option<&Path>, driver: &crate::route::RouteDecision) -> Value {
    let exe_str = orca_exe
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "orca.exe".to_string());
    let agent_id = provider_to_orca_agent(&driver.provider_instance);
    let mut argv = vec![
        "agent".to_string(),
        "launch".to_string(),
        "--environment".to_string(),
        "local".to_string(),
        "--agent".to_string(),
        agent_id.to_string(),
        "--model".to_string(),
        driver.model.clone(),
        "--worktree".to_string(),
        "current".to_string(),
        "--prompt".to_string(),
        "Resume this project as the sole main driver. Call ltg_wake with host=orca and your session ID, then follow the project contract.".to_string(),
        "--json".to_string(),
    ];
    if agent_id != "opencode" {
        argv.extend(["--effort".to_string(), driver.effort_value.clone()]);
    }
    let mut cmd_parts = vec!["&".to_string(), ps1_quote(&exe_str)];
    cmd_parts.extend(argv.iter().map(|a| ps1_quote(a)));
    json!({
        "exe": exe_str,
        "argv": argv,
        "command_ps1": cmd_parts.join(" "),
    })
}

fn run_orca_json(orca_exe: &Path, args: &[&str]) -> Option<Value> {
    let mut child = Command::new(orca_exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + ORCA_CMD_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    if !status.is_some_and(|s| s.success()) {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub fn is_orca_reachable(orca_exe: &Path) -> bool {
    run_orca_json(orca_exe, &["status", "--json"])
        .and_then(|v| v.pointer("/result/runtime/reachable").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Normalize Orca's `agent installed` + per-agent `agent models` JSON into the
/// canonical `{ "providers": [ { "providerInstanceId", "canRunChildTask", "models": [...] } ] }`
/// shape expected by `route::select_route` and `detect_new_models`.
/// Short alias entries where `resolvedModel` differs from `id` (e.g. `opus` -> `claude-opus-5-5`)
/// are omitted so they do not trigger false `NEW_MODELS` alerts.
pub fn normalize_orca_capabilities(
    installed_agents: &[String],
    per_agent_models: &[(String, Value)],
) -> Value {
    let installed_set: HashSet<&str> = installed_agents.iter().map(String::as_str).collect();
    let mut providers = Vec::new();
    for (agent, raw) in per_agent_models {
        let pid = orca_agent_to_provider(agent);
        let models_arr = raw
            .pointer("/result/models")
            .or_else(|| raw.get("models"))
            .and_then(Value::as_array);
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        if let Some(arr) = models_arr {
            for m in arr {
                let id = m
                    .as_str()
                    .or_else(|| m.get("id").or_else(|| m.get("model")).and_then(Value::as_str));
                let Some(id) = id else {
                    continue;
                };
                if let Some(resolved) = m.get("resolvedModel").and_then(Value::as_str)
                    && !resolved.is_empty()
                    && resolved != id
                {
                    // Skip shorthand alias (e.g. `opus`, `fable`, `sonnet`, `haiku`).
                    continue;
                }
                if seen.insert(id.to_string()) {
                    let efforts_known = m
                        .get("effortsKnown")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let mut efforts = Vec::new();
                    if efforts_known
                        && let Some(eff_arr) = m.get("efforts").and_then(Value::as_array)
                    {
                        for e in eff_arr {
                            if let Some(val) = e
                                .as_str()
                                .or_else(|| e.get("value").and_then(Value::as_str))
                                .filter(|s| !s.is_empty())
                                && !efforts.iter().any(|x: &String| x == val)
                            {
                                efforts.push(val.to_string());
                            }
                        }
                    }
                    if efforts.is_empty() {
                        models.push(json!({"id": id}));
                    } else {
                        models.push(json!({"id": id, "efforts": efforts}));
                    }
                }
            }
        }
        providers.push(json!({
            "providerInstanceId": pid,
            "orcaAgentId": agent,
            "canRunChildTask": installed_set.is_empty() || installed_set.contains(agent.as_str()),
            "constraints": [],
            "models": models,
        }));
    }
    json!({
        "host": "orca",
        "providers": providers,
    })
}

pub fn collect_orca_capabilities(orca_exe: &Path) -> Option<Value> {
    if !is_orca_reachable(orca_exe) {
        return None;
    }
    let installed_raw = run_orca_json(
        orca_exe,
        &["agent", "installed", "--environment", "local", "--json"],
    )?;
    let mut installed = Vec::new();
    if let Some(arr) = installed_raw
        .pointer("/result/agents")
        .or_else(|| installed_raw.get("agents"))
        .or_else(|| installed_raw.get("result"))
        .and_then(Value::as_array)
    {
        for item in arr {
            if let Some(id) = item
                .as_str()
                .or_else(|| item.get("id").or_else(|| item.get("agent")).and_then(Value::as_str))
            {
                installed.push(id.to_string());
            }
        }
    }
    let supported = ["claude", "codex", "antigravity", "opencode"];
    let mut per_agent = Vec::new();
    for agent in supported {
        if !installed.is_empty() && !installed.iter().any(|a| a == agent) {
            continue;
        }
        if let Some(models_val) = run_orca_json(
            orca_exe,
            &["agent", "models", "--environment", "local", "--agent", agent, "--json"],
        ) {
            per_agent.push((agent.to_string(), models_val));
        }
    }
    if per_agent.is_empty() {
        return None;
    }
    Some(normalize_orca_capabilities(&installed, &per_agent))
}

#[derive(Debug, Clone)]
struct OrcaAgentRow {
    session_id: String,
    state: String,
    worktree_path: Option<String>,
    branch: Option<String>,
    repo: Option<String>,
    workspace: Option<String>,
    title: String,
}

fn parse_orca_agent_list(raw: &Value) -> Option<Vec<OrcaAgentRow>> {
    let arr = raw
        .pointer("/result/agents")
        .or_else(|| raw.get("agents"))
        .or_else(|| raw.get("result"))
        .and_then(Value::as_array)?;
    let rows = arr
        .iter()
        .filter_map(|item| {
            let session_id = item
                .get("orcaSessionId")
                .or_else(|| item.get("id"))
                .or_else(|| item.get("sessionId"))
                .and_then(Value::as_str)?
                .to_string();
            let state = item
                .get("state")
                .or_else(|| item.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let worktree_path = item
                .get("worktreePath")
                .or_else(|| item.get("worktree_path"))
                .or_else(|| item.get("cwd"))
                .or_else(|| item.pointer("/worktree/path"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let branch = item
                .get("branch")
                .or_else(|| item.pointer("/worktree/branch"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let repo = item
                .get("repo")
                .or_else(|| item.get("worktreeId"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let workspace = item
                .get("workspace")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let title = item
                .get("title")
                .or_else(|| item.get("displayName"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(OrcaAgentRow {
                session_id,
                state,
                worktree_path,
                branch,
                repo,
                workspace,
                title,
            })
        })
        .collect();
    Some(rows)
}

fn reconcile_orca_agents(
    state_conn: &mut Connection,
    repo_short: &str,
    repo_name: Option<&str>,
    agents: &[OrcaAgentRow],
) -> LtgResult<usize> {
    let open = db::list_attempts_recent(state_conn, usize::MAX)?;
    let mut updated = 0usize;
    let now = utc_now_iso();
    for att in open {
        let active = matches!(att.status.as_str(), "reserved" | "running");
        if (!active && att.t3_thread_id.is_some()) || att.t3_task_id.is_some() {
            continue;
        }
        let exact_tag = format!("[ltg:{repo_short}:{}]", att.id);
        let exact_wt = format!("ltg-{repo_short}-{}", att.id);

        // Priority 1: already bound session ID.
        let by_session = att.t3_thread_id.as_deref().and_then(|sid| {
            agents.iter().find(|ag| ag.session_id == sid)
        });
        // Priority 2: repo-scoped tag in title, workspace, branch, or path (prevents cross-repo collisions).
        let by_scoped_id = if by_session.is_none() {
            let matches: Vec<&OrcaAgentRow> = agents
                .iter()
                .filter(|ag| {
                    let repo_ok = match (repo_name, ag.repo.as_deref()) {
                        (Some(expected), Some(actual)) => {
                            actual.eq_ignore_ascii_case(expected) || actual.contains(expected)
                        }
                        _ => true,
                    };
                    repo_ok
                        && (ag.title.contains(&exact_tag)
                            || ag.workspace.as_deref().is_some_and(|w| w.contains(&exact_wt))
                            || ag.worktree_path.as_deref().is_some_and(|p| p.contains(&exact_wt))
                            || ag.branch.as_deref().is_some_and(|b| b.contains(&exact_wt)))
                })
                .collect();
            if matches.len() == 1 {
                Some(matches[0])
            } else {
                None
            }
        } else {
            None
        };

        let Some(ag) = by_session.or(by_scoped_id) else {
            continue;
        };
        if !active {
            updated += state_conn.execute(
                "UPDATE attempts SET t3_thread_id=?1 WHERE id=?2 AND t3_thread_id IS NULL",
                rusqlite::params![ag.session_id, att.id],
            )?;
            continue;
        }
        let new_status = match ag.state.as_str() {
            "working" | "running" => "running",
            "waiting" | "blocked" => "waiting",
            "failed" | "interrupted" | "cancelled" => "infra_stall",
            "done" | "completed" => "closed",
            _ => att.status.as_str(),
        };
        let wt_state =
            if ag.worktree_path.is_some() && att.isolation == "worktree" && att.kind != "review" {
                "open"
            } else {
                att.worktree_state.as_str()
            };
        let tx = state_conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed=tx.execute(
            "UPDATE attempts
             SET t3_thread_id = COALESCE(t3_thread_id, ?1),
                 branch_name = COALESCE(branch_name, ?2),
                 worktree_path = COALESCE(worktree_path, ?3),
                 worktree_state = ?4,
                 status = ?5,
                 last_event_at = ?6,closed_at=CASE WHEN ?5='closed' THEN COALESCE(closed_at,?6) ELSE closed_at END
             WHERE id = ?7 AND status IN ('reserved','running') AND (t3_thread_id IS NULL OR t3_thread_id=?1)",
            rusqlite::params![
                ag.session_id,
                ag.branch,
                ag.worktree_path,
                wt_state,
                new_status,
                now,
                att.id,
            ],
        )?;
        if changed > 0 && new_status == "waiting" {
            let id = db::next_seq_id(&tx, "w")?;
            tx.execute("INSERT INTO waits(id,attempt_id,kind,label,created_at) VALUES(?1,?2,'human_decision',?3,?4)",
                rusqlite::params![id,att.id,format!("Orca {}: check blocked worker and resolve",att.id),now])?;
        }
        tx.commit()?;
        updated += changed;
    }
    Ok(updated)
}

/// Reconcile Orca live worker states and driver session turn counter into `state.db`.
pub fn ingest_orca_trace(
    state_conn: &mut Connection,
    orca_exe: Option<&Path>,
    repo_id: &str,
    repo_root: &Path,
    driver_session_id: Option<&str>,
) -> LtgResult<IngestReport> {
    let mut report = IngestReport::default();

    let sid = driver_session_id
        .map(str::to_owned)
        .or_else(|| std::env::var("ORCA_AGENT_SESSION_ID").ok())
        .filter(|s| !s.is_empty());
    if let Some(ref current_sid) = sid {
        report.driver_provider_thread_id = Some(current_sid.clone());
        let prev_sid = db::get_meta(state_conn, "orca_driver_session_id")?
            .and_then(|v| v.as_str().map(str::to_owned));
        let prev_turns = db::get_meta(state_conn, "orca_driver_turns")?
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let turns = if prev_sid.as_deref() == Some(current_sid.as_str()) {
            prev_turns + 1
        } else {
            1
        };
        db::set_meta(state_conn, "orca_driver_session_id", &json!(current_sid))?;
        db::set_meta(state_conn, "orca_driver_turns", &json!(turns))?;
        report.driver_session_turns = turns;
        if turns >= ORCA_ROLL_TURNS {
            report.note = Some(format!("orca driver session reached {turns} wakes"));
        }
    }

    let Some(exe) = orca_exe else {
        report.stale = true;
        report.note = Some("orca.exe not found".to_string());
        return Ok(report);
    };
    if !is_orca_reachable(exe) {
        report.stale = true;
        report.note = Some("orca runtime not running".to_string());
        return Ok(report);
    }
    let Some(raw) = run_orca_json(exe, &["agent", "list", "--environment", "local", "--json"]) else {
        report.stale = true;
        report.note = Some("orca agent list failed".to_string());
        return Ok(report);
    };
    let Some(agents) = parse_orca_agent_list(&raw) else {
        report.stale = true;
        report.schema_drift.push("orca agent list JSON envelope unrecognized".to_string());
        report.note = Some("orca agent list schema drift".to_string());
        return Ok(report);
    };
    let repo_short = &repo_id[..repo_id.len().min(8)];
    let repo_name = repo_root.file_name().and_then(|n| n.to_str());
    report.subagents_seen = agents.len();
    report.attempts_updated = reconcile_orca_agents(state_conn, repo_short, repo_name, &agents)?;
    Ok(report)
}

pub fn should_roll_orca(ingest: &IngestReport) -> bool {
    ingest.driver_session_turns >= ORCA_ROLL_TURNS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_agent_mapping_roundtrips() {
        assert_eq!(provider_to_orca_agent("claudeAgent"), "claude");
        assert_eq!(orca_agent_to_provider("claude"), "claudeAgent");
        assert_eq!(provider_to_orca_agent("codex"), "codex");
        assert_eq!(provider_to_orca_agent("antigravity"), "antigravity");
        assert_eq!(provider_to_orca_agent("opencode"), "opencode");
    }

    #[test]
    fn worker_start_args_omit_retry_request_and_respect_orca_rules() {
        let exe = Path::new(r"C:\orca\orca.exe");
        let spec = Path::new(r"C:\ltg\briefs\a0007.md");

        let wt = build_worker_start_args(
            Some(exe),
            "73d4001a",
            "a0007",
            "claudeAgent",
            "claude-opus-5-5",
            "xhigh",
            "worktree",
            "[claude-opus-5-5 / xhigh] Implement parser",
            spec,
        );
        let argv: Vec<&str> = wt["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(argv.contains(&"claude"));
        assert!(argv.contains(&"--effort"));
        assert!(argv.contains(&"xhigh"));
        assert!(argv.contains(&"new-child"));
        assert!(argv.contains(&"--name"));
        assert!(argv.contains(&"ltg-73d4001a-a0007"));
        assert!(argv.contains(&"--display-name"));
        assert!(wt["task_title"].as_str().unwrap().starts_with("[ltg:73d4001a:a0007] "));
        // Must NEVER pass --retry-request on initial start (Orca requires its own UUID).
        assert!(!argv.contains(&"--retry-request"));
        assert!(wt.get("retry_request").is_none());

        let sh = build_worker_start_args(
            Some(exe),
            "73d4001a",
            "a0008",
            "opencode",
            "google-ai-plan/gemini-3.5-flash-lite",
            "low",
            "shared",
            "[flash-lite / low] Inspect logs",
            spec,
        );
        let argv_sh: Vec<&str> = sh["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(argv_sh.contains(&"opencode"));
        assert!(argv_sh.contains(&"current"));
        assert!(!argv_sh.contains(&"--effort"));
        assert!(!argv_sh.contains(&"--name"));
        assert!(!argv_sh.contains(&"--display-name"));
        assert!(!argv_sh.contains(&"--retry-request"));
    }

    #[test]
    fn normalize_orca_capabilities_skips_aliases_and_maps_claude() {
        let installed = vec!["claude".into(), "codex".into()];
        let per_agent = vec![
            (
                "claude".into(),
                json!({"result": {"models": [
                    {"id": "opus", "resolvedModel": "claude-opus-5-5"},
                    {"id": "claude-opus-5-5", "resolvedModel": "claude-opus-5-5"},
                    {"id": "claude-sonnet-5-5"}
                ]}}),
            ),
            (
                "codex".into(),
                json!({"result": {"models": [{"id": "gpt-6.2-sol"}]}}),
            ),
        ];
        let norm = normalize_orca_capabilities(&installed, &per_agent);
        let providers = norm["providers"].as_array().unwrap();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0]["providerInstanceId"], "claudeAgent");
        let ids: Vec<&str> = providers[0]["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["claude-opus-5-5", "claude-sonnet-5-5"]);
    }

    #[test]
    fn normalize_orca_capabilities_preserves_model_efforts() {
        let installed = vec!["antigravity".into(), "claude".into(), "opencode".into()];
        let per_agent = vec![
            (
                "antigravity".into(),
                json!({"result": {"models": [
                    {
                        "id": "gemini-4-neon",
                        "efforts": [
                            {"value": "low", "label": "Low"},
                            {"value": "medium", "label": "Medium"},
                            {"value": "high", "label": "High"}
                        ]
                    }
                ]}}),
            ),
            (
                "claude".into(),
                json!({"result": {"models": [
                    {
                        "id": "claude-fable-5-2",
                        "resolvedModel": "claude-fable-5-2",
                        "efforts": [
                            {"value": "low"},
                            {"value": "medium"},
                            {"value": "high"},
                            {"value": "xhigh"},
                            {"value": "max"}
                        ],
                        "chatEfforts": [{"value": "ultracode"}]
                    }
                ]}}),
            ),
            (
                "opencode".into(),
                json!({"result": {"models": [
                    {"id": "google-ai-plan/gemini-4-neon", "efforts": [], "effortsKnown": false}
                ]}}),
            ),
        ];
        let norm = normalize_orca_capabilities(&installed, &per_agent);
        let providers = norm["providers"].as_array().unwrap();
        assert_eq!(
            providers[0]["models"][0]["efforts"],
            json!(["low", "medium", "high"])
        );
        assert_eq!(
            providers[1]["models"][0]["efforts"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert!(providers[2]["models"][0].get("efforts").is_none());
    }

    #[test]
    fn reconcile_orca_agents_uses_repo_scoped_ids_and_handles_done() {
        let path = std::env::temp_dir().join(format!("ltg_orca_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut conn = db::open_state_db(&path).unwrap();
        db::insert_attempt(
            &conn,
            &db::NewAttempt {
                id: "a0001".into(),
                epoch: 1,
                generation: 1,
                client_request_id: "req-1".into(),
                parent_attempt_id: None,
                lineage_id: None,
                kind: "edit".into(),
                rung: 1,
                underlying_vendor: "openai".into(),
                provider_instance: "codex".into(),
                model: "gpt-6.2-sol".into(),
                effort_key: "reasoningEffort".into(),
                effort_value: "medium".into(),
                quota_pools_json: r#"["codex-weekly"]"#.into(),
                is_override: false,
                override_reason: None,
                isolation: "worktree".into(),
                base_oid: "abc".into(),
                branch_name: None,
                worktree_path: None,
                title: "Implement test".into(),
                objective: "Test".into(),
                check_id: None,
                scope_json: "[]".into(),
                brief_path: None,
                bound_card_ids_json: "[]".into(),
                is_withheld_control: false,
                bet_json: None,
            },
        )
        .unwrap();

        // Worker from ANOTHER repo with same attempt id a0001 must NOT match!
        let other_repo = json!({
            "result": {
                "agents": [
                    {
                        "orcaSessionId": "orca_session_id:other",
                        "state": "working",
                        "repo": "other-repo",
                        "workspace": "ltg-99999999-a0001",
                        "title": "[ltg:99999999:a0001] Implement test"
                    },
                    {
                        "orcaSessionId": "orca_session_id:mine",
                        "state": "done",
                        "repo": "my-repo",
                        "workspace": "ltg-12345678-a0001",
                        "title": "[ltg:12345678:a0001] [gpt-6.2-sol / medium] Implement test"
                    }
                ]
            }
        });
        let agents = parse_orca_agent_list(&other_repo).unwrap();
        assert_eq!(agents.len(), 2);
        assert_eq!(
            reconcile_orca_agents(&mut conn, "12345678", Some("my-repo"), &agents).unwrap(),
            1
        );
        let att = db::get_attempt(&conn, "a0001").unwrap().unwrap();
        assert_eq!(att.t3_thread_id.as_deref(), Some("orca_session_id:mine"));
        assert_eq!(att.status, "closed");
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }
}
