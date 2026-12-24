//! Explicit opt-in sharing. Profiles contain only named pools and their last observation.
use crate::{
    common::{self, LtgError, LtgResult, QuotaEntry},
    db, doctor, route, win,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn path(home: &Path, profile: &str) -> LtgResult<PathBuf> {
    if !common::is_valid_id(profile) {
        return Err(LtgError::new(
            "invalid_profile",
            "use a local alias, not an account identifier",
        ));
    }
    Ok(home.join("quota").join(format!("profile-{profile}.json")))
}
fn read(p: &Path) -> LtgResult<Vec<QuotaEntry>> {
    if !p.try_exists()? {
        return Ok(vec![]);
    }
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}
pub fn entries(conn: &Connection, home: &Path) -> LtgResult<Vec<QuotaEntry>> {
    if let Some(Value::String(alias)) = db::get_meta(conn, "quota_profile")? {
        return read(&path(home, &alias)?);
    }
    Ok(serde_json::from_value::<Option<Vec<QuotaEntry>>>(
        db::get_meta(conn, "quotas")?.unwrap_or_default(),
    )?
    .unwrap_or_default())
}
pub fn select(conn: &Connection, home: &Path, alias: &str) -> LtgResult<String> {
    path(home, alias)?;
    db::set_meta(
        conn,
        "quota_profile",
        &if alias == "local" {
            Value::Null
        } else {
            json!(alias)
        },
    )?;
    Ok(format!("Using quota profile {alias}"))
}
pub fn write(home: &Path, alias: &str, changes: &[QuotaEntry]) -> LtgResult<()> {
    let file = path(home, alias)?;
    let _lock = win::lock_file_exclusive(&file.with_extension("lock"))?;
    let mut entries = read(&file)?;
    for q in changes {
        let valid_reset = if q.exhausted_until_refresh {
            q.is_exhausted_until_refresh()
        } else {
            common::valid_utc(&q.reset_at)
        };
        if !common::is_valid_id(&q.pool)
            || !valid_reset
            || !(0.0..=100.0).contains(&q.remaining_pct)
        {
            return Err(LtgError::new(
                "invalid_quota",
                "invalid pool, remaining percentage or UTC reset",
            ));
        }
        if entries
            .iter()
            .any(|e| e.pool == q.pool && e.updated_at > q.updated_at)
        {
            continue;
        }
        entries.retain(|e| e.pool != q.pool);
        entries.push(q.clone());
    }
    win::atomic_write_bytes(&file, &serde_json::to_vec(&entries)?)
}

/// A subscription pool the owner wants spent first, in every project, until a date.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preference {
    pub pool: String,
    pub until: String, // UTC
}

/// The file keeps the earliest deadline at its top level: sessions still running ltg 2.7 or 2.8
/// read only that one, and would fail to wake or dispatch on a plain list.
#[derive(Serialize, Deserialize)]
struct StoredPreferences {
    #[serde(flatten)]
    first: Preference,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more: Vec<Preference>,
}

fn preference_path(home: &Path) -> PathBuf {
    home.join("quota").join("prefer.json")
}

