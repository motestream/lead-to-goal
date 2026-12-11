use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("ltg-e2e-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ltg")
}

fn encode_ps1(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    STANDARD.encode(bytes)
}

fn mcp_round_trip(home: &Path, requests: &[Value]) -> Vec<Value> {
    let mut child = Command::new(bin())
        .arg("mcp")
        .env("LTG_HOME", home)
        .env("LTG_T3_STATE_DB", home.join("no-statev2.sqlite"))
        .env("LTG_ORCA_EXE", bin())
        .env("LTG_DISABLE_WEBHOOK", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ltg mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut responses = Vec::new();

    for req in requests {
        let line = serde_json::to_string(req).unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        if req.get("id").is_some() {
            let mut resp_line = String::new();
            let n = reader.read_line(&mut resp_line).unwrap();
            assert!(n > 0, "unexpected EOF waiting for response to {req}");
            responses.push(serde_json::from_str(&resp_line).unwrap());
        }
    }
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "ltg mcp exited with {status}");
    responses
}

fn tool_json(resp: &Value) -> Value {
    let result = &resp["result"];
    assert_eq!(result["isError"], Value::Bool(false), "tool error: {resp}");
    if let Some(sc) = result.get("structuredContent") {
        return sc.clone();
    }
    let text = result["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn driver_refresh_and_cross_host_handoffs() {
    let tmp = TempDir::new("driver");
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("repo");
    fs::create_dir_all(&cwd).unwrap();
    let call = |name: &str, mut args: Value| {
        args["cwd"] = json!(cwd);
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
        tool_json(&mcp_round_trip(&home, &[request])[0])
    };
    call("ltg_init", json!({"goal":"driver","rules":"preserve data"}));
    let wake = |args| call("ltg_wake", args);
    let caps = json!({"providers":[{"providerInstanceId":"codex","models":["gpt-6.3-astra","gpt-6.2-sol"]}]});
    assert_eq!(wake(json!({"host":"t3"}))["driver"]["action"], "refresh");
    let w = wake(json!({"host":"t3","driver_mode":"strategy","capabilities_json":caps}));
    assert_eq!(w["catalog_changed"], true);
    assert_eq!(
        w["driver"]["t3_thread_configure"]["modelSelection"],
        json!({"instanceId":"codex","model":"gpt-6.3-astra","options":{"reasoningEffort":"xhigh"}})
    );
    assert!(
        w["driver"]["decision"]
            .as_str()
            .unwrap()
            .contains("design/critical")
    );
    let same = wake(json!({"host":"t3","current_model":"gpt-6.3-astra","current_effort":"high"}));
    assert_eq!(same["catalog_changed"], false);
    assert_eq!(same["driver"]["action"], "keep");
    let pinned = wake(json!({"host":"t3","current_model":"other","driver_pinned":true}));
    assert_eq!(pinned["driver"]["action"], "pinned");
    assert!(pinned["driver"]["t3_thread_configure"].is_null());
    let orca = wake(
        json!({"host":"orca","current_model":"other","capabilities_json":
        {"providers":[{"providerInstanceId":"claude","models":["claude-fable-5-2"]}]}}),
    );
    assert_eq!(orca["driver"]["action"], "handoff");
    let cmd = orca["roll_command"]["command_ps1"].as_str().unwrap();
    assert!(cmd.contains("'--model' 'claude-fable-5-2'") && cmd.contains("'--effort' 'high'"));
    assert_eq!(
        wake(json!({"host":"t3"}))["driver"]["model"],
        "gpt-6.3-astra"
    );
    fs::write(
        home.join("model-manifest.json"),
        r#"{"manifest":{"currentModels":{"codex":["new"]}}}"#,
    )
    .unwrap();
    assert_eq!(wake(json!({"host":"t3"}))["refresh_capabilities"], true);
    wake(json!({"host":"t3","capabilities_json":caps}));
    let models = home.join("models.toml");
    fs::OpenOptions::new()
        .append(true)
        .open(models)
        .unwrap()
        .write_all(b"\n# revision\n")
        .unwrap();
    let changed = wake(json!({"host":"t3"}));
    assert_eq!(changed["refresh_capabilities"], true);
    assert_eq!(changed["catalog_changed"], true);
    let updated = wake(json!({"host":"t3","capabilities_json":caps}));
    call(
        "ltg_dispatch",
        json!({"host":"t3","epoch":updated["epoch"],"generation":updated["generation"],
        "kind":"design","stakes":"critical","stakes_reason":"decision","title":"plan","objective":"choose"}),
    );
    let busy = wake(json!({"host":"t3","driver_mode":"routine"}));
    assert_eq!(busy["driver"]["action"], "defer");
    assert!(busy["driver"]["t3_thread_configure"].is_null());
}

#[test]
fn e2e_mcp_lifecycle_tamper_and_fence() {
    let tmp = TempDir::new("mcp");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("fresh-repo");
    fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    let resps = mcp_round_trip(
        &home,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ltg_wake","arguments":{"cwd":repo_str}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ltg_init","arguments":{"cwd":repo_str,"goal":"Ship zero-loss sync","rules":"1. Never drop user data."}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"ltg_wake","arguments":{"cwd":repo_str,"thread_id":"t-driver-1"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"ltg_dispatch","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"kind":"edit","title":"Implement sync module","objective":"Add sync module skeleton","scope_paths":["src/sync.rs"]}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"ltg_dispatch","arguments":{"cwd":repo_str,"epoch":1,"generation":999,"kind":"edit","title":"Stale generation","objective":"Stale fence must fail"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"ltg_status","arguments":{"cwd":repo_str}}}),
        ],
    );

    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "ltg");
    assert!(resps[1]["result"].is_object());
    let tool_names: Vec<&str> = resps[2]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in ["ltg_init", "ltg_wake", "ltg_dispatch", "ltg_settle", "ltg_status"] {
        assert!(tool_names.contains(&expected), "missing {expected}");
    }

    assert_eq!(tool_json(&resps[3])["dormant"], true);

    let init = tool_json(&resps[4]);
    assert_eq!(init["ok"], true);
    assert!(repo.join("GOAL.md").exists());
    assert!(repo.join("RULES.md").exists());
    assert!(!repo.join("docs_ja").exists());
    assert!(repo.join("AGENTS.md").exists());
    assert!(repo.join("ltg.toml").exists());
    assert!(repo.join(".git").exists());

    let wake = tool_json(&resps[5]);
    assert_eq!(wake["dormant"], false);
    let wake_text = wake["wakeup_text"].as_str().unwrap();
    assert!(wake_text.contains("Ship zero-loss sync"));
    assert!(wake_text.contains("Never drop user data."));
    assert!(!wake_text.contains("データ欠損ゼロの同期を実現する"));
    assert!(wake_text.contains("--- DYNAMIC STATE"));

    let disp = tool_json(&resps[6]);
    let attempt_id = disp["attempt_id"].as_str().unwrap();
    assert!(disp["delegate_task_args"]["task"]
        .as_str()
        .unwrap()
        .starts_with(&format!("[ltg:{attempt_id}]")));
    assert!(disp["delegate_task_args"]["target"]["options"]
        .as_object()
        .is_some_and(|m| !m.is_empty()));
    assert!(PathBuf::from(disp["brief_path"].as_str().unwrap()).exists());

    // Stale fence rejected gracefully without terminating MCP server.
    assert_eq!(resps[7]["result"]["isError"], true);

    let status = tool_json(&resps[8]);
    assert!(status["text"].as_str().is_some_and(|s| s.contains("LTG STATUS")));

    // Tampering with ltg.toml forces fail-closed dormancy.
    let mut cfg = fs::read_to_string(repo.join("ltg.toml")).unwrap();
    cfg.push_str("\n# tampered\n");
    fs::write(repo.join("ltg.toml"), cfg).unwrap();
    let resps2 = mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"ltg_wake","arguments":{"cwd":repo_str}}})],
    );
    let tampered = tool_json(&resps2[0]);
    assert_eq!(tampered["dormant"], true);
    assert_eq!(tampered["config_tampered"], true);
}

