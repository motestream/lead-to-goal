#![allow(dead_code)]

pub mod ask;
pub mod common;
pub mod catalog;
pub mod db;
pub mod doctor;
pub mod git;
mod guard;
pub mod hook;
pub mod mcp;
pub mod orca;
pub mod quota;
pub mod redact;
pub mod reminder;
pub mod route;
pub mod runner;
pub mod trace;
pub mod win;

use crate::common::{LtgError, LtgResult, RepoLayout};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: ltg <command>
  mcp
  init [--cwd <dir>] (--goal <text> | --goal-file <p>) (--rules <text> | --rules-file <p>)
  trust [--cwd <dir>]
  upgrade [--cwd <dir>] [--apply]
  guard enable --project <id> --thread <id> [--cwd <dir>]
  guard hold|resume|alert [--cwd <dir>]
  guard receiver [--cwd <dir>]   (reads this project's alert webhook URL from stdin)
  guard status|scan|pending|restart-check
  baseline [--cwd <dir>] --expect-oid <oid> --reason <text>
  reconcile [--cwd <dir>] --host t3|orca [--driver-thread <id>]
  status [--cwd <dir>] [--days <n>] [--json]
  relay decide|create|status|audit-baton|dispatch|eval|select|abort|rollback [--cwd <dir>]
    [--thread <driver>] [--objective <id>] [--mode auto|normal|relay|swarm] [--relay <id>] [--attempt <id>]
    [--epoch <n> --generation <n> --seq <n> --key <id>] [--reason <text>]
  x [--timeout <s>] [--check <id>] [--attempt <id>] [--cwd <dir>] (--ps1-b64 <b64> | -- <exe> <args...>)
  slice <sha_prefix> [--cwd <dir>] [--lines A:B] [--grep RE] [-C <n>]
  close <attempt_id> [--cwd <dir>] [--status done|failed|waiting] [--summary <text>] [--from <path>] [--review-by <utc>] [--verdict approve|changes_requested --reviewed-hash <hash>]
  hook --harness <claude|codex|antigravity> [--shadow]
  install [--harness claude] [--shadow] [--no-trigger] [--exe <path>]
  uninstall [--harness claude]
  quota use <alias|local> [--cwd <dir>]
  quota refresh <alias> [--monitor]
  quota prefer [<pool> --until <date|time|3d> | [<pool>] --clear]   (every project; repeat for more pools; no arguments shows them)
  quota set <pool> <rem_pct> <reset_iso> [--cwd <dir>]
  quota exhaust <pool> [--cwd <dir>]
  wt gc [--cwd <dir>] [--apply --confirmed-terminal <attempt_id>]
  doctor [--since-ack] [--ack [--issue <id,...>]] [--json]
  doctor defer <provider/model> --reason <text> [--until 3d|<time>] [--notes <text> | --notes-file <p>]
  doctor resolve <provider/model>
  models check
  models refresh --host t3|orca [--cwd <dir>]   (T3 reads capabilities JSON from stdin)
  report --summary <text> [--kind bug|ux|routing] [--cwd <dir>]
  strategy check|status|bridge [--cwd <dir>] [--thread <driver>]
  strategy event|outcome --kind <kind> --ref <id> --thread <driver> [--wait-seconds <n>] [--cwd <dir>]
  reminder list [--cwd <dir>] [--json] [--no-prompt]
  reminder add [<id>] --name <text> (--prompt <text> | --prompt-file <p>) (--every 12h | --times 09:00,21:00 [--weekdays mon,thu] [--monthdays 1,15] | --at <time>) [--utc-offset local|+09:00] [--kind <kind>] [--first-due now|6h|<time>] [--disable]
  reminder update <id> [any add option] [--next-due now|6h|<time>] [--enable|--disable]
  reminder done <id> [--note <text>] | reminder snooze <id> --until 6h|<time> | reminder remove <id>
  ask list [--cwd <dir>] [--all] [--json]
  ask <add|update|answer|ack|withdraw|bind> [<id>] --file <args.json> [--cwd <dir>]
  orca capabilities [--json]
  self-install [--from <path>] [--force]
  --version | --help";

/// Flags and positionals of one subcommand; `rest` is everything after `--`.
#[derive(Debug, Default)]
struct Opts {
    values: Vec<(String, String)>,
    switches: Vec<String>,
    positional: Vec<String>,
    rest: Vec<String>,
}

impl Opts {
    fn parse(args: &[String], valued: &[&str], switches: &[&str]) -> Result<Self, String> {
        let mut o = Opts::default();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--" {
                o.rest = it.cloned().collect();
                break;
            } else if valued.contains(&a.as_str()) {
                let v = it.next().ok_or_else(|| format!("{a} needs a value"))?;
                o.values.push((a.clone(), v.clone()));
            } else if switches.contains(&a.as_str()) {
                o.switches.push(a.clone());
            } else if a.starts_with('-') && a.len() > 1 {
                return Err(format!("unknown option {a}"));
            } else {
                o.positional.push(a.clone());
            }
        }
        Ok(o)
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.values.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn has(&self, key: &str) -> bool {
        self.switches.iter().any(|s| s == key)
    }

    fn num<T: std::str::FromStr>(&self, key: &str, default: T) -> Result<T, String> {
        match self.get(key) {
            Some(v) => v.parse().map_err(|_| format!("invalid number for {key}: {v}")),
            None => Ok(default),
        }
    }
}