/// The preferences in force at `now`, earliest deadline first. Expired ones need no cleanup.
pub fn preferred(home: &Path, now: u64) -> LtgResult<Vec<Preference>> {
    let raw = match fs::read(preference_path(home)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let StoredPreferences { first, more } = serde_json::from_slice(&raw)?;
    Ok(std::iter::once(first)
        .chain(more)
        .filter(|p| common::parse_iso_to_epoch_secs(&p.until).is_some_and(|t| t > now))
        .collect())
}

fn update_preferences(
    home: &Path,
    change: impl FnOnce(&mut Vec<Preference>),
) -> LtgResult<Vec<Preference>> {
    let file = preference_path(home);
    let _lock = win::lock_file_exclusive(&file.with_extension("lock"))?;
    let mut all = preferred(home, common::unix_now_secs())?;
    change(&mut all);
    all.sort_by(|a, b| a.until.cmp(&b.until)); // same UTC format throughout
    if let Some((first, more)) = all.split_first() {
        let stored = StoredPreferences { first: first.clone(), more: more.to_vec() };
        win::atomic_write_bytes(&file, &serde_json::to_vec(&stored)?)?;
    } else if let Err(e) = fs::remove_file(&file)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(all)
}

/// Adds the pool, or moves its deadline, and returns every preference in force.
pub fn prefer(home: &Path, pool: &str, until: u64) -> LtgResult<Vec<Preference>> {
    let models = fs::read_to_string(route::ensure_models_toml(home)?)?;
    let pools = route::routed_pools(&models)?;
    if !pools.contains(pool) {
        let known: Vec<&str> = pools.iter().map(String::as_str).collect();
        return Err(LtgError::new(
            "invalid_pool",
            format!("no model in models.toml uses pool '{pool}'; use one of {}", known.join(", ")),
        ));
    }
    if until <= common::unix_now_secs() {
        return Err(LtgError::new("invalid_until", "--until must be in the future"));
    }
    update_preferences(home, |all| {
        all.retain(|p| p.pool != pool);
        all.push(Preference {
            pool: pool.into(),
            until: common::epoch_secs_to_iso(until),
        });
    })
}

/// Ends one pool's preference, or all of them, and returns what is left.
pub fn clear_preference(home: &Path, pool: Option<&str>) -> LtgResult<Vec<Preference>> {
    update_preferences(home, |all| all.retain(|p| pool.is_some_and(|pool| p.pool != pool)))
}

fn observation(pool: &str, remaining: f64, reset: u64) -> Option<QuotaEntry> {
    if reset <= common::unix_now_secs() || !(0.0..=100.0).contains(&remaining) {
        return None;
    }
    Some(QuotaEntry {
        pool: pool.into(),
        remaining_pct: remaining,
        reset_at: common::epoch_secs_to_iso(reset),
        updated_at: common::utc_now_iso(),
        exhausted_until_refresh: false,
    })
}

type Readings = Result<Vec<QuotaEntry>, &'static str>;

fn parse_codex(v: &Value) -> Readings {
    let mut entries = Vec::new();
    for key in ["primary", "secondary"] {
        let w = &v["result"]["rateLimits"][key];
        if w.is_null() {
            continue;
        }
        let pool = match w["windowDurationMins"].as_u64().ok_or("duration")? {
            10080 => "codex-weekly",
            300 => "codex-5h",
            _ => continue,
        };
        let used = w["usedPercent"]
            .as_f64()
            .filter(|n| (0.0..=100.0).contains(n))
            .ok_or("percentage")?;
        if w.get("resetsAt").is_some_and(Value::is_null) {
            continue;
        }
        let reset = w["resetsAt"]
            .as_u64()
            .filter(|n| *n <= 253_402_300_799)
            .ok_or("reset")?;
        if let Some(q) = observation(pool, 100. - used, reset) {
            entries.push(q);
        }
    }
    Ok(entries)
}

fn parse_agy(v: &Value) -> Readings {
    let mut entries = Vec::new();
    for w in v["command"]["data"]["groups"]
        .as_array()
        .ok_or("groups")?
        .iter()
        .flat_map(|g| g["buckets"].as_array().into_iter().flatten())
    {
        let Some(pool @ ("gemini-weekly" | "gemini-5h")) = w["id"].as_str() else {
            continue;
        };
        // A disabled bucket without a reset is not an active window.
        if w["disabled"] == true && w["reset_time"].is_null() {
            continue;
        }
        // agy reports a barely used window as slightly more than full, such as 1.0025.
        let remaining = w["remaining_fraction"]
            .as_f64()
            .filter(|n| (0.0..=1.05).contains(n))
            .ok_or("percentage")?
            .min(1.0);
        let reset = w["reset_time"]
            .as_str()
            .and_then(common::parse_iso_to_epoch_secs)
            .ok_or("reset")?;
        if let Some(q) = observation(pool, 100. * remaining, reset) {
            entries.push(q);
        }
    }
    Ok(entries)
}

// Claude renders subscription windows as prose inside the JSON result.
// Force UTC in the child only. Never infer a time zone from the host.
fn claude_reset(text: &str, now: u64) -> Option<u64> {
    let (date, time) = text.strip_suffix(" (UTC)")?.split_once(", ")?;
    let (month, day) = date.split_once(' ')?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == month)?
        + 1;
    let day = day.parse::<u32>().ok()?;
    let (clock, offset) = if let Some(t) = time.strip_suffix("pm") {
        (t, 12)
    } else {
        (time.strip_suffix("am")?, 0)
    };
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "00"));
    let hour = hour.parse::<u32>().ok()?;
    if !(1..=12).contains(&hour) {
        return None;
    }
    let hour = hour % 12 + offset;
    let year = common::epoch_secs_to_iso(now)[..4].parse::<u32>().ok()?;
    [year, year + 1].into_iter().find_map(|y| {
        let iso = format!("{y:04}-{month:02}-{day:02}T{hour:02}:{minute}:00Z");
        let reset = common::parse_iso_to_epoch_secs(&iso)?;
        (common::valid_utc(&iso) && reset > now && reset <= now + 7 * 86400).then_some(reset)
    })
}