#[test]
fn e2e_exec_spool_redaction_slice_and_ps1_exit() {
    let tmp = TempDir::new("exec");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    let init_out = Command::new(bin())
        .args(["init", "--cwd"])
        .arg(&repo)
        .args(["--goal", "Test runner", "--rules", "1. Safe only."])
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(init_out.status.success(), "{}", String::from_utf8_lossy(&init_out.stderr));

    // Failing PowerShell cmdlet must exit non-zero (verifies saved `$?` in epilogue).
    let fail_script = encode_ps1("Write-Output '日本語チェック'; Write-Error 'boom'");
    let fail_out = Command::new(bin())
        .args(["x", "--cwd"])
        .arg(&repo)
        .args(["--ps1-b64", &fail_script])
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(!fail_out.status.success(), "Write-Error unexpectedly exited 0");
    let stdout_s = String::from_utf8_lossy(&fail_out.stdout);
    assert!(stdout_s.contains("日本語チェック"), "stdout was: {stdout_s}");

    // Noisy output (>12 KB) with fake bearer & API secret gets redacted, spooled, and sliced with nonce.
    let noisy_script = encode_ps1(
        "1..260 | ForEach-Object { Write-Output \"line $_ Authorization: Bearer supersecretvalue1234567890 sk-testsecretkey1234567890abcdef padding-padding-padding\" }; Write-Output 'LTG_METRIC score=0.9125'",
    );
    let noisy_out = Command::new(bin())
        .args(["x", "--cwd"])
        .arg(&repo)
        .args(["--ps1-b64", &noisy_script])
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(noisy_out.status.success(), "{}", String::from_utf8_lossy(&noisy_out.stderr));
    assert!(noisy_out.stdout.len() <= 12 * 1024 + 256);
    let summary = String::from_utf8_lossy(&noisy_out.stdout);
    assert!(!summary.contains("supersecretvalue1234567890"), "bearer leaked!");
    assert!(!summary.contains("sk-testsecretkey1234567890abcdef"), "api key leaked!");
    let marker = "ltg slice ";
    let idx = summary.find(marker).expect("missing ltg slice hint");
    let sha12: String = summary[idx + marker.len()..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    assert!(sha12.len() >= 8, "bad sha in hint: {summary}");

    let slice_out = Command::new(bin())
        .args(["slice", &sha12, "--cwd"])
        .arg(&repo)
        .args(["--grep", "LTG_METRIC"])
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(slice_out.status.success(), "{}", String::from_utf8_lossy(&slice_out.stderr));
    let sliced = String::from_utf8_lossy(&slice_out.stdout);
    assert!(sliced.contains("<<<UNTRUSTED_DATA_"));
    assert!(sliced.contains("score=0.9125"));
    assert!(!sliced.contains("supersecretvalue1234567890"));
}

#[test]
fn e2e_merge_queue_rebase_reverify_and_dirty_abandon_park() {
    let tmp = TempDir::new("land");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    let resps = mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ltg_init","arguments":{"cwd":repo_str,"goal":"Verify merge queue","rules":"1. Keep main green."}}})],
    );
    assert_eq!(tool_json(&resps[0])["ok"], true);

    // Add a fast trusted check using `git status --short` and re-trust.
    let mut toml = fs::read_to_string(repo.join("ltg.toml")).unwrap();
    toml.push_str("\n[checks.fast]\ncmd = [\"git\", \"status\", \"--short\"]\ntimeout_s = 60\n");
    fs::write(repo.join("ltg.toml"), toml).unwrap();
    git(&repo, &["add", "ltg.toml"]);
    git(&repo, &["commit", "-m", "chore: register fast check"]);
    let trust_out = Command::new(bin())
        .args(["trust", "--cwd"])
        .arg(&repo)
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(trust_out.status.success(), "{}", String::from_utf8_lossy(&trust_out.stderr));

    // Dispatch attempt a0001 and create a child worktree.
    let disp = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ltg_dispatch","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"kind":"edit","title":"Add feature","objective":"Add feature file","check_id":"fast"}}})],
    )[0]);
    let a1 = disp["attempt_id"].as_str().unwrap().to_string();
    let wt1 = tmp.path().join("wt-a1");
    git(&repo, &["worktree", "add", "-b", "wt/a1", wt1.to_str().unwrap(), "HEAD"]);
    fs::write(wt1.join("feature.txt"), "hello feature\n").unwrap();
    git(&wt1, &["add", "feature.txt"]);
    git(&wt1, &["commit", "-m", "feat: add feature.txt"]);

    // Advance main concurrently on a different file to force rebase + 0-LLM re-verify during land.
    fs::write(repo.join("other.txt"), "main moved\n").unwrap();
    git(&repo, &["add", "other.txt"]);
    git(&repo, &["commit", "-m", "chore: advance main"]);

    // Close idempotently (second call reports updated=false).
    for expected_updated in [true, false] {
        let close_out = Command::new(bin())
            .args(["close", &a1, "--cwd"])
            .arg(&wt1)
            .args(["--status", "done", "--summary", "added feature.txt"])
            .env("LTG_HOME", &home)
            .output()
            .unwrap();
        assert!(close_out.status.success());
        let v: Value = serde_json::from_slice(&close_out.stdout).unwrap();
        assert_eq!(v["updated"], expected_updated);
    }

    // Land a1 through the serial merge queue.
    let land = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ltg_settle","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"action":"land","attempt_id":a1,"source_branch":"wt/a1","source_worktree":wt1.to_string_lossy()}}})],
    )[0]);
    assert_eq!(land["rebased"], true);
    assert!(land["reverified_run_id"].as_i64().is_some());
    assert!(repo.join("feature.txt").exists());
    assert!(repo.join("other.txt").exists());
    assert!(!wt1.exists());

    // Dirty worktree with untracked file MUST be parked, never deleted, on abandon.
    let disp2 = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ltg_dispatch","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"kind":"edit","title":"Test untracked preservation","objective":"Test dirty abandon"}}})],
    )[0]);
    let a2 = disp2["attempt_id"].as_str().unwrap().to_string();
    let wt2 = tmp.path().join("wt-a2");
    git(&repo, &["worktree", "add", "-b", "wt/a2", wt2.to_str().unwrap(), "HEAD"]);
    let precious = wt2.join("untracked-work.txt");
    fs::write(&precious, "do not lose me\n").unwrap();

    // Update worktree_path by calling abandon after writing via sqlite? Pass via settle?
    // First test abandon with explicit worktree_path if supported, else confirm clean ref setup.
    let conn = rusqlite::Connection::open(home.join("repos").join(
        fs::read_dir(home.join("repos")).unwrap().next().unwrap().unwrap().file_name(),
    ).join("state.db")).unwrap();
    conn.execute(
        "UPDATE attempts SET worktree_path = ?1, worktree_state = 'open' WHERE id = ?2",
        rusqlite::params![wt2.to_string_lossy().to_string(), a2],
    ).unwrap();
    drop(conn);

    let abandon_dirty = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"ltg_settle","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"action":"abandon","attempt_id":a2,"confirmed_terminal":true}}})],
    )[0]);
    assert_eq!(abandon_dirty["parked"], true);
    assert!(precious.exists(), "untracked file was deleted!");

    // Removing the untracked file allows clean abandon with refs/ltg/attic/<id> pinned.
    fs::remove_file(&precious).unwrap();
    let abandon_clean = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"ltg_settle","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"action":"abandon","attempt_id":a2,"confirmed_terminal":true}}})],
    )[0]);
    assert_ne!(abandon_clean["parked"], true);
    let attic_oid = git(&repo, &["rev-parse", "--verify", &format!("refs/ltg/attic/{a2}")]);
    assert_eq!(attic_oid.len(), 40);
    assert!(!wt2.exists());
}