/// Parses a subcommand's arguments and checks its positional count (`--` only for `x`).
fn opts(args: &[String], valued: &[&str], switches: &[&str], positional: usize) -> Result<Opts, String> {
    let o = Opts::parse(args, valued, switches)?;
    if o.positional.len() != positional || !o.rest.is_empty() {
        return Err("unexpected or missing arguments".into());
    }
    Ok(o)
}

fn parse_exec(args: &[String]) -> Result<runner::ExecArgs, String> {
    let o = Opts::parse(args, &["--timeout", "--check", "--attempt", "--cwd", "--ps1-b64"], &[])?;
    if !o.positional.is_empty() {
        return Err("put the command after `--`".into());
    }
    let e = runner::ExecArgs {
        timeout_s: o.num("--timeout", 600)?,
        check_id: o.get("--check").map(str::to_string),
        attempt_id: o.get("--attempt").map(str::to_string),
        cwd: o.get("--cwd").map(PathBuf::from),
        ps1_b64: o.get("--ps1-b64").map(str::to_string),
        cmd: o.rest,
    };
    let sources = [e.check_id.is_some(), e.ps1_b64.is_some(), !e.cmd.is_empty()];
    if sources.into_iter().filter(|&s| s).count() != 1 {
        return Err("give exactly one of --check, --ps1-b64 or `-- <exe> ...`".into());
    }
    if e.timeout_s == 0 {
        return Err("--timeout must be positive".into());
    }
    Ok(e)
}

fn cwd_of(o: &Opts) -> LtgResult<PathBuf> {
    Ok(match o.get("--cwd") {
        Some(dir) => std::path::absolute(dir)?,
        None => std::env::current_dir()?,
    })
}

fn text_or_file(o: &Opts, key: &str, file_key: &str) -> LtgResult<String> {
    match (o.get(key), o.get(file_key)) {
        (Some(text), None) => Ok(text.to_string()),
        (None, Some(path)) => Ok(redact::decode_console_bytes(&std::fs::read(path)?)
            .trim_start_matches('\u{feff}')
            .to_string()),
        _ => Err(LtgError::new("usage", format!("give exactly one of {key} or {file_key}"))),
    }
}

fn optional_text_or_file(o: &Opts, key: &str, file_key: &str) -> LtgResult<Option<String>> {
    match (o.get(key), o.get(file_key)) {
        (Some(text), None) => Ok(Some(text.to_string())),
        (None, Some(path)) => Ok(Some(
            redact::decode_console_bytes(&std::fs::read(path)?)
                .trim_start_matches('\u{feff}')
                .to_string(),
        )),
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err(LtgError::new("usage", format!("give at most one of {key} or {file_key}"))),
    }
}

fn pretty(v: &Value) -> LtgResult<String> {
    Ok(serde_json::to_string_pretty(v)?)
}

fn repo_layout(cwd: &Path) -> LtgResult<RepoLayout> {
    let (repo_id, _, _) = git::compute_repo_id(cwd)?;
    let layout = RepoLayout::for_repo(&common::ltg_home_dir()?, &repo_id);
    if !layout.state_db.exists() {
        return Err(LtgError::new("no_state_db", "no ltg state for this repository"));
    }
    Ok(layout)
}

fn quota_set(cwd: &Path, pool: &str, pct: f64, reset_at: &str) -> LtgResult<String> {
    if reset_at.eq_ignore_ascii_case("exhausted") {
        if pct != 0.0 {
            return Err(LtgError::new("usage", "exhausted status requires rem_pct 0"));
        }
        return quota_exhaust(cwd, pool);
    }
    if !(0.0..=100.0).contains(&pct) || common::parse_iso_to_epoch_secs(reset_at).is_none() {
        return Err(LtgError::new("usage", "need rem_pct in 0..=100 and reset as YYYY-MM-DDTHH:MM:SSZ (or use `quota exhaust <pool>`)"));
    }
    let fence = db::get_fence(&db::open_state_db(&repo_layout(cwd)?.state_db)?)?;
    pretty(&mcp::handle_tool_call(
        "ltg_settle",
        &json!({
            "cwd": cwd, "epoch": fence.epoch, "generation": fence.generation,
            "action": "quota", "pool": pool, "remaining_pct": pct, "reset_at": reset_at,
        }),
    )?)
}