fn parse_claude(v: &Value, now: u64) -> Readings {
    if v["num_turns"] != 0 {
        return Err("unexpected_turns");
    }
    let body = v["result"].as_str().ok_or("missing_result")?;
    let mut entries = Vec::new();
    for line in body.lines().map(str::trim) {
        let (pool, usage) = if let Some(s) = line.strip_prefix("Current week (all models): ") {
            ("claude-weekly", s)
        } else if let Some(s) = line.strip_prefix("Current week (Fable): ") {
            ("claude-fable-weekly", s)
        } else {
            continue;
        };
        let (pct, tail) = usage.split_once("% used").ok_or("percentage")?;
        let used = pct
            .parse::<f64>()
            .ok()
            .filter(|n| (0.0..=100.0).contains(n))
            .ok_or("percentage")?;
        let reset = tail
            .split_once("resets ")
            .and_then(|(_, t)| claude_reset(t, now))
            .ok_or("reset")?;
        if entries.iter().any(|q: &QuotaEntry| q.pool == pool) {
            return Err("duplicate_window");
        }
        entries.push(QuotaEntry {
            pool: pool.into(),
            remaining_pct: 100. - used,
            reset_at: common::epoch_secs_to_iso(reset),
            updated_at: common::epoch_secs_to_iso(now),
            exhausted_until_refresh: false,
        });
    }
    if !entries.iter().any(|q| q.pool == "claude-weekly") {
        return Err("missing_weekly");
    }
    Ok(entries)
}

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Codex,
    Antigravity,
    Claude,
}
use Provider::*;

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Codex => "codex",
            Antigravity => "antigravity",
            Claude => "claude",
        }
    }
    fn parse(self, v: &Value) -> Result<Vec<QuotaEntry>, &'static str> {
        let values = match self {
            Codex => parse_codex(v)?,
            Antigravity => parse_agy(v)?,
            Claude => return parse_claude(v, common::unix_now_secs()),
        };
        if values.is_empty() {
            Err("no_valid_windows")
        } else {
            Ok(values)
        }
    }
}

