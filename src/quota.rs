//! Explicit opt-in sharing. Profiles contain only named pools and their last observation.
use crate::{
    common::{self, LtgError, LtgResult, QuotaEntry},
    db, win,
};
use rusqlite::Connection;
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
        if !common::is_valid_id(&q.pool)
            || !common::valid_utc(&q.reset_at)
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

fn observation(pool: &str, remaining: f64, reset: u64) -> Option<QuotaEntry> {
    if reset <= common::unix_now_secs() || !(0.0..=100.0).contains(&remaining) {
        return None;
    }
    Some(QuotaEntry {
        pool: pool.into(),
        remaining_pct: remaining,
        reset_at: common::epoch_secs_to_iso(reset),
        updated_at: common::utc_now_iso(),
    })
}

fn parse_codex(v: &Value) -> Vec<QuotaEntry> {
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|k| {
            let w = &v["result"]["rateLimits"][k];
            let pool = match w["windowDurationMins"].as_u64()? {
                10080 => "codex-weekly",
                300 => "codex-5h",
                _ => return None,
            };
            observation(
                pool,
                100.0 - w["usedPercent"].as_f64()?,
                w["resetsAt"].as_u64()?,
            )
        })
        .collect()
}

fn parse_agy(v: &Value) -> Vec<QuotaEntry> {
    v["command"]["data"]["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["buckets"].as_array().into_iter().flatten())
        .filter_map(|w| {
            let pool = w["id"].as_str()?;
            if !matches!(pool, "gemini-weekly" | "gemini-5h") {
                return None;
            }
            observation(
                pool,
                100.0 * w["remaining_fraction"].as_f64()?,
                common::parse_iso_to_epoch_secs(w["reset_time"].as_str()?)?,
            )
        })
        .collect()
}

// Query the installed CLIs. No prompt, transcript, account details or authentication files.
fn collect(codex: bool) -> Option<Vec<QuotaEntry>> {
    let (exe, args) = if codex {
        ("codex.exe", vec!["app-server"])
    } else {
        ("agy.exe", vec!["usage", "--json"])
    };
    let exe = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(exe))
        .find(|p| p.is_file())?;
    let mut proc = Command::new(exe)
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
        if !codex {
            drop(input);
            let value: Value = serde_json::from_reader(output).ok()?;
            send.send(parse_agy(&value)).ok()?;
            return Some(());
        }
        writeln!(input,"{}",json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"ltg_usage","version":env!("CARGO_PKG_VERSION")}}})).ok()?;
        let mut line = String::new();
        while output.read_line(&mut line).ok()? != 0 {
            let value: Value = serde_json::from_str(&line).ok()?;
            if value["id"] == 1 && value.get("result").is_some() {
                writeln!(input, "{}", json!({"method":"initialized"})).ok()?;
                writeln!(
                    input,
                    "{}",
                    json!({"id":2,"method":"account/rateLimits/read","params":null})
                )
                .ok()?;
            } else if value["id"] == 2 {
                send.send(parse_codex(&value)).ok()?;
                break;
            }
            line.clear();
        }
        Some(())
    });
    let result = rx.recv_timeout(Duration::from_secs(20)).ok();
    for _ in 0..10 {
        if proc.try_wait().ok().flatten().is_some() {
            return result;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = proc.kill();
    let _ = proc.wait();
    result
}
pub fn refresh(home: &Path, alias: &str, monitor: bool) -> LtgResult<Value> {
    path(home, alias)?;
    let mut updates = Vec::new();
    let mut unavailable = Vec::new();
    for codex in [true, false] {
        let mut values = collect(codex).unwrap_or_default();
        if values.is_empty() {
            unavailable.push(if codex { "codex" } else { "antigravity" });
        }
        updates.append(&mut values);
    }
    write(home, alias, &updates)?;
    if monitor {
        win::atomic_write_bytes(&home.join("quota-monitor"), alias.as_bytes())?;
    }
    Ok(json!({"profile":alias,"updated":updates,"unavailable":unavailable}))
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
    );
    assert_eq!(codex.len(), 1);
    assert_eq!(codex[0].remaining_pct, 49.);
    let agy = parse_agy(
        &json!({"command":{"data":{"groups":[{"buckets":[{"id":"gemini-5h","remaining_fraction":0.8,"reset_time":common::epoch_secs_to_iso(reset)}]}]}}}),
    );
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