fn quota_exhaust(cwd: &Path, pool: &str) -> LtgResult<String> {
    let fence = db::get_fence(&db::open_state_db(&repo_layout(cwd)?.state_db)?)?;
    pretty(&mcp::handle_tool_call(
        "ltg_settle",
        &json!({
            "cwd": cwd, "epoch": fence.epoch, "generation": fence.generation,
            "action": "quota", "pool": pool, "status": "exhausted",
        }),
    )?)
}

/// A duration from now or a time, local unless it carries an offset.
fn parse_until(raw: &str) -> Option<u64> {
    reminder::parse_duration(raw)
        .map(|secs| common::unix_now_secs().saturating_add(secs))
        .or_else(|| reminder::parse_datetime(raw, reminder::Offset::Local))
}

fn quota_preference_text(preferences: &[quota::Preference]) -> String {
    if preferences.is_empty() {
        return "No preferred pool. Routing balances every pool by pace.".into();
    }
    let mut text = String::from("Preferred in every project:\n");
    for p in preferences {
        let until = common::parse_iso_to_epoch_secs(&p.until).unwrap_or_default();
        let local = reminder::local_label(until, reminder::local_offset_minutes());
        text.push_str(&format!("  {} until {local} ({})\n", p.pool, p.until));
    }
    text + "Each ends by itself; stop early with `ltg quota prefer [<pool>] --clear`."
}

fn wt_gc(cwd: &Path, apply: bool, confirmed: Option<&str>) -> LtgResult<String> {
    if apply && confirmed.is_none() {
        return Err(LtgError::new(
            "unconfirmed",
            "confirm host completion with --confirmed-terminal <attempt_id>",
        ));
    }
    let layout = repo_layout(cwd)?;
    let _guard = win::lock_file_exclusive(&layout.root.join("mcp-mutation.lock"))?;
    let mut conn = db::open_state_db(&layout.state_db)?;
    let repo_root = git::git_toplevel(cwd)?;
    let candidates: Vec<db::AttemptSummary> = db::list_attempts_recent(&conn, 10_000)?
        .into_iter()
        .filter(|a| {
            confirmed.is_none_or(|id| id == a.id)
                && a.worktree_state == "pending_gc"
                && a.worktree_path.is_some()
        })
        .collect();
    if candidates.is_empty() {
        return Ok("no pending_gc worktrees".into());
    }
    let mut safe_pending = Vec::new();
    let mut results = Vec::new();
    for a in &candidates {
        let path = PathBuf::from(a.worktree_path.as_deref().unwrap_or_default());
        if path.exists() {
            let preserved = match git::head_oid(&path) {
                Ok(head) => {
                    let ref_ok = a.attic_ref.as_deref().is_some_and(|r| {
                        git::run_git(&repo_root, &["rev-parse", "--verify", r])
                            .ok()
                            .filter(|o| o.status.success())
                            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == head)
                    });
                    let landed_ok = a.landed_oid.as_deref() == Some(head.as_str())
                        || a.landed_oid.as_deref().is_some_and(|l| {
                            git::run_git(&repo_root, &["merge-base", "--is-ancestor", &head, l])
                                .is_ok_and(|o| o.status.success())
                        });
                    ref_ok || landed_ok
                }
                Err(_) => false,
            };
            if !preserved {
                results.push((a.id.clone(), "skipped_unpreserved_head".to_string()));
                continue;
            }
        }
        safe_pending.push((a.id.clone(), path));
    }
    results.extend(git::gc_pending_worktrees(&repo_root, &safe_pending, apply));
    if apply {
        let cleared: Vec<&str> = results
            .iter()
            .filter(|(_, r)| r == "removed" || r == "missing")
            .map(|(id, _)| id.as_str())
            .collect();
        if !cleared.is_empty() {
            db::with_immediate_tx(&mut conn, |tx| {
                for id in &cleared {
                    let wt_path: Option<String> = tx
                        .query_row(
                            "SELECT worktree_path FROM attempts WHERE id = ?1",
                            rusqlite::params![id],
                            |r| r.get(0),
                        )
                        .ok()
                        .flatten();
                    tx.execute(
                        "UPDATE attempts SET worktree_state = 'removed' WHERE id = ?1 AND worktree_state = 'pending_gc'",
                        rusqlite::params![id],
                    )?;
                    if let Some(wt) = wt_path.as_deref() {
                        db::sync_worktree_state_for_path(tx, wt, "removed")?;
                    }
                }
                Ok(())
            })?;
        }
    }
    Ok(results.iter().map(|(id, r)| format!("{id}\t{r}")).collect::<Vec<_>>().join("\n"))
}