// None indicates transport, login or CLI failure. Only successful replies
// with an unreadable format are candidates for automated parser repairs.
fn collect(provider: Provider) -> Option<Readings> {
    let (exe, args): (&str, &[&str]) = match provider {
        Codex => ("codex.exe", &["app-server"]),
        Antigravity => ("agy.exe", &["usage", "--json"]),
        Claude => (
            "claude.exe",
            &[
                "-p",
                "/usage",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--tools",
                "",
            ],
        ),
    };
    let exe = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(exe))
        .find(|p| p.is_file())?;
    let mut command = Command::new(exe);
    if provider == Claude {
        command.env("TZ", "UTC");
    }
    let mut proc = command
        .args(args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut input = proc.stdin.take()?;
    let mut output = BufReader::new(proc.stdout.take()?);
    let (send, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || -> Option<()> {
        if provider != Codex {
            drop(input);
            send.send(serde_json::from_reader::<_, Value>(output).map_err(|_| "invalid_json"))
                .ok()?;
            return Some(());
        }
        writeln!(input,"{}",json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"ltg_usage","version":env!("CARGO_PKG_VERSION")}}})).ok()?;
        let mut line = String::new();
        while output.read_line(&mut line).ok()? != 0 {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                send.send(Err("invalid_json")).ok()?;
                return Some(());
            };
            if value["id"] == 1 && value.get("result").is_some() {
                writeln!(input, "{}", json!({"method":"initialized"})).ok()?;
                writeln!(
                    input,
                    "{}",
                    json!({"id":2,"method":"account/rateLimits/read","params":null})
                )
                .ok()?;
            } else if value["id"] == 2 {
                send.send(Ok(value)).ok()?;
                break;
            }
            line.clear();
        }
        Some(())
    });
    let timeout = if provider == Claude { 60 } else { 20 };
    let result = rx.recv_timeout(Duration::from_secs(timeout)).ok();
    let mut status = None;
    for _ in 0..20 {
        status = proc.try_wait().ok().flatten();
        if status.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if status.is_none() {
        let _ = proc.kill();
        let _ = proc.wait();
    }
    if provider != Codex && !status.is_some_and(|s| s.success()) {
        return None;
    }
    match result? {
        Ok(v)
            if !v["error"].is_null()
                || v["is_error"] == true
                || v["command"]["success"] == false =>
        {
            None
        }
        Ok(v) => Some(provider.parse(&v)),
        Err(reason) => Some(Err(reason)),
    }
}

pub fn refresh(home: &Path, alias: &str, monitor: bool) -> LtgResult<Value> {
    refresh_with(home, alias, monitor, collect)
}

fn refresh_with(
    home: &Path,
    alias: &str,
    monitor: bool,
    collect: impl Fn(Provider) -> Option<Readings> + Sync,
) -> LtgResult<Value> {
    let previous = read(&path(home, alias)?)?;
    let mut updates = Vec::new();
    let mut unavailable = Vec::new();
    let mut failures = Vec::new();
    // Keep the scheduled check within its time budget during outages.
    let collect = &collect;
    let results = std::thread::scope(|scope| {
        let jobs = [Codex, Antigravity, Claude]
            .map(|provider| (provider, scope.spawn(move || collect(provider))));
        jobs.map(|(provider, job)| (provider, job.join().expect("quota collector failed")))
    });
    for (provider, result) in results {
        let name = provider.name();
        let Some(result) = result else {
            unavailable.push(name);
            continue;
        };
        let reason = match result {
            Ok(values) => {
                let missing = previous.iter().any(|old| {
                    matches!(
                        (provider, old.pool.as_str()),
                        (Claude, "claude-fable-weekly")
                            | (Codex, "codex-weekly")
                            | (Antigravity, "gemini-weekly")
                    ) && !values.iter().any(|q| q.pool == old.pool)
                });
                updates.extend(values);
                if !missing {
                    continue;
                }
                "missing_previous_weekly"
            }
            Err(reason) => {
                unavailable.push(name);
                reason
            }
        };
        failures.push((name, reason));
    }
    write(home, alias, &updates)?;
    if monitor {
        win::atomic_write_bytes(&home.join("quota-monitor"), alias.as_bytes())?;
    }
    let mut errors = Vec::new();
    for (name, reason) in failures {
        let id = doctor::append_harness_issue(
            home,
            "schema_drift",
            "cli",
            None,
            Some(&format!("quota:{name}:{reason}")),
            &format!(
                "Quota CLI parse failure for {name} ({reason}). Verify live windows after parser repair."
            ),
            json!({"component":"quota","provider":name,"reason":reason,"version":env!("CARGO_PKG_VERSION")}),
        )?;
        errors.push(json!({"provider":name,"reason":reason,"issue_id":id}));
    }
    Ok(json!({"profile":alias,"updated":updates,"unavailable":unavailable,"parse_errors":errors}))
}
pub fn monitor(home: &Path) -> LtgResult<Value> {
    let file = home.join("quota-monitor");
    if !file.try_exists()? {
        return Ok(Value::Null);
    }
    refresh(home, fs::read_to_string(file)?.trim(), false)
}

