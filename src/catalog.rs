//! Catalog deployment, per-host freshness and inexpensive out-of-session checks.
use crate::{
    common::{self, DEFAULT_MODELS_TOML, LtgResult},
    db, doctor,
    orca::{self, HostKind},
    route,
    win::atomic_write_bytes,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, path::Path};

const V2_DEFAULT: &str = "60dfd207df74b1f1615db170c365e9e6dba651130fb7b5b145d0a6edf9abe607";

/// How long an observed host inventory stays usable.
pub const FRESH_SECS: u64 = 1800;

pub fn revision(raw: &str) -> String {
    common::sha256_hex(raw.replace("\r\n", "\n").as_bytes())
}

/// Only replace a shipped catalog. Never infer "unmodified" from a schema version.
pub fn sync_bundled(home: &Path) -> LtgResult<()> {
    route::validate_catalog(DEFAULT_MODELS_TOML)?;
    let path = home.join("models.toml");
    let marker = home.join("bundled.sha256");
    let next = revision(DEFAULT_MODELS_TOML);
    match fs::read_to_string(&path) {
        Ok(raw) => {
            let old = revision(&raw);
            if old != next {
                if old != V2_DEFAULT && fs::read_to_string(&marker).ok().as_deref() != Some(&old) {
                    eprintln!(
                        "Custom models.toml preserved. Review the bundled catalog for updates."
                    );
                    return Ok(());
                }
                atomic_write_bytes(&home.join("models.toml.previous"), raw.as_bytes())?;
                atomic_write_bytes(&path, DEFAULT_MODELS_TOML.as_bytes())?;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            atomic_write_bytes(&path, DEFAULT_MODELS_TOML.as_bytes())?
        }
        Err(e) => return Err(e.into()),
    }
    atomic_write_bytes(&marker, next.as_bytes())
}

// The T3 manifest contains preview and restricted IDs. It can invalidate a cache,
// but only orchestrator_capabilities can authorize a session's model selection.
fn manifest_revision() -> Option<String> {
    let path = common::default_t3_state_db()?.with_file_name("model-manifest.json");
    let val: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let ids = val.pointer("/manifest/currentModels")?.as_object()?;
    Some(revision(&serde_json::to_string(ids).ok()?))
}

pub fn stamp(host: HostKind, catalog: &str) -> Value {
    json!({"catalog":revision(catalog), "manifest":if host == HostKind::T3 {manifest_revision()} else {None}})
}

pub fn record(conn: &Connection, host: HostKind, stamp: &Value, caps: &Value) -> LtgResult<()> {
    record_at(conn, host, stamp, caps, common::unix_now_secs())
}

/// When the stored inventory was observed, or 0.
pub fn observed_at(conn: &Connection, host: HostKind) -> LtgResult<u64> {
    let last = db::get_meta(conn, &format!("observed_{}", host.as_str()))?.unwrap_or_default();
    Ok(last["at"].as_u64().unwrap_or_default())
}

pub fn record_at(conn: &Connection, host: HostKind, stamp: &Value, caps: &Value, at: u64) -> LtgResult<()> {
    if !caps["providers"].is_array() && !caps["result"]["providers"].is_array() && !caps.is_array()
    {
        return Err(common::LtgError::new(
            "invalid_capabilities",
            "expected a host provider list",
        ));
    }
    db::set_meta(conn, "capabilities_host", &json!(host.as_str()))?;
    db::set_meta(conn, &format!("capabilities_{}", host.as_str()), caps)?;
    db::set_meta(conn, "capabilities", caps)?;
    db::set_meta(
        conn,
        &format!("observed_{}", host.as_str()),
        &json!({"stamp":stamp,"at":at}),
    )
}

pub fn refresh_due(conn: &Connection, host: HostKind, stamp: &Value) -> LtgResult<bool> {
    let last = db::get_meta(conn, &format!("observed_{}", host.as_str()))?.unwrap_or_default();
    let now = common::unix_now_secs();
    let at = last["at"].as_u64().unwrap_or_default();
    Ok(&last["stamp"] != stamp || at > now || now - at >= FRESH_SECS)
}

fn changed(home: &Path, host: &str, fingerprint: &str, detail: Value) -> LtgResult<bool> {
    let path = home.join(format!("monitor-{host}.sha256"));
    let old = fs::read_to_string(&path).ok();
    if old.as_deref() == Some(fingerprint) {
        return Ok(false);
    }
    let notify = old.is_some() || host == "orca";
    if notify {
        doctor::append_harness_issue(
            home,
            "model_catalog_changed",
            "cli",
            None,
            Some(&format!("monitor:{host}:{fingerprint}")),
            &format!(
                "{host} model inventory changed. Recheck live capabilities before recalibrating."
            ),
            detail,
        )?;
    }
    atomic_write_bytes(&path, fingerprint.as_bytes())?;
    Ok(notify)
}

/// No LLM call, project wake, trust mutation or simulated driver activity.
pub fn check(home: &Path) -> LtgResult<Value> {
    let mut report = json!({"t3":null,"orca":null});
    if let Some(id) = manifest_revision() {
        report["t3"] =
            json!({"changed":changed(home,"t3",&id,json!({"manifest":id}))?,"manifest":id});
    }
    if let Some(caps) = orca::find_orca_exe()
        .as_deref()
        .and_then(orca::collect_orca_capabilities)
    {
        let models = fs::read_to_string(route::ensure_models_toml(home)?)?;
        route::validate_catalog(&models)?;
        let added = route::detect_new_models(&models, &caps);
        let removed = route::detect_removed_models(&models, &caps);
        let delta = json!({"added":added, "removed":removed});
        // Ignore order, aliases and excluded endpoints.
        let id = revision(&delta.to_string());
        let alert = if added.is_empty() && removed.is_empty() {
            atomic_write_bytes(&home.join("monitor-orca.sha256"), id.as_bytes())?;
            false
        } else {
            changed(home, "orca", &id, delta.clone())?
        };
        report["orca"] = json!({"changed":alert, "delta":delta});
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_expire_independently_without_changing_the_inventory() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value_json TEXT, updated_at TEXT);",
        )
        .unwrap();
        let caps = json!({"providers":[]});
        let stamp = json!({"catalog":"first"});
        record(&conn, HostKind::T3, &stamp, &caps).unwrap();
        assert!(!refresh_due(&conn, HostKind::T3, &stamp).unwrap());
        assert!(refresh_due(&conn, HostKind::Orca, &stamp).unwrap());
        assert!(refresh_due(&conn, HostKind::T3, &json!({"catalog":"second"})).unwrap());
        db::set_meta(
            &conn,
            "observed_t3",
            &json!({"at":common::unix_now_secs()-1800,"stamp":stamp}),
        )
        .unwrap();
        assert!(refresh_due(&conn, HostKind::T3, &stamp).unwrap());
        assert_eq!(db::get_meta(&conn, "capabilities_t3").unwrap(), Some(caps));
    }

    #[test]
    fn manifest_change_notifies_once_and_orca_drift_on_first_check() {
        let dir = std::env::temp_dir().join(format!("ltg-monitor-{}", crate::win::random_hex(12)));
        assert!(!changed(&dir, "t3", "initial", json!({})).unwrap());
        assert!(changed(&dir, "t3", "new", json!({})).unwrap());
        assert!(!changed(&dir, "t3", "new", json!({})).unwrap());
        assert!(changed(&dir, "orca", "missing", json!({})).unwrap());
        let report = doctor::run_doctor(&dir, true).unwrap();
        assert!(report.has_actionable);
        assert_eq!(report.issues.len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