/// `Err` is a usage error; failures while running a command are reported here.
fn dispatch(args: &[String]) -> Result<i32, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("missing command".into());
    };
    let report = |r: LtgResult<String>| match r {
        Ok(text) => {
            let _ = writeln!(std::io::stdout(), "{}", text.trim_end());
            0
        }
        Err(e) => {
            eprintln!("ltg {command}: {e}");
            1
        }
    };
    let code = match command.as_str() {
        "--version" | "-V" => report(Ok(format!("ltg {}", env!("CARGO_PKG_VERSION")))),
        "--help" | "-h" | "help" => report(Ok(USAGE.into())),
        "mcp" => {
            opts(rest, &[], &[], 0)?;
            match mcp::run_mcp_server() {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("ltg mcp: {e}");
                    1
                }
            }
        }
        "relay" => {
            let strings = [("--thread","thread_id"),("--objective","objective_id"),("--mode","requested_mode"),("--relay","relay_id"),
                ("--attempt","attempt_id"),("--key","idempotency_key"),("--reason","reason")];
            let numbers = [("--epoch","epoch"),("--generation","generation"),("--seq","expected_seq")];
            let flags = strings.iter().chain(&numbers).map(|p|p.0).chain(["--cwd"]).collect::<Vec<_>>();
            let o = opts(rest, &flags, &[], 1)?;
            let action = match o.positional[0].as_str() {
                "dispatch" => "dispatch_leg",
                "eval" => "evaluate_leg",
                "audit-baton" => "audit_baton",
                s @ ("decide" | "create" | "status" | "select" | "abort" | "rollback") => s,
                _ => return Err("unknown relay command".into()),
            };
            let mut args = json!({"action":action});
            for (flag, name) in strings {
                if let Some(v) = o.get(flag) { args[name] = json!(v); }
            }
            for (flag, name) in numbers {
                if o.get(flag).is_some() { args[name] = json!(o.num::<u64>(flag,0)?); }
            }
            report(cwd_of(&o).and_then(|cwd|{
                args["cwd"]=json!(cwd);
                mcp::handle_tool_call("ltg_relay",&args).and_then(|v|pretty(&v))
            }))
        }
        "guard" => {
            let o = opts(rest, &["--cwd", "--project", "--thread"], &[], 1)?;
            report(
                cwd_of(&o)
                    .and_then(|cwd| {
                        guard::command(
                            &o.positional[0],
                            &cwd,
                            o.get("--project"),
                            o.get("--thread"),
                        )
                    })
                    .and_then(|v| pretty(&v)),
            )
        }
        "upgrade" => {
            let o = opts(rest, &["--cwd"], &["--apply"], 0)?;
            report(cwd_of(&o).and_then(|cwd| mcp::upgrade(&cwd, o.has("--apply"))))
        }
        "baseline" => {
            let o = opts(rest, &["--cwd", "--expect-oid", "--reason"], &[], 0)?;
            report(cwd_of(&o).and_then(|cwd| {
                mcp::baseline(
                    &cwd,
                    o.get("--expect-oid").unwrap_or_default(),
                    o.get("--reason").unwrap_or_default(),
                )
            }))
        }
        "reconcile" => {
            let o = opts(rest, &["--cwd", "--host", "--driver-thread"], &[], 0)?;
            report(cwd_of(&o).and_then(|cwd| {
                mcp::reconcile(
                    &cwd,
                    orca::HostKind::parse(o.get("--host").unwrap_or_default())?,
                    o.get("--driver-thread"),
                )
            }))
        }
        "init" => {
            let o = opts(
                rest,
                &[
                    "--cwd",
                    "--goal",
                    "--rules",
                    "--goal-file",
                    "--rules-file",
                ],
                &[],
                0,
            )?;
            report((|| {
                let mut map = serde_json::Map::new();
                map.insert("cwd".into(), json!(cwd_of(&o)?));
                map.insert("goal".into(), json!(text_or_file(&o, "--goal", "--goal-file")?));
                map.insert("rules".into(), json!(text_or_file(&o, "--rules", "--rules-file")?));
                pretty(&mcp::handle_tool_call("ltg_init", &Value::Object(map))?)
            })())
        }
        "trust" => {
            let o = opts(rest, &["--cwd"], &[], 0)?;
            report(cwd_of(&o).and_then(|cwd| mcp::trust_repo_cli(&cwd)))
        }
        "status" => {
            let o = opts(rest, &["--cwd", "--days"], &["--json"], 0)?;
            let days: i64 = o.num("--days", 14)?;
            report(cwd_of(&o).and_then(|cwd| {
                if o.has("--json") {
                    let args = json!({"cwd": cwd, "window_days": days});
                    pretty(&mcp::handle_tool_call("ltg_status", &args)?)
                } else {
                    mcp::format_status_text(&cwd, days)
                }
            }))
        }
        "strategy" => {
            let o = opts(rest, &["--cwd", "--kind", "--ref", "--thread", "--wait-seconds"], &[], 1)?;
            report(cwd_of(&o).and_then(|cwd| {
                pretty(&mcp::strategy::command(&cwd, &o.positional[0],
                    o.get("--thread"), o.get("--kind"), o.get("--ref"), o.get("--wait-seconds"))?)
            }))
        }
        "reminder" => {
            let o = Opts::parse(
                rest,
                &[
                    "--cwd", "--id", "--name", "--prompt", "--prompt-file", "--kind", "--every", "--times",
                    "--weekdays", "--monthdays", "--at", "--utc-offset", "--first-due", "--next-due", "--until", "--note",
                ],
                &["--json", "--enable", "--disable", "--no-prompt"],
            )?;
            if !o.rest.is_empty() || !(1..=2).contains(&o.positional.len()) {
                return Err("usage: ltg reminder <list|add|update|remove|done|snooze> [id] [options]".into());
            }
            if o.has("--enable") && o.has("--disable") {
                return Err("give at most one of --enable or --disable".into());
            }
            let action = o.positional[0].clone();
            report((|| {
                let mut map = serde_json::Map::new();
                map.insert("cwd".into(), json!(cwd_of(&o)?));
                map.insert("action".into(), json!(action));
                if let Some(id) = o.positional.get(1).map(String::as_str).or(o.get("--id")) {
                    map.insert("id".into(), json!(id));
                }
                for (flag, key) in [
                    ("--name", "name"), ("--kind", "kind"), ("--every", "every"), ("--times", "times"),
                    ("--weekdays", "weekdays"), ("--monthdays", "monthdays"), ("--at", "at"),
                    ("--utc-offset", "utc_offset"), ("--first-due", "first_due_at"), ("--next-due", "next_due_at"),
                    ("--until", "until"), ("--note", "note"),
                ] {
                    if let Some(value) = o.get(flag) {
                        map.insert(key.into(), json!(value));
                    }
                }
                if let Some(prompt) = optional_text_or_file(&o, "--prompt", "--prompt-file")? {
                    map.insert("prompt".into(), json!(prompt));
                }
                if o.has("--enable") || o.has("--disable") {
                    map.insert("enabled".into(), json!(o.has("--enable")));
                }
                if o.has("--no-prompt") {
                    map.insert("include_prompt".into(), json!(false));
                }
                let result = mcp::handle_tool_call("ltg_reminder", &Value::Object(map))?;
                if action == "list" && !o.has("--json") {
                    Ok(reminder::format_list(&result))
                } else {
                    pretty(&result)
                }
            })())
        }
        "ask" => {
            let o = Opts::parse(rest, &["--cwd", "--file"], &["--all", "--json"])?;
            if !o.rest.is_empty() || !(1..=2).contains(&o.positional.len()) {
                return Err("usage: ltg ask <list|add|update|answer|ack|withdraw|bind> [id] [--file <args.json>]".into());
            }
            report((|| {
                // The file holds the same arguments as the `ltg_ask` tool.
                let mut args = match o.get("--file") {
                    Some(path) => serde_json::from_str::<Value>(redact::decode_console_bytes(&std::fs::read(path)?).trim_start_matches('\u{feff}'))?,
                    None => json!({}),
                };
                if !args.is_object() {
                    return Err(LtgError::new("usage", "--file must hold one JSON object"));
                }
                args["cwd"] = json!(cwd_of(&o)?);
                args["action"] = json!(o.positional[0]);
                if let Some(id) = o.positional.get(1) {
                    args["id"] = json!(id);
                }
                if o.has("--all") {
                    args["include_closed"] = json!(true);
                }
                let result = mcp::handle_tool_call("ltg_ask", &args)?;
                if o.positional[0] == "list" && !o.has("--json") { Ok(ask::format_list(&result)) } else { pretty(&result) }
            })())
        }
        "x" => runner::run_exec_cli(parse_exec(rest)?),
        "slice" => {
            let o = opts(rest, &["--cwd", "--lines", "--grep", "-C"], &[], 1)?;
            let context = o.num("-C", 2)?;
            let cwd = cwd_of(&o).map_err(|e| e.to_string())?;
            runner::run_slice_cli(&cwd, &o.positional[0], o.get("--lines"), o.get("--grep"), context)
        }
        "close" => {
            let o = opts(
                rest,
                &[
                    "--cwd",
                    "--status",
                    "--summary",
                    "--from",
                    "--review-by",
                    "--verdict",
                    "--reviewed-hash",
                ],
                &[],
                1,
            )?;
            let status = o.get("--status").unwrap_or("done");
            if !["done", "failed", "waiting"].contains(&status) {
                return Err(format!("invalid --status {status}"));
            }
            let cwd = cwd_of(&o).map_err(|e| e.to_string())?;
            let from = o.get("--from").map(Path::new);
            runner::run_close_cli(
                &cwd,
                &o.positional[0],
                status,
                o.get("--summary"),
                from,
                runner::CloseEvidence {
                    review_by: o.get("--review-by"),
                    verdict: o.get("--verdict"),
                    reviewed_hash: o.get("--reviewed-hash"),
                },
            )
        }
        "hook" => {
            // Exit 1, not 2: a mistyped hook registration must not block every tool call.
            match opts(rest, &["--harness"], &["--shadow"], 0) {
                Ok(o) => match o.get("--harness") {
                    Some(h @ ("claude" | "codex" | "antigravity")) => {
                        hook::run_hook_cli(h, o.has("--shadow"))
                    }
                    _ => report(Err(LtgError::new("usage", "need --harness claude|codex|antigravity"))),
                },
                Err(e) => report(Err(LtgError::new("usage", e))),
            }
        }
        "install" => {
            let o = opts(rest, &["--harness", "--exe"], &["--shadow", "--no-trigger"], 0)?;
            report(hook::run_install_cli(
                o.get("--harness").unwrap_or("claude"),
                o.has("--shadow"),
                !o.has("--no-trigger"),
                o.get("--exe").map(Path::new),
            ))
        }
        "uninstall" => {
            let o = opts(rest, &["--harness"], &[], 0)?;
            let harness = o.get("--harness").unwrap_or("claude");
            report(hook::run_uninstall_cli(harness))
        }
        "quota" if rest.first().is_some_and(|s| s == "refresh") => {
            let o = opts(&rest[1..], &[], &["--monitor"], 1)?;
            report(
                common::ltg_home_dir().and_then(|h| {
                    pretty(&quota::refresh(&h, &o.positional[0], o.has("--monitor"))?)
                }),
            )
        }
        "quota" if rest.first().is_some_and(|s| s == "prefer") => {
            let o = Opts::parse(&rest[1..], &["--until"], &["--clear"])?;
            let home = common::ltg_home_dir();
            match (&o.positional[..], o.get("--until"), o.has("--clear")) {
                ([], None, false) => report(home.and_then(|h| {
                    Ok(quota_preference_text(&quota::preferred(&h, common::unix_now_secs())?))
                })),
                ([] | [_], None, true) => report(home.and_then(|h| {
                    let pool = o.positional.first().map(String::as_str);
                    Ok(quota_preference_text(&quota::clear_preference(&h, pool)?))
                })),
                ([pool], Some(raw), false) => {
                    // A bare date runs through the end of that local day.
                    let until = parse_until(raw)
                        .or_else(|| parse_until(&format!("{raw}T00:00")).map(|t| t + 86_400))
                        .ok_or_else(|| format!("invalid --until {raw}"))?;
                    report(home.and_then(|h| {
                        Ok(quota_preference_text(&quota::prefer(&h, pool, until)?))
                    }))
                }
                _ => return Err("usage: quota prefer [<pool> --until <date|time|3d> | [<pool>] --clear]".into()),
            }
        }
        "quota" if rest.first().is_some_and(|s| s == "use") => {
            let o = opts(&rest[1..], &["--cwd"], &[], 1)?;
            report((|| {
                let layout = repo_layout(&cwd_of(&o)?)?;
                let _guard = win::lock_file_exclusive(&layout.root.join("mcp-mutation.lock"))?;
                quota::select(
                    &db::open_state_db(&layout.state_db)?,
                    &common::ltg_home_dir()?,
                    &o.positional[0],
                )
            })())
        }
        "quota" if rest.first().is_some_and(|s| s == "exhaust") => {
            let o = opts(&rest[1..], &["--cwd"], &[], 1)?;
            report(cwd_of(&o).and_then(|cwd| quota_exhaust(&cwd, &o.positional[0])))
        }
        "quota" => {
            let o = opts(rest, &["--cwd"], &[], 4)?;
            let [verb, pool, pct, reset] = &o.positional[..] else {
                return Err("usage: quota set <pool> <rem_pct> <reset_iso> | quota exhaust <pool>".into());
            };
            if verb != "set" {
                return Err(format!("unknown quota command {verb}"));
            }
            let pct: f64 = pct.parse().map_err(|_| format!("invalid rem_pct {pct}"))?;
            report(cwd_of(&o).and_then(|cwd| quota_set(&cwd, pool, pct, reset)))
        }
        "wt" => {
            let o = opts(rest, &["--cwd", "--confirmed-terminal"], &["--apply"], 1)?;
            if o.positional[0] != "gc" {
                return Err(format!("unknown wt command {}", o.positional[0]));
            }
            report(
                cwd_of(&o)
                    .and_then(|cwd| wt_gc(&cwd, o.has("--apply"), o.get("--confirmed-terminal"))),
            )
        }
        "doctor" if rest.first().is_some_and(|s| s == "defer") => {
            let o = opts(&rest[1..], &["--until", "--reason", "--notes", "--notes-file"], &[], 1)?;
            let reason = o.get("--reason").ok_or("doctor defer requires --reason")?;
            let until = match o.get("--until") {
                None => None,
                Some(raw) => Some(parse_until(raw).ok_or_else(|| format!("invalid --until {raw}"))?),
            };
            report((|| {
                let notes = match (o.get("--notes"), o.get("--notes-file")) {
                    (Some(_), Some(_)) => {
                        return Err(LtgError::new("invalid_arguments", "give --notes or --notes-file, not both"));
                    }
                    (Some(text), None) => text.to_owned(),
                    (None, Some(path)) => std::fs::read_to_string(path)?,
                    (None, None) => String::new(),
                };
                let home = common::ltg_home_dir()?;
                let review = doctor::defer_model(&home, &o.positional[0], until, reason, &notes)?;
                pretty(&serde_json::to_value(review)?)
            })())
        }
        "doctor" if rest.first().is_some_and(|s| s == "resolve") => {
            let o = opts(&rest[1..], &[], &[], 1)?;
            report(common::ltg_home_dir().and_then(|home| {
                pretty(&serde_json::to_value(doctor::resolve_review(&home, &o.positional[0])?)?)
            }))
        }
        "doctor" => {
            let o = opts(rest, &["--issue"], &["--since-ack", "--ack", "--json"], 0)?;
            if o.get("--issue").is_some() && !o.has("--ack") {
                return Err("--issue only narrows --ack".into());
            }
            report((|| {
                let home = common::ltg_home_dir()?;
                if let Some(ids) = o.get("--issue") {
                    let ids: Vec<String> = ids.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
                    return pretty(&serde_json::to_value(doctor::ack_issues(&home, &ids)?)?);
                }
                if o.has("--ack") {
                    let ack = doctor::ack_doctor(&home)?;
                    return pretty(&serde_json::to_value(ack)?);
                }
                let rep = doctor::run_doctor(&home, o.has("--since-ack"))?;
                if o.has("--json") {
                    pretty(&serde_json::to_value(rep)?)
                } else {
                    Ok(rep.text)
                }
            })())
        }
        "report" => {
            let o = opts(rest, &["--summary", "--kind", "--cwd"], &[], 0)?;
            let summary = o.get("--summary").ok_or("missing --summary")?;
            let kind = o.get("--kind").unwrap_or("bug");
            report((|| {
                let home = common::ltg_home_dir()?;
                let repo_id = cwd_of(&o)
                    .ok()
                    .and_then(|c| git::compute_repo_id(&c).ok())
                    .map(|(id, _, _)| id);
                let id = doctor::append_harness_issue(
                    &home,
                    kind,
                    "cli",
                    repo_id.as_deref(),
                    None,
                    summary,
                    json!({}),
                )?;
                pretty(&json!({"ok": true, "issue_id": id}))
            })())
        }
        "models" if rest == ["check"] => report(common::ltg_home_dir().and_then(|home| {
            let mut report = catalog::check(&home)?;
            report["quota"] = quota::monitor(&home)?;
            // A failed review scan must not hide the inventory and quota results.
            report["model_reviews_due"] = match doctor::notify_due_reviews(&home) {
                Ok(models) => json!(models),
                Err(e) => json!({"error": e.code}),
            };
            pretty(&report)
        })),
        "models" if rest.first().is_some_and(|s| s == "refresh") => {
            let o = opts(&rest[1..], &["--host","--cwd"], &[], 0)?;
            let host = o.get("--host").ok_or("models refresh requires --host t3|orca")?;
            report((|| {
                let host = orca::HostKind::parse(host)?;
                let caps = match host {
                    orca::HostKind::T3 => serde_json::from_reader(std::io::stdin().lock())?,
                    orca::HostKind::Orca => orca::find_orca_exe().as_deref()
                        .and_then(orca::collect_orca_capabilities)
                        .ok_or_else(|| LtgError::new("orca_unreachable","No live Orca inventory"))?,
                };
                pretty(&mcp::refresh_models(&cwd_of(&o)?,host,&caps)?)
            })())
        }
        "orca" => {
            if rest.first().map(String::as_str) != Some("capabilities") {
                return Err("usage: ltg orca capabilities [--json]".to_string());
            }
            let _ = opts(&rest[1..], &[], &["--json"], 0)?;
            report((|| {
                let exe = orca::find_orca_exe()
                    .ok_or_else(|| LtgError::new("orca_not_found", "orca.exe not found on this machine"))?;
                let caps = orca::collect_orca_capabilities(&exe).ok_or_else(|| {
                    LtgError::new("orca_unreachable", "Orca runtime is not running or returned no models")
                })?;
                pretty(&caps)
            })())
        }
        "self-install" => {
            let o = opts(rest, &["--from"], &["--force"], 0)?;
            let from = o
                .get("--from")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"target\release\ltg.exe"));
            let force = o.has("--force");
            report(common::ltg_home_dir().and_then(|home| doctor::self_install_with_force(&home, &from, force)))
        }
        other => return Err(format!("unknown command {other}")),
    };
    Ok(code)
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown panic")
            .replace(['\r', '\n'], " ");
        let location = info.location().map(ToString::to_string).unwrap_or_default();
        let line = format!("{} panic at {location}: {message}", common::utc_now_iso());
        let logged = common::ltg_home_dir().ok().and_then(|home| {
            let dir = home.join("logs");
            std::fs::create_dir_all(&dir).ok()?;
            let path = dir.join("panic.log");
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
            writeln!(f, "{line}").ok()?;
            doctor::notify_panic_webhook(&home);
            Some(())
        });
        let note = if logged.is_some() { " (see ltg logs/panic.log)" } else { "" };
        // stderr only: stdout may be the MCP JSON-RPC channel.
        let _ = writeln!(std::io::stderr(), "ltg: internal error at {location}{note}");
    }));
}