#[test]
fn quota_windows_and_opt_in_profiles() {
    let home = std::env::temp_dir().join(format!("quota-test-{}", win::random_hex(8)));
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY,value_json TEXT,updated_at TEXT)")
        .unwrap();
    let reset = common::unix_now_secs() + 3600;
    let codex = parse_codex(
        &json!({"result":{"rateLimits":{"primary":{"windowDurationMins":10080,"usedPercent":51,"resetsAt":reset},"secondary":{"windowDurationMins":300,"usedPercent":4,"resetsAt":0}}}}),
    ).unwrap();
    assert_eq!(codex.len(), 1);
    assert_eq!(codex[0].remaining_pct, 49.);
    let agy = parse_agy(
        &json!({"command":{"data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.8,"reset_time":common::epoch_secs_to_iso(reset)}]}]}}}),
    ).unwrap();
    assert_eq!(agy[0].remaining_pct, 80.);
    write(&home, "one", &codex).unwrap();
    write(&home, "one", &agy).unwrap();
    assert!(entries(&db, &home).unwrap().is_empty());
    select(&db, &home, "one").unwrap();
    assert_eq!(entries(&db, &home).unwrap().len(), 2);
    select(&db, &home, "two").unwrap();
    assert!(entries(&db, &home).unwrap().is_empty());
    assert!(write(&home, "../two", &[]).is_err());
    let _ = fs::remove_dir_all(home);
}

#[test]
fn preferences_are_validated_combined_and_expire_on_their_own() {
    let home = std::env::temp_dir().join(format!("quota-prefer-{}", win::random_hex(8)));
    fs::create_dir_all(&home).unwrap();
    let now = common::unix_now_secs();
    let pools = |at: u64| -> Vec<String> {
        preferred(&home, at).unwrap().into_iter().map(|p| p.pool).collect()
    };
    assert!(pools(now).is_empty());
    assert_eq!(prefer(&home, "claude", now + 60).unwrap_err().code, "invalid_pool");
    assert_eq!(prefer(&home, "claude-weekly", now).unwrap_err().code, "invalid_until");

    // A file written by ltg 2.7 is still read, and a second pool joins it.
    let old = Preference {
        pool: "claude-weekly".into(),
        until: common::epoch_secs_to_iso(now + 3600),
    };
    fs::create_dir_all(home.join("quota")).unwrap();
    fs::write(preference_path(&home), serde_json::to_vec(&old).unwrap()).unwrap();
    assert_eq!(prefer(&home, "codex-weekly", now + 7200).unwrap().len(), 2);
    assert_eq!(pools(now), ["claude-weekly", "codex-weekly"]);
    // ltg 2.7 and 2.8 parse the same file as one preference: the earliest.
    let seen_by_old: Preference =
        serde_json::from_slice(&fs::read(preference_path(&home)).unwrap()).unwrap();
    assert_eq!(seen_by_old, old);

    // Each one ends by itself, and naming a pool again only moves its deadline.
    assert_eq!(pools(now + 3600), ["codex-weekly"]);
    assert!(pools(now + 7200).is_empty());
    assert_eq!(prefer(&home, "claude-weekly", now + 9000).unwrap().len(), 2);
    assert_eq!(pools(now), ["codex-weekly", "claude-weekly"]);

    assert_eq!(clear_preference(&home, Some("codex-weekly")).unwrap().len(), 1);
    assert_eq!(pools(now), ["claude-weekly"]);
    assert!(clear_preference(&home, None).unwrap().is_empty());
    assert!(clear_preference(&home, None).unwrap().is_empty());
    assert!(pools(now).is_empty());
    let _ = fs::remove_dir_all(home);
}

#[test]
fn claude_windows_are_utc_and_skip_activity_shares() {
    let now = common::parse_iso_to_epoch_secs("2026-12-12T01:00:00Z").unwrap();
    let v = json!({"num_turns":0,"result": "Current week (all models): 79% used · day 6 of 7 · resets Dec 13, 6pm (UTC)\r\nCurrent week (Fable): 92% used · resets Dec 13, 6:30pm (UTC)\n99% skills"});
    let parsed = parse_claude(&v, now).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].pool, "claude-weekly");
    assert_eq!(parsed[0].remaining_pct, 21.);
    assert_eq!(parsed[0].reset_at, "2026-12-13T18:00:00Z");
    assert_eq!(parsed[1].pool, "claude-fable-weekly");
    assert_eq!(parsed[1].remaining_pct, 8.);
    assert_eq!(parsed[1].reset_at, "2026-12-13T18:30:00Z");
    let december = common::parse_iso_to_epoch_secs("2026-12-31T20:00:00Z").unwrap();
    assert_eq!(
        claude_reset("Jan 1, 12am (UTC)", december),
        common::parse_iso_to_epoch_secs("2027-01-01T00:00:00Z")
    );
    assert_eq!(
        claude_reset("Jan 1, 12pm (UTC)", december),
        common::parse_iso_to_epoch_secs("2027-01-01T12:00:00Z")
    );
    for bad in [
        "Dec 11, 6pm (UTC)",
        "Dec 13, 6pm (JST)",
        "Dec 13, 13pm (UTC)",
        "Dec 13, 1:61am (UTC)",
        "Jan 1, 1am (UTC)",
    ] {
        assert_eq!(claude_reset(bad, now), None);
    }
    for bad in [
        "Estimated cost: $0",
        "Current week (all models): 101% used · resets Dec 13, 6pm (UTC)",
        "Current week (all models): 10% used · resets soon",
    ] {
        assert!(parse_claude(&json!({"num_turns":0,"result":bad}), now).is_err());
    }
    assert!(parse_claude(&json!({"num_turns":1,"result":v["result"]}), now).is_err());
}

#[test]
fn parser_failure_reaches_doctor_once_and_keeps_last_good_observation() {
    let home = std::env::temp_dir().join(format!("quota-issue-{}", win::random_hex(8)));
    let reset = common::unix_now_secs() + 3600;
    let previous = observation("claude-fable-weekly", 8., reset).unwrap();
    write(&home, "test", std::slice::from_ref(&previous)).unwrap();
    let run = || {
        refresh_with(&home, "test", false, |p| match p {
            Codex => Some(Ok(vec![observation("codex-weekly", 50., reset).unwrap()])),
            Antigravity => None,
            Claude => Some(p.parse(&json!({"num_turns":0,"result":"private-example"}))),
        })
        .unwrap()
    };
    let first = run();
    assert!(first["parse_errors"][0]["issue_id"].is_string());
    assert_eq!(first["updated"][0]["pool"], "codex-weekly");
    assert!(run()["parse_errors"][0]["issue_id"].is_null());
    let report = doctor::run_doctor(&home, true).unwrap();
    assert!(report.has_actionable);
    assert_eq!(report.issues.len(), 1);
    assert_eq!(report.issues[0].kind, "schema_drift");
    assert_eq!(report.issues[0].detail["component"], "quota");
    assert!(
        !serde_json::to_string(&report.issues)
            .unwrap()
            .contains("private-example")
    );
    let partial = refresh_with(&home, "test", false, |p| {
        (p == Claude).then(|| Ok(vec![observation("claude-weekly", 21., reset).unwrap()]))
    })
    .unwrap();
    assert_eq!(
        partial["parse_errors"][0]["reason"],
        "missing_previous_weekly"
    );
    let stored = read(&path(&home, "test").unwrap()).unwrap();
    assert_eq!(stored.len(), 3);
    assert_eq!(
        stored
            .iter()
            .find(|q| q.pool == previous.pool)
            .unwrap()
            .updated_at,
        previous.updated_at
    );
    let recovered = refresh_with(&home, "test", false, |p| {
        (p == Claude).then(|| {
            Ok(vec![
                observation("claude-weekly", 21., reset).unwrap(),
                observation("claude-fable-weekly", 7., reset).unwrap(),
            ])
        })
    })
    .unwrap();
    assert_eq!(recovered["parse_errors"], json!([]));
    assert_eq!(recovered["updated"][1]["remaining_pct"], 7.);
    let _ = fs::remove_dir_all(home);
}