/// Remove binaries renamed aside by an upgrade; ones still running simply fail to delete.
fn clean_old_binaries() {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else {
        return;
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with("ltg.exe.old.") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn main() {
    install_panic_hook();
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if args.first().is_none_or(|c| c != "hook") {
        clean_old_binaries();
    }
    let code = dispatch(&args).unwrap_or_else(|e| {
        eprintln!("ltg: {e}\n{USAGE}");
        2
    });
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn exec_keeps_everything_after_separator() {
        let e = parse_exec(&argv("--timeout 5 --cwd d --attempt a1 -- git log --cwd x -- p")).unwrap();
        assert_eq!(e.timeout_s, 5);
        assert_eq!(e.cwd, Some(PathBuf::from("d")));
        assert_eq!(e.attempt_id.as_deref(), Some("a1"));
        assert_eq!(e.cmd, argv("git log --cwd x -- p"));
        assert_eq!(parse_exec(&argv("--check fast")).unwrap().timeout_s, 600);
    }

    #[test]
    fn exec_rejects_ambiguous_or_incomplete_input() {
        for bad in [
            "",
            "git status",
            "--check fast -- evil",
            "--check fast --ps1-b64 AA==",
            "--ps1-b64 AA== -- x",
            "--timeout 0 -- x",
            "--timeout abc -- x",
            "--nope -- x",
            "--check",
        ] {
            assert!(parse_exec(&argv(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn subcommand_options() {
        let o = opts(&argv("abc123 --lines 1:5 -C 3"), &["--lines", "-C"], &[], 1).unwrap();
        assert_eq!(o.positional, ["abc123"]);
        assert_eq!(o.get("--lines"), Some("1:5"));
        assert_eq!(o.num("-C", 2).unwrap(), 3);
        assert!(opts(&argv("--apply"), &[], &["--apply"], 0).unwrap().has("--apply"));
        assert!(opts(&argv("a b"), &[], &[], 1).is_err());
        assert!(opts(&argv("-- x"), &[], &[], 0).is_err());
    }

    #[test]
    fn usage_errors_before_any_side_effect() {
        for bad in ["", "bogus", "close a1 --status nope", "quota get p 1 t", "wt prune", "slice"] {
            assert!(dispatch(&argv(bad)).is_err(), "{bad}");
        }
    }
}