#[test]
fn malformed_active_windows_are_not_hidden_by_valid_peers() {
    let reset = common::unix_now_secs() + 7200;
    let good = json!({"windowDurationMins":10080,"usedPercent":30,"resetsAt":reset});
    let broken = json!({"windowDurationMins":300,"usedPercent":"bad","resetsAt":reset});
    assert!(
        Codex
            .parse(&json!({"result":{"rateLimits":{"primary":good,"secondary":broken}}}))
            .is_err()
    );
    let good = json!({"id":"gemini-5h","remaining_fraction":0.2,"reset_time":common::epoch_secs_to_iso(reset)});
    let broken = json!({"id":"gemini-weekly","remaining_fraction":0.5,"reset_time":"bad"});
    assert!(
        Antigravity
            .parse(&json!({"command":{"data":{"groups":[{"buckets":[good,broken]}]}}}))
            .is_err()
    );
    // A spent weekly window disables the 5h bucket and omits its reset.
    let weekly = json!({"id":"gemini-weekly","remaining_fraction":0,"reset_time":common::epoch_secs_to_iso(reset)});
    let disabled = json!({"id":"gemini-5h","disabled":true,"remaining_fraction":0.7});
    let parsed = Antigravity
        .parse(&json!({"command":{"data":{"groups":[{"buckets":[weekly,disabled]}]}}}))
        .unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].pool, "gemini-weekly");
    assert_eq!(parsed[0].remaining_pct, 0.);
    let enabled = json!({"id":"gemini-5h","remaining_fraction":0.7});
    assert!(
        Antigravity
            .parse(&json!({"command":{"data":{"groups":[{"buckets":[weekly,enabled]}]}}}))
            .is_err()
    );
}

#[test]
fn antigravity_window_slightly_above_full_reads_as_full() {
    let reset = common::epoch_secs_to_iso(common::unix_now_secs() + 7200);
    let parse = |weekly: f64| {
        Antigravity.parse(&json!({"command":{"data":{"groups":[{"buckets":[
            {"id":"gemini-weekly","remaining_fraction":weekly,"reset_time":reset},
            {"id":"gemini-5h","remaining_fraction":0.5,"reset_time":reset}
        ]}]}}}))
    };
    let parsed = parse(1.0025).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].pool, "gemini-weekly");
    assert_eq!(parsed[0].remaining_pct, 100.);
    assert_eq!(parsed[1].remaining_pct, 50.);
    // A larger excess, such as a switch to percentages, is still a format change.
    for bad in [1.06, 80., -0.01] {
        assert_eq!(parse(bad).unwrap_err(), "percentage");
    }
}

#[test]
fn exhausted_until_refresh_round_trips_and_clears_on_fresh_reading() {
    let home = std::env::temp_dir().join(format!("quota-exhausted-{}", win::random_hex(8)));
    let exhausted = QuotaEntry {
        pool: "google-ai-plan-monthly".into(),
        remaining_pct: 0.0,
        reset_at: String::new(),
        updated_at: "2026-12-12T06:00:00Z".into(),
        exhausted_until_refresh: true,
    };
    write(&home, "desk", std::slice::from_ref(&exhausted)).unwrap();
    let stored = read(&path(&home, "desk").unwrap()).unwrap();
    assert_eq!(stored.len(), 1);
    assert!(stored[0].is_exhausted_until_refresh());

    // Invalid combinations with exhausted_until_refresh must fail validation.
    let bad_pct = QuotaEntry {
        remaining_pct: 5.0,
        ..exhausted.clone()
    };
    assert!(write(&home, "desk", &[bad_pct]).is_err());
    let bad_reset = QuotaEntry {
        reset_at: "2030-01-01T00:00:00Z".into(),
        ..exhausted.clone()
    };
    assert!(write(&home, "desk", &[bad_reset]).is_err());

    // A newer valid reading clears exhausted_until_refresh.
    let fresh = QuotaEntry {
        pool: "google-ai-plan-monthly".into(),
        remaining_pct: 92.0,
        reset_at: "2027-01-12T00:00:00Z".into(),
        updated_at: "2026-12-13T06:00:00Z".into(),
        exhausted_until_refresh: false,
    };
    write(&home, "desk", &[fresh]).unwrap();
    let stored = read(&path(&home, "desk").unwrap()).unwrap();
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].exhausted_until_refresh);
    assert_eq!(stored[0].remaining_pct, 92.0);
    let _ = fs::remove_dir_all(home);
}
