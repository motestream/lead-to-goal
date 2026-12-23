use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);

#[path = "research/relay.rs"]
mod relay;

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
    assert!(w["driver"]["decision"].is_null());
    assert!(w["progress"].is_object());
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
    assert_eq!(busy["driver"]["effort"], "medium");
    assert!(busy["driver"]["decision"].is_null());
    assert!(busy["driver"]["t3_thread_configure"].is_null());
    assert!(!busy["wakeup_text"].as_str().unwrap().contains("high_effort"));
    let st = call("ltg_status", json!({}));
    assert_eq!(st["metrics"]["rung_counts"]["r3"], 1);
    assert_eq!(st["metrics"]["stakes_counts"]["critical"], 1);
    assert!(st["text"].as_str().unwrap().contains("rungs 0/0/1 · stakes 0/0/1"));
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

struct Scenario {
    _tmp: TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Scenario {
    fn new() -> Self {
        let tmp = TempDir::new("gate");
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let s = Self {
            _tmp: tmp,
            home,
            repo,
        };
        tool_json(&s.call(
            "ltg_init",
            json!({"goal":"実現したいこと".repeat(1200),"rules":"大切な規則".repeat(900)}),
        ));
        s
    }
    fn call(&self, name: &str, mut args: Value) -> Value {
        args["cwd"] = json!(self.repo);
        if matches!(name, "ltg_dispatch" | "ltg_settle") {
            args["epoch"] = json!(1);
            args["generation"] = json!(1);
        }
        mcp_round_trip(&self.home,&[json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})])[0].clone()
    }
    fn cli(&self, path: &Path, args: &[&str]) -> bool {
        Command::new(bin())
            .args(args)
            .current_dir(path)
            .env("LTG_HOME", &self.home)
            .env("LTG_DISABLE_WEBHOOK", "1")
            .output()
            .unwrap()
            .status
            .success()
    }
    fn check(&self, cmd: &str) {
        let file = self.repo.join("ltg.toml");
        let base = fs::read_to_string(&file).unwrap();
        fs::write(file,format!("{}\n[checks.fast]\ncmd = {cmd}\ntimeout_s = 2\n[checks.extra]\ncmd=['git','status']\n",base.split("[checks.fast]").next().unwrap())).unwrap();
        git(&self.repo, &["commit", "-am", "register checks"]);
        assert!(self.cli(&self.repo, &["trust"]));
    }
}

#[test]
fn contract_and_wait_survive_long_history_and_session_change() {
    let s = Scenario::new();
    let req = json!({"kind":"read","title":"external","objective":"condition"});
    let a = tool_json(&s.call("ltg_dispatch", req.clone()));
    assert_eq!(s.call("ltg_dispatch", req)["result"]["isError"], true);
    assert!(s.cli(
        &s.repo,
        &[
            "close",
            a["attempt_id"].as_str().unwrap(),
            "--status",
            "waiting",
            "--summary",
            "評価結果を確認",
            "--review-by",
            "2030-01-01T00:00:00Z"
        ]
    ));
    let db = fs::read_dir(s.home.join("repos"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("state.db");
    let c = rusqlite::Connection::open(db).unwrap();
    let mut stmt = c
        .prepare("SELECT name FROM pragma_table_info('attempts')")
        .unwrap();
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for i in 1..=125 {
        let vals = cols
            .iter()
            .map(|k| match k.as_str() {
                "id" | "client_request_id" => format!("'copy{i}'"),
                "status" if i <= 100 => "'closed'".into(),
                "status" => "'reserved'".into(),
                _ => k.clone(),
            })
            .collect::<Vec<_>>()
            .join(",");
        c.execute(
            &format!("INSERT INTO attempts SELECT {vals} FROM attempts WHERE id='a0001'"),
            [],
        )
        .unwrap();
    }
    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"first"})));
    assert_eq!(wake["contract_unread"], true);
    assert!(wake["wakeup_estimated_tokens"].as_u64().unwrap() <= 1800);
    assert_eq!(wake["open"]["items"][0]["condition"], "評価結果を確認");
    assert_eq!(wake["open"]["next_offset"], 20);
    let rest = tool_json(&s.call("ltg_status", json!({"open_offset":20})));
    assert_eq!(rest["items"].as_array().unwrap().len(), 6);
    let full = tool_json(&s.call("ltg_status", json!({"include_contract":true})));
    assert!(
        full["contract"]
            .as_str()
            .unwrap()
            .contains(&"大切な規則".repeat(900))
    );
    for (id, expected) in [("first", false), ("second", true)] {
        let next = tool_json(&s.call(
            "ltg_wake",
            json!({"thread_id":id,"contract_hash":full["contract_hash"]}),
        ));
        assert_eq!(next["contract_unread"], expected);
    }
}

#[test]
fn shared_receipts_and_adopted_results_survive_context_changes() {
    let s = Scenario::new();
    let branch = git(&s.repo, &["branch", "--show-current"]);
    let task = tool_json(&s.call("ltg_dispatch", json!({"kind":"design","title":"design","objective":"compare"})));
    let id = &task["attempt_id"];
    assert!(task["after_launch"].as_str().unwrap().contains("Omit source_worktree"));
    assert!(task["after_close"].as_str().unwrap().contains("evidence_ref"));
    for (path, name) in [(&s.home, &branch[..]), (&s.repo, "wrong")] {
        let bad = s.call("ltg_settle", json!({"action":"bind","attempt_id":id,"task_id":"task",
            "source_worktree":path,"source_branch":name}));
        assert_eq!(bad["result"]["isError"], true);
    }
    tool_json(&s.call("ltg_settle", json!({"action":"bind","attempt_id":id,"task_id":"task",
        "session_id":"worker","source_worktree":s.repo,"source_branch":branch})));
    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"first"})));
    assert_eq!(wake["driver"]["delegation"]["active_or_reserved"], 1);
    assert_eq!(wake["open"]["items"][0]["task_id"], "task");
    assert_eq!(wake["open"]["items"][0]["session_id"], "worker");
    let details = tool_json(&s.call("ltg_status", json!({"attempt_id":id})));
    assert_eq!(details["attempt"]["worktree_state"], "none");
    assert!(details["attempt"]["worktree_path"].is_null());
    assert!(s.cli(&s.repo, &["close", id.as_str().unwrap(), "--status", "done", "--summary", "decision"]));
    for bad in [Value::Null, json!("   ")] {
        assert!(s.call("ltg_settle", json!({"action":"adopt","attempt_id":id,"evidence_ref":bad}))
            .to_string().contains("evidence_ref"));
    }
    tool_json(&s.call("ltg_settle", json!({"action":"adopt","attempt_id":id,"evidence_ref":"report.md"})));
    tool_json(&s.call("ltg_settle", json!({"action":"frontier","text":"NEXT verify"})));
    let next = tool_json(&s.call("ltg_wake", json!({"thread_id":"second"})));
    assert_eq!(next["frontier"], "NEXT verify");
    assert_eq!(next["driver"]["delegation"]["active_or_reserved"], 0);
    assert_eq!(next["recent_outcomes"][0]["evidence_ref"], "report.md");
    assert_eq!(next["recent_outcomes"][0]["summary"], "decision");
}

#[test]
fn failed_and_non_edit_attempts_cannot_clear_drift() {
    let s = Scenario::new();
    s.check("['git','status']");
    let head = git(&s.repo, &["rev-parse", "HEAD"]);
    for (kind, status) in [
        ("edit", "failed"),
        ("experiment", "done"),
        ("design", "done"),
    ] {
        let a = tool_json(&s.call(
            "ltg_dispatch",
            json!({"kind":kind,"title":"test","objective":"test"}),
        ));
        let id = a["attempt_id"].as_str().unwrap();
        assert!(s.cli(
            &s.repo,
            &["close", id, "--status", status, "--summary", "outcome"]
        ));
        assert!(
            s.call("ltg_settle", json!({"action":"land","attempt_id":id}))
                .to_string()
                .contains("not_landable")
        );
        if kind != "edit" {
            tool_json(&s.call(
                "ltg_settle",
                json!({"action":"adopt","attempt_id":id,"evidence_ref":"report"}),
            ));
        }
        assert_eq!(
            tool_json(&s.call("ltg_status", json!({})))["drift_detected"],
            true
        );
    }
    assert!(!s.cli(
        &s.repo,
        &["baseline", "--expect-oid", "bad", "--reason", "audit"]
    ));
    assert!(s.cli(
        &s.repo,
        &["baseline", "--expect-oid", &head, "--reason", "audit"]
    ));
    let report = tool_json(&s.call("ltg_status", json!({})));
    assert_eq!(report["drift_detected"], false);
    assert_eq!(report["metrics"]["landings"]["verified_self_test"], 0);
    assert_eq!(git(&s.repo, &["rev-parse", "HEAD"]), head);
}

#[test]
fn fast_cannot_be_replaced_and_approval_is_bound_to_exact_tree() {
    let s = Scenario::new();
    s.check("['git','ls-files','--error-unmatch','required.txt']");
    let parent=tool_json(&s.call("ltg_dispatch",json!({"kind":"edit","title":"gate","objective":"test","require_review":true,"check_id":"extra"})));
    let id = parent["attempt_id"].as_str().unwrap();
    let land = || s.call("ltg_settle", json!({"action":"land","attempt_id":id}));
    assert!(land().to_string().contains("not_landable"));
    let wt = s._tmp.path().join("worker");
    git(
        &s.repo,
        &["worktree", "add", "-b", "candidate", wt.to_str().unwrap()],
    );
    tool_json(&s.call("ltg_settle",json!({"action":"bind","attempt_id":id,"task_id":"task","session_id":"worker","source_worktree":wt,"source_branch":"candidate"})));
    assert_eq!(
        s.call(
            "ltg_settle",
            json!({"action":"bind","attempt_id":id,"task_id":"wrong"})
        )["result"]["isError"],
        true
    );
    let main = git(&s.repo, &["rev-parse", "HEAD"]);
    let change = |file: &str| {
        fs::write(wt.join(file), "ok").unwrap();
        git(&wt, &["add", file]);
        git(&wt, &["commit", "-m", "worker"]);
        assert!(s.cli(&wt, &["close", id, "--status", "done", "--summary", "done"]));
        assert!(land().to_string().contains("review_required"));
    };
    let review = |verdict: &str| {
        let rev = tool_json(&s.call(
            "ltg_dispatch",
            json!({"kind":"review","parent_attempt_id":id,"title":"gate","objective":"review"}),
        ));
        assert_ne!(
            rev["route"]["underlying_vendor"],
            parent["route"]["underlying_vendor"]
        );
        assert!(s.cli(
            &s.repo,
            &[
                "close",
                rev["attempt_id"].as_str().unwrap(),
                "--status",
                "done",
                "--summary",
                "results",
                "--verdict",
                verdict,
                "--reviewed-hash",
                rev["review_hash"].as_str().unwrap()
            ]
        ));
    };
    change("initial.txt");
    assert!(s.call("ltg_dispatch",json!({"kind":"review","parent_attempt_id":id,"title":"bad","objective":"bad","exclude_vendors":["codex"]})).to_string().contains("invalid_vendor"));
    review("changes_requested");
    assert!(land().to_string().contains("review_blocked"));
    review("approve");
    assert!(land().to_string().contains("reverify_failed"));
    assert_eq!(main, git(&s.repo, &["rev-parse", "HEAD"]));
    change("required.txt");
    review("approve");
    let landed = tool_json(&land());
    assert_eq!(landed["verify_class"], "verified_independent");
    assert!(landed["extra_run_id"].is_number());
    assert!(wt.exists());
    assert!(land().to_string().contains("attempt_already_settled"));
    let record = tool_json(&s.call("ltg_status", json!({"attempt_id":id})));
    assert_eq!(record["proof"]["test_exit"], 0);
    assert_eq!(
        record["proof"]["checked_tree"],
        record["proof"]["reviewed_tree"]
    );
}

#[test]
fn approval_survives_path_disjoint_rebase_but_not_overlapping_one() {
    let s = Scenario::new();
    fs::write(s.repo.join("shared.txt"), "a\nb\nc\nd\ne\nf\ng\nh\n").unwrap();
    git(&s.repo, &["add", "shared.txt"]);
    git(&s.repo, &["commit", "-m", "seed shared"]);
    s.check("['git','status']");
    // Dispatch an edit, commit `edit` in its worktree, close it and approve its exact tree.
    let reviewed = |n: usize, file: &str, edit: &dyn Fn(&Path)| -> String {
        let parent = tool_json(&s.call("ltg_dispatch",json!({"kind":"edit","title":format!("gate {n}"),"objective":"test","require_review":true})));
        let id = parent["attempt_id"].as_str().unwrap().to_owned();
        let wt = s._tmp.path().join(format!("worker{n}"));
        let branch = format!("candidate{n}");
        git(&s.repo, &["worktree", "add", "-b", &branch, wt.to_str().unwrap()]);
        tool_json(&s.call("ltg_settle",json!({"action":"bind","attempt_id":id,"task_id":format!("task{n}"),"session_id":format!("worker{n}"),"source_worktree":wt,"source_branch":branch})));
        edit(&wt);
        git(&wt, &["add", file]);
        git(&wt, &["commit", "-m", "worker"]);
        assert!(s.cli(&wt, &["close", &id, "--status", "done", "--summary", "done"]));
        let rev = tool_json(&s.call(
            "ltg_dispatch",
            json!({"kind":"review","parent_attempt_id":id,"title":format!("gate {n}"),"objective":"review"}),
        ));
        assert!(s.cli(&s.repo, &["close", rev["attempt_id"].as_str().unwrap(), "--status", "done",
            "--summary", "results", "--verdict", "approve", "--reviewed-hash", rev["review_hash"].as_str().unwrap()]));
        id
    };
    let advance_main = |file: &str, body: &str| {
        fs::write(s.repo.join(file), body).unwrap();
        git(&s.repo, &["add", file]);
        git(&s.repo, &["commit", "-m", "main moved"]);
    };
    let land = |id: &str| s.call("ltg_settle", json!({"action":"land","attempt_id":id}));

    // Main advances on a different path after approval: the reviewed diff is unchanged by the rebase.
    let disjoint = reviewed(1, "feature.txt", &|wt| fs::write(wt.join("feature.txt"), "ok").unwrap());
    advance_main("other.txt", "main moved\n");
    let landed = tool_json(&land(&disjoint));
    assert_eq!(landed["rebased"], true);
    assert_eq!(landed["verify_class"], "verified_independent");
    assert!(landed["reviewer"].is_string());

    // Main advances on the same path: a clean auto-merge still needs a fresh review.
    let overlap = reviewed(2, "shared.txt", &|wt| {
        fs::write(wt.join("shared.txt"), "A\nb\nc\nd\ne\nf\ng\nh\n").unwrap();
    });
    advance_main("shared.txt", "a\nb\nc\nd\ne\nf\ng\nH\n");
    let before = git(&s.repo, &["rev-parse", "HEAD"]);
    assert!(land(&overlap).to_string().contains("review_required"));
    assert_eq!(before, git(&s.repo, &["rev-parse", "HEAD"]));
}

#[test]
fn standalone_review_binds_to_immutable_base_hash() {
    let s = Scenario::new();
    // Dirty untracked file on the main worktree must not prevent or skew the immutable base hash.
    fs::write(s.repo.join("untracked-noise.txt"), "noise").unwrap();
    let rev = tool_json(&s.call(
        "ltg_dispatch",
        json!({
            "kind": "review",
            "title": "standalone audit",
            "objective": "audit baseline",
            "exclude_vendors": ["anthropic"]
        }),
    ));
    let id = rev["attempt_id"].as_str().unwrap();
    let hash = rev["review_hash"]
        .as_str()
        .expect("standalone review should return immutable base review_hash");
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(rev["route"]["underlying_vendor"], "anthropic");
    let task = rev["delegate_task_args"]["task"].as_str().unwrap();
    assert!(task.contains(&format!("--reviewed-hash {hash}")));

    // Wrong 64-char hash is rejected.
    let wrong = "0".repeat(64);
    assert!(!s.cli(
        &s.repo,
        &[
            "close",
            id,
            "--status",
            "done",
            "--summary",
            "looks good",
            "--verdict",
            "approve",
            "--reviewed-hash",
            &wrong,
        ],
    ));

    // Exact assigned immutable base hash is accepted and recorded.
    assert!(s.cli(
        &s.repo,
        &[
            "close",
            id,
            "--status",
            "done",
            "--summary",
            "looks good",
            "--verdict",
            "approve",
            "--reviewed-hash",
            hash,
        ],
    ));
    let record = tool_json(&s.call("ltg_status", json!({"attempt_id": id})));
    assert_eq!(record["proof"]["reviewed_hash"], hash);
    assert_eq!(record["proof"]["verdict"], "approve");
    assert_eq!(record["proof"]["findings"], "looks good");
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
    let land = tool_json(
        &mcp_round_trip(
            &home,
            &[
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ltg_settle","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"action":"land","confirmed_terminal":true,"attempt_id":a1,"source_branch":"wt/a1","source_worktree":wt1.to_string_lossy()}}}),
            ],
        )[0],
    );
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

#[cfg(windows)]
#[test]
fn e2e_registered_powershell_check_uses_non_verbatim_cwd() {
    let tmp = TempDir::new("ps-cwd");
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src").join("probe.txt"), "ok\n").unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    let init = mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ltg_init","arguments":{"cwd":repo_str,"goal":"Verify PowerShell cwd","rules":"1. Keep main green."}}})],
    );
    assert_eq!(tool_json(&init[0])["ok"], true);

    let mut toml = fs::read_to_string(repo.join("ltg.toml")).unwrap();
    toml.push_str(
        "\n[checks.fast]\ncmd = [\"powershell.exe\", \"-NoProfile\", \"-NonInteractive\", \"-Command\", \"$p = (Resolve-Path .\\\\src).Path; Write-Output $p; if ($p -like '*\\\\\\\\?\\\\*' -or $p -like 'Microsoft.PowerShell.Core*') { exit 1 }\"]\ntimeout_s = 30\n",
    );
    fs::write(repo.join("ltg.toml"), toml).unwrap();
    git(&repo, &["add", "ltg.toml", "src/probe.txt"]);
    git(&repo, &["commit", "-m", "chore: register powershell fast check"]);

    let trust_out = Command::new(bin())
        .args(["trust", "--cwd"])
        .arg(&repo)
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(trust_out.status.success(), "{}", String::from_utf8_lossy(&trust_out.stderr));

    // 1) CLI `ltg x --check fast` must pass with a regular drive-letter cwd.
    let cli_out = Command::new(bin())
        .args(["x", "--check", "fast", "--cwd"])
        .arg(&repo)
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(
        cli_out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&cli_out.stdout),
        String::from_utf8_lossy(&cli_out.stderr)
    );
    let cli_stdout = String::from_utf8_lossy(&cli_out.stdout);
    assert!(!cli_stdout.contains(r"\\?\"), "unexpected verbatim cwd in CLI output: {cli_stdout}");

    // 2) MCP `ltg_settle` land reverify must also pass with a regular drive-letter cwd.
    let disp = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ltg_dispatch","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"kind":"edit","title":"Test PS check on land","objective":"Verify land reverify cwd","check_id":"fast"}}})],
    )[0]);
    let aid = disp["attempt_id"].as_str().unwrap().to_string();
    let wt = tmp.path().join("wt-ps");
    git(&repo, &["worktree", "add", "-b", "wt/ps", wt.to_str().unwrap(), "HEAD"]);
    fs::write(wt.join("src").join("added.txt"), "hello\n").unwrap();
    git(&wt, &["add", "src/added.txt"]);
    git(&wt, &["commit", "-m", "feat: add src/added.txt"]);

    let close_out = Command::new(bin())
        .args(["close", &aid, "--cwd"])
        .arg(&wt)
        .args(["--status", "done", "--summary", "added src/added.txt"])
        .env("LTG_HOME", &home)
        .output()
        .unwrap();
    assert!(close_out.status.success(), "{}", String::from_utf8_lossy(&close_out.stderr));

    let land = tool_json(&mcp_round_trip(
        &home,
        &[json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ltg_settle","arguments":{"cwd":repo_str,"epoch":1,"generation":1,"action":"land","confirmed_terminal":true,"attempt_id":aid,"source_branch":"wt/ps","source_worktree":wt.to_string_lossy()}}})],
    )[0]);
    assert!(land["reverified_run_id"].as_i64().is_some(), "land failed: {land}");
    assert!(repo.join("src").join("added.txt").exists());
}

#[test]
fn settle_bind_missing_branch_is_invalid_arguments_not_harness_error() {
    let s = Scenario::new();
    let disp = tool_json(&s.call(
        "ltg_dispatch",
        json!({"kind":"edit","title":"bind guard","objective":"verify missing branch handling"}),
    ));
    let id = disp["attempt_id"].as_str().unwrap();
    let wt = s._tmp.path().join("worker-missing-branch");
    git(
        &s.repo,
        &["worktree", "add", "-b", "real-branch", wt.to_str().unwrap()],
    );

    let err = s.call(
        "ltg_settle",
        json!({
            "action": "bind",
            "attempt_id": id,
            "task_id": "task-1",
            "source_worktree": wt,
            "source_branch": "nonexistent-branch"
        }),
    );
    assert_eq!(err["result"]["isError"], true);
    let msg = err["result"]["content"][0]["text"].as_str().unwrap();
    assert!(msg.contains("invalid_arguments"), "unexpected error: {msg}");
    assert!(!msg.contains("git_error"), "must not emit git_error: {msg}");

    let doctor_out = Command::new(bin())
        .args(["doctor", "--json"])
        .env("LTG_HOME", &s.home)
        .output()
        .unwrap();
    assert!(doctor_out.status.success());
    let doc: Value = serde_json::from_slice(&doctor_out.stdout).unwrap();
    assert_eq!(
        doc["issues"].as_array().unwrap().len(),
        0,
        "missing branch bind must not record a harness_error: {doc}"
    );
}

#[test]
fn wake_malformed_capabilities_json_is_invalid_arguments_not_harness_error() {
    let s = Scenario::new();
    let err = s.call(
        "ltg_wake",
        json!({"host":"t3","capabilities_json":"{\"providers\":[]}}"}),
    );
    assert_eq!(err["result"]["isError"], true);
    let msg = err["result"]["content"][0]["text"].as_str().unwrap();
    assert!(msg.contains("invalid_arguments") && msg.contains("capabilities_json"), "unexpected error: {msg}");
    assert!(!msg.contains("json_error"), "must not emit json_error: {msg}");

    let doctor_out = Command::new(bin())
        .args(["doctor", "--json"])
        .env("LTG_HOME", &s.home)
        .output()
        .unwrap();
    assert!(doctor_out.status.success());
    let doc: Value = serde_json::from_slice(&doctor_out.stdout).unwrap();
    assert_eq!(
        doc["issues"].as_array().unwrap().len(),
        0,
        "malformed caller capabilities must not record a harness_error: {doc}"
    );
}

#[test]
fn quota_preference_steers_driver_and_workers_until_cleared() {
    let s = Scenario::new();
    let wake = |s: &Scenario| {
        tool_json(&s.call("ltg_wake", json!({"host":"t3","capabilities_json":{"providers":[
            {"providerInstanceId":"antigravity","models":["gemini-4-neon","gemini-helium"]},
            {"providerInstanceId":"codex","models":["gpt-6.2-sol"]},
            {"providerInstanceId":"claudeAgent","models":["claude-opus-5-6","claude-sonnet-5-6"]}
        ]}})))
    };
    let dispatch = |s: &Scenario, title: &str| {
        s.call("ltg_dispatch", json!({"kind":"edit","title":title,"objective":title,
            "scope":[format!("{title}.txt")]})).to_string()
    };
    assert_eq!(wake(&s)["driver"]["model"], "gemini-4-neon");
    assert!(dispatch(&s, "before").contains("gpt-6.2-sol"));

    assert!(!s.cli(&s.repo, &["quota", "prefer", "claude-weekly"]));
    assert!(!s.cli(&s.repo, &["quota", "prefer", "claude", "--until", "3d"]));
    assert!(!s.cli(&s.repo, &["quota", "prefer", "claude-weekly", "--until", "2020-01-01"]));
    assert!(s.cli(&s.repo, &["quota", "prefer", "claude-weekly", "--until", "2099-12-25"]));
    let woken = wake(&s);
    assert_eq!(woken["driver"]["model"], "claude-opus-5-6", "{woken}");
    assert!(woken.to_string().contains("PREFER claude-weekly until 2099-12-2"), "{woken}");
    assert!(dispatch(&s, "during").contains("claude-sonnet-5-6"));
    let status = tool_json(&s.call("ltg_status", json!({})));
    assert_eq!(status["quota_preferences"][0]["pool"], "claude-weekly");

    // A second pool joins the first, and each can end on its own.
    assert!(s.cli(&s.repo, &["quota", "prefer", "codex-weekly", "--until", "2099-12-26 15:00"]));
    let woken = wake(&s).to_string();
    assert!(woken.contains("PREFER claude-weekly until 2099-12-2"), "{woken}");
    assert!(woken.contains(", codex-weekly until 2099-12-2"), "{woken}");
    assert!(s.cli(&s.repo, &["quota", "prefer", "claude-weekly", "--clear"]));
    let status = tool_json(&s.call("ltg_status", json!({})));
    assert_eq!(status["quota_preferences"].as_array().unwrap().len(), 1);
    assert_eq!(status["quota_preferences"][0]["pool"], "codex-weekly");

    assert!(s.cli(&s.repo, &["quota", "prefer", "--clear"]));
    assert_eq!(wake(&s)["driver"]["model"], "gemini-4-neon");
}

#[test]
fn quota_exhausted_until_refresh_without_reset_blocks_route_and_clears_on_refresh() {
    let s = Scenario::new();
    let caps = json!({
        "providers": [
            {
                "providerInstanceId": "opencode",
                "models": ["google-ai-plan/gemini-4-neon", "google-ai-plan/gemini-3.5-flash-lite"]
            },
            {
                "providerInstanceId": "codex",
                "models": ["gpt-6.3-astra", "gpt-6.2-sol"]
            }
        ]
    });
    tool_json(&s.call("ltg_wake", json!({"host":"t3","capabilities_json":caps})));

    // Omitting reset_at without explicit status still fails with guidance.
    let missing_reset = s.call(
        "ltg_settle",
        json!({"action":"quota","pool":"google-ai-plan-monthly","remaining_pct":0}),
    );
    assert_eq!(missing_reset["result"]["isError"], true);
    assert!(
        missing_reset["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("exhausted")
    );

    // Non-zero remaining_pct with status="exhausted" is rejected.
    let nonzero = s.call(
        "ltg_settle",
        json!({"action":"quota","pool":"google-ai-plan-monthly","status":"exhausted","remaining_pct":50}),
    );
    assert_eq!(nonzero["result"]["isError"], true);

    // Explicit exhausted status without reset_at succeeds.
    let ok = tool_json(&s.call(
        "ltg_settle",
        json!({"action":"quota","pool":"google-ai-plan-monthly","status":"exhausted"}),
    ));
    assert_eq!(ok["ok"], true);

    // Status text shows explicit exhausted-until-refresh instead of unknown (reset).
    let st = tool_json(&s.call("ltg_status", json!({})));
    assert!(
        st["text"]
            .as_str()
            .unwrap()
            .contains("google-ai-plan-monthly exhausted (until refresh,"),
        "unexpected status text: {}",
        st["text"]
    );

    // Doctor does not report google-ai-plan-monthly as unknown or stale.
    let doctor_out = Command::new(bin())
        .args(["doctor", "--json"])
        .env("LTG_HOME", &s.home)
        .output()
        .unwrap();
    assert!(doctor_out.status.success());
    let doc: Value = serde_json::from_slice(&doctor_out.stdout).unwrap();
    let warnings = serde_json::to_string(&doc["repos"]).unwrap();
    assert!(
        !warnings.contains("google-ai-plan-monthly"),
        "explicitly exhausted pool should not warn as unknown/stale: {warnings}"
    );

    // Explicit route override to the exhausted pool is blocked.
    let blocked = s.call(
        "ltg_dispatch",
        json!({
            "kind": "edit",
            "title": "blocked route",
            "objective": "verify exhausted pool sheds route",
            "override_model": "google-ai-plan/gemini-4-neon",
            "override_provider": "opencode",
            "override_reason": "test exhaustion gate"
        }),
    );
    assert_eq!(blocked["result"]["isError"], true);
    assert!(
        blocked["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("quota_exhausted")
    );

    // CLI `ltg quota exhaust <pool>` also marks a pool exhausted without reset_at.
    assert!(s.cli(&s.repo, &["quota", "exhaust", "gemini-weekly"]));
    let st2 = tool_json(&s.call("ltg_status", json!({})));
    assert!(
        st2["text"]
            .as_str()
            .unwrap()
            .contains("gemini-weekly exhausted (until refresh,")
    );

    // Refreshing with a valid future reading clears the exhaustion block.
    let refreshed = tool_json(&s.call(
        "ltg_settle",
        json!({
            "action": "quota",
            "pool": "google-ai-plan-monthly",
            "remaining_pct": 85,
            "reset_at": "2030-01-01T00:00:00Z"
        }),
    ));
    assert_eq!(refreshed["ok"], true);
    let allowed = tool_json(&s.call(
        "ltg_dispatch",
        json!({
            "kind": "edit",
            "title": "restored route",
            "objective": "verify refreshed pool allows route",
            "override_model": "google-ai-plan/gemini-4-neon",
            "override_provider": "opencode",
            "override_reason": "test recovery after refresh"
        }),
    ));
    assert_eq!(allowed["route"]["model"], "google-ai-plan/gemini-4-neon");
}

#[test]
fn reminders_surface_on_wake_until_done_and_are_editable() {
    let s = Scenario::new();
    let added = tool_json(&s.call(
        "ltg_reminder",
        json!({"action":"add","id":"survey","name":"技術サーベイ","prompt":"Survey new papers; log them.",
            "every":"1d","kind":"read"}),
    ));
    assert_eq!(added["reminder"]["schedule"], json!({"every":"1d","utc_offset":"local"}));
    assert_eq!(added["reminder"]["due"], true);
    let weekly = tool_json(&s.call(
        "ltg_reminder",
        json!({"action":"add","name":"weekly review","prompt":"Review the roadmap.",
            "times":["09:00"],"weekdays":["mon","thu"],"utc_offset":"+09:00"}),
    ));
    assert_eq!(weekly["reminder"]["id"], "r0001");
    assert_eq!(weekly["reminder"]["due"], false);
    assert!(weekly["reminder"]["next_due_local"].as_str().unwrap().ends_with("09:00 +09:00"));
    assert_eq!(
        s.call("ltg_reminder", json!({"action":"add","id":"survey","name":"x","prompt":"y","every":"1h"}))["result"]["isError"],
        true
    );
    assert_eq!(
        s.call("ltg_reminder", json!({"action":"add","name":"x","prompt":"y","every":"1h","times":["09:00"]}))["result"]["isError"],
        true
    );

    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"driver"})));
    let due = wake["reminders_due"].as_array().unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0]["id"], "survey");
    assert_eq!(due[0]["prompt"], "Survey new papers; log them.");
    assert_eq!(due[0]["kind"], "read");
    assert!(wake["driver"]["reminders"].as_str().unwrap().contains("action=done"));
    let text = wake["wakeup_text"].as_str().unwrap();
    assert!(text.contains("REMINDERS  survey 技術サーベイ (due since"), "{text}");
    assert!(text.contains("REMINDERS_DUE 1"));

    let done = tool_json(&s.call("ltg_reminder", json!({"action":"done","id":"survey","note":"a0001"})));
    assert_eq!(done["reminder"]["due"], false);
    assert_eq!(done["reminder"]["done_count"], 1);
    assert_eq!(done["reminder"]["last_note"], "a0001");
    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"driver"})));
    assert!(wake.get("reminders_due").is_none());
    assert!(wake["wakeup_text"].as_str().unwrap().contains("REMINDERS  none"));

    // Editing the interval re-anchors on the last completion; snooze and next_due override it.
    let updated = tool_json(&s.call(
        "ltg_reminder",
        json!({"action":"update","id":"survey","every":"12h","prompt":"Survey and report breakthroughs."}),
    ));
    assert_eq!(updated["reminder"]["schedule"]["every"], "12h");
    assert_eq!(updated["reminder"]["prompt"], "Survey and report breakthroughs.");
    assert_eq!(updated["reminder"]["due"], false);
    let now_due = tool_json(&s.call("ltg_reminder", json!({"action":"update","id":"r0001","next_due_at":"now"})));
    assert_eq!(now_due["reminder"]["due"], true);
    assert_eq!(now_due["reminder"]["schedule"]["weekdays"], json!(["mon","thu"]));
    let snoozed = tool_json(&s.call("ltg_reminder", json!({"action":"snooze","id":"r0001","until":"2h"})));
    assert_eq!(snoozed["reminder"]["due"], false);
    let off = tool_json(&s.call("ltg_reminder", json!({"action":"update","id":"survey","enabled":false,"next_due_at":"now"})));
    assert_eq!(off["reminder"]["due"], false);
    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"driver"})));
    assert!(wake.get("reminders_due").is_none());

    // Changing the interval before the first completion keeps the pending first due time.
    let pending = tool_json(&s.call(
        "ltg_reminder",
        json!({"action":"add","id":"later","name":"later","prompt":"p","every":"12h","first_due_at":"6h"}),
    ));
    let first_due = pending["reminder"]["next_due_at"].clone();
    let longer = tool_json(&s.call("ltg_reminder", json!({"action":"update","id":"later","every":"24h"})));
    assert_eq!(longer["reminder"]["next_due_at"], first_due);
    assert_eq!(longer["reminder"]["schedule"]["every"], "1d");
    assert!(s.cli(&s.repo, &["reminder", "remove", "later"]));

    // One-shot reminders finish after done.
    let once = tool_json(&s.call(
        "ltg_reminder",
        json!({"action":"add","name":"check","prompt":"Check the soak.","at":"2020-01-01T00:00Z"}),
    ));
    assert_eq!(once["reminder"]["due"], true);
    let fin = tool_json(&s.call("ltg_reminder", json!({"action":"done","id":"r0002"})));
    assert!(fin["reminder"]["next_due_at"].is_null());

    let status = tool_json(&s.call("ltg_status", json!({})));
    assert_eq!(status["reminders"].as_array().unwrap().len(), 3);
    assert!(status["text"].as_str().unwrap().contains("REMINDERS   "));

    // CLI parity: add, list, remove.
    assert!(s.cli(&s.repo, &[
        "reminder", "add", "cli1", "--name", "monthly", "--prompt", "Audit costs.",
        "--times", "10:00", "--monthdays", "1,15", "--utc-offset", "+09:00",
    ]));
    let out = Command::new(bin())
        .args(["reminder", "list"])
        .current_dir(&s.repo)
        .env("LTG_HOME", &s.home)
        .env("LTG_DISABLE_WEBHOOK", "1")
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success());
    assert!(listing.contains("cli1 · monthly · day 1,15 10:00 (+09:00)"), "{listing}");
    assert!(listing.contains("off survey"), "{listing}");
    assert!(!s.cli(&s.repo, &["reminder", "add", "--name", "bad", "--prompt", "p", "--weekdays", "mon"]));
    for id in ["cli1", "survey", "r0001", "r0002"] {
        assert!(s.cli(&s.repo, &["reminder", "remove", id]), "{id}");
    }
    let list = tool_json(&s.call("ltg_reminder", json!({"action":"list"})));
    assert!(list["reminders"].as_array().unwrap().is_empty());
}

#[test]
fn owner_requests_reach_the_owner_and_their_answers_reach_the_driver() {
    let s = Scenario::new();
    let hint = tool_json(&s.call("ltg_settle", json!({"action":"frontier","text":"NEXT wait. Human-only: funding"})));
    assert!(hint["owner_requests"].as_str().unwrap().contains("ltg_ask"));

    let request = json!({"action":"add","thread_id":"driver","title":"予算の配分","question":"推奨案どおりにしますか",
        "detail":"口座A 200円","blocks":"12/24の切り替え","due":"2099-12-24",
        "choices":[{"label":"承認","recommended":true},{"label":"金額を変える","total":300,"fields":[
            {"name":"口座A","type":"number","unit":"円","default":200},{"name":"口座B","type":"number","unit":"円"}]},"見送る"]});
    let added = tool_json(&s.call("ltg_ask", request.clone()));
    assert_eq!(added["asks"][0]["id"], "q0001");
    assert!(added["notify"].is_null() && added["next"].as_str().unwrap().contains("No owner inbox"));
    assert!(s.call("ltg_ask", request).to_string().contains("already_exists"));
    assert_eq!(s.call("ltg_ask", json!({"action":"add","title":"x","question":"y"}))["result"]["isError"], true);

    let bound = tool_json(&s.call("ltg_ask", json!({"action":"bind","thread_id":"mcp:inbox","lang":"ja","label":"alpha"})));
    assert_eq!(bound["thread_title"], "🔴 要対応1件（12/24まで）｜alpha");
    let second = tool_json(&s.call("ltg_ask", json!({"action":"add","thread_id":"driver","title":"本体1の起動","question":"本体1のスリープを解除してください",
        "impact":"all","choices":["済んだ",{"label":"後でやる","keeps_open":true}]})));
    assert_eq!(second["notify"]["threadId"], "mcp:inbox");

    let shown = tool_json(&s.call("ltg_inbox", json!({"thread_id":"mcp:inbox"})));
    assert_eq!(shown["open"].as_array().unwrap().len(), 2);
    assert_eq!(shown["open"][0]["id"], "q0001");
    assert_eq!(shown["thread_title"], "🔴 要対応2件（12/24まで・停止中）｜alpha");
    assert!(shown["message"].as_str().unwrap().contains("承認（推奨）／金額を変える／見送る"));
    assert!(second["notify"]["message"].as_str().unwrap().contains("thread_id=mcp:inbox"));
    assert!(shown["next"].as_str().unwrap().contains("thread_id=mcp:inbox"));
    let wrong = tool_json(&s.call("ltg_inbox", json!({"thread_id":"sender"})));
    assert!(wrong["next"].as_str().unwrap().contains("not the thread_id you passed"));

    // The inbox thread never becomes a driver.
    let epoch = tool_json(&s.call("ltg_status", json!({})))["epoch"].clone();
    let refused = tool_json(&s.call("ltg_wake", json!({"thread_id":"mcp:inbox"})));
    assert_eq!(refused["owner_inbox"], true);
    assert_eq!(tool_json(&s.call("ltg_status", json!({})))["epoch"], epoch);

    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"driver"})));
    assert!(wake["wakeup_text"].as_str().unwrap().contains("ASKS       q0001 予算の配分 · due 12/24"));
    assert!(wake["wakeup_text"].as_str().unwrap().contains("ASKS_OPEN 2"));
    assert!(wake["asks"]["notify"].is_null());

    // A free-form reply needs the relay's reading of it; an altered or outdated form message is refused.
    let reply = |text: &str, answers: Value| s.call("ltg_ask", json!({"action":"answer","thread_id":"mcp:inbox","text":text,"answers":answers}));
    assert!(reply("2は後で", Value::Null).to_string().contains("ask them instead of guessing"));
    let later = tool_json(&reply("2は後で", json!([{"id":"q0002","choice":"後でやる"}])));
    assert_eq!((&later["recorded"][0]["status"], &later["open"]), (&json!("open"), &json!(2)));
    assert_eq!(later["recorded"][0]["reply"]["kind"], "later");
    assert_eq!(later["deliver"]["threadId"], "driver");
    let form = "回答（ltg）\n[q0001/1] 予算の配分：金額を変える\n  口座A：250円\n  口座B：50円\n  補足：来週見直す";
    let signed = |text: &str| format!("{text}\n確認番号 {}", form_code(text));
    assert!(reply(&signed(form).replace("250", "240"), Value::Null).to_string().contains("altered_text"));
    let stale = tool_json(&reply(&signed(&form.replace("/1]", "/7]")), Value::Null));
    assert!(stale["rejected"][0]["reason"].as_str().unwrap().contains("changed after"));
    let done = tool_json(&reply(&signed(form), Value::Null));
    assert_eq!(done["recorded"][0]["status"], "answered");
    assert_eq!(done["recorded"][0]["reply"]["values"], json!({"口座A":"250","口座B":"50"}));
    assert_eq!(done["recorded"][0]["reply"]["verified"], false);
    assert_eq!(done["thread_title"], "🔴 要対応1件（停止中）｜alpha");

    let wake = tool_json(&s.call("ltg_wake", json!({"thread_id":"driver"})));
    assert!(wake["wakeup_text"].as_str().unwrap().contains("OWNER_ANSWERED 2"));
    let answers = wake["asks"]["answers"].as_array().unwrap();
    let first = answers.iter().find(|a| a["id"] == "q0001").unwrap();
    assert_eq!(first["reply"]["note"], "来週見直す");
    assert!(first["reply"]["text"].as_str().unwrap().contains("口座B：50円"));
    let acked = tool_json(&s.call("ltg_ask", json!({"action":"ack","ids":["q0001","q0002"],"note":"applied"})));
    assert_eq!((&acked["asks"][0]["status"], &acked["asks"][1]["status"]), (&json!("done"), &json!("open")));

    let gone = tool_json(&s.call("ltg_ask", json!({"action":"withdraw","id":"q0002","note":"woke up by itself"})));
    assert_eq!(gone["notify"]["threadId"], "mcp:inbox");
    let empty = tool_json(&s.call("ltg_inbox", json!({"thread_id":"mcp:inbox"})));
    assert_eq!(empty["thread_title"], "🟢 対応なし｜alpha");
    assert_eq!(empty["recent"][0]["id"], "q0001");
    assert!(tool_json(&s.call("ltg_wake", json!({"thread_id":"driver"})))["asks"].is_null());
    assert!(s.cli(&s.repo, &["ask", "list", "--all"]));
}

/// The check code `src/asks.html` appends to a form message.
fn form_code(text: &str) -> String {
    let units = text.encode_utf16().filter(|u| !char::from_u32(*u as u32).is_some_and(char::is_whitespace));
    format!("{:08x}", units.fold(0x811c_9dc5_u32, |h, u| (h ^ u as u32).wrapping_mul(0x0100_0193)))
}

#[test]
fn owner_answers_need_a_human_message_newer_than_the_request() {
    let s = Scenario::new();
    let db = rusqlite::Connection::open(s.home.join("no-statev2.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE orchestration_v2_projection_messages(thread_id,message_id,role,created_at,payload_json);").unwrap();
    let write = |id: &str, at: &str, by: &str| {
        db.execute("INSERT INTO orchestration_v2_projection_messages VALUES('inbox',?1,'user',?2,json_object('createdBy',?3))", [id, at, by]).unwrap();
    };
    tool_json(&s.call("ltg_ask", json!({"action":"bind","thread_id":"inbox"})));
    tool_json(&s.call("ltg_ask", json!({"action":"add","title":"Colab","question":"Run both?","choices":["Yes","No"]})));
    // The relay passes the sender's thread id by mistake; the owner's message in the inbox still counts.
    let reply = || s.call("ltg_ask", json!({"action":"answer","thread_id":"sender","text":"yes","answers":[{"id":"q0001","choice":"Yes"}]}));
    write("relay", "2099-01-01T00:00:00.000Z", "agent");
    assert!(reply().to_string().contains("no_owner_message"));
    write("before", "2020-01-01T00:00:00.000Z", "user");
    assert!(tool_json(&reply())["rejected"][0]["reason"].as_str().unwrap().contains("has not written since"));
    write("after", "2098-01-01T00:00:00.000Z", "user");
    let ok = tool_json(&reply());
    assert_eq!(ok["recorded"][0]["reply"]["message_id"], "after");
    assert_eq!(ok["recorded"][0]["reply"]["verified"], true);
    assert_eq!(ok["recorded"][0]["reply"]["thread_id"], "inbox");
    assert_eq!(ok["thread_title"].as_str().unwrap().split(" | ").next(), Some("🟢 Nothing needed"));
    assert_eq!(ok["message"], "Your answers are recorded and passed on. Nothing else needs you.");
    // Relaying the same message twice records it once.
    assert_eq!(tool_json(&reply())["recorded"][0]["status"], "answered");
    let all = tool_json(&s.call("ltg_ask", json!({"action":"list","include_closed":true})));
    assert_eq!(all["asks"][0]["last_reply"]["message_id"], "after");
}

#[test]
fn owner_form_is_served_as_an_mcp_app() {
    let tmp = TempDir::new("app");
    let ask = |id: u64, method: &str, params: Value| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let out = mcp_round_trip(tmp.path(), &[
        ask(1, "initialize", json!({"protocolVersion":"2025-06-18"})),
        ask(2, "tools/list", json!({})),
        ask(3, "resources/list", json!({})),
        ask(4, "resources/read", json!({"uri":"ui://ltg/asks"})),
        ask(5, "resources/read", json!({"uri":"ui://ltg/other"})),
    ]);
    assert!(out[0]["result"]["capabilities"]["resources"].is_object());
    let tools = out[1]["result"]["tools"].as_array().unwrap();
    let with_ui: Vec<_> = tools.iter().filter(|t| t["_meta"]["ui"]["resourceUri"].is_string()).collect();
    assert_eq!(with_ui.len(), 1);
    assert_eq!((&with_ui[0]["name"], &with_ui[0]["annotations"]["readOnlyHint"]), (&json!("ltg_inbox"), &json!(true)));
    let uri = &with_ui[0]["_meta"]["ui"]["resourceUri"];
    assert_eq!(&out[2]["result"]["resources"][0]["uri"], uri);
    let page = &out[3]["result"]["contents"][0];
    assert_eq!((&page["uri"], &page["mimeType"]), (uri, &json!("text/html;profile=mcp-app")));
    assert!(!page["text"].as_str().unwrap().contains("innerHTML"));
    assert_eq!(out[4]["error"]["code"], -32002);
}

#[test]
fn frontier_cap_reality_probe_and_unreviewed_override_work() {
    let s = Scenario::new();
    s.check("['git','status','--short']");
    let too_long = "x".repeat(3001);
    assert!(
        s.call("ltg_settle", json!({"action":"frontier","text":too_long}))
            .to_string()
            .contains("frontier_too_long")
    );
    let ok_frontier = tool_json(&s.call(
        "ltg_settle",
        json!({"action":"frontier","text":"NEXT ship minimal prototype"}),
    ));
    assert_eq!(ok_frontier["ok"], true);

    // Configure an optional [reality] probe in ltg.toml, commit, and trust.
    let toml_path = s.repo.join("ltg.toml");
    let mut cfg = fs::read_to_string(&toml_path).unwrap();
    cfg.push_str("\n[reality]\ncmd = [\"python\", \"-c\", \"print('real_score=0.42')\"]\ntimeout_s = 10\n");
    fs::write(&toml_path, cfg).unwrap();
    git(&s.repo, &["add", "ltg.toml"]);
    git(&s.repo, &["commit", "-m", "add reality probe"]);
    assert!(s.cli(&s.repo, &["trust"]));

    let w = tool_json(&s.call("ltg_wake", json!({})));
    assert_eq!(w["reality"], "real_score=0.42");
    assert!(w["wakeup_text"].as_str().unwrap().contains("REALITY    real_score=0.42"));
    assert!(w["wakeup_text"].as_str().unwrap().contains("PROGRESS   "));

    // allow_unreviewed=true bypasses require_review deadlock cleanly.
    let parent = tool_json(&s.call(
        "ltg_dispatch",
        json!({"kind":"edit","title":"unlock","objective":"test override","require_review":true}),
    ));
    let id = parent["attempt_id"].as_str().unwrap();
    let wt = s._tmp.path().join("worker_override");
    git(&s.repo, &["worktree", "add", "-b", "override_br", wt.to_str().unwrap()]);
    tool_json(&s.call(
        "ltg_settle",
        json!({"action":"bind","attempt_id":id,"task_id":"t_ov","session_id":"s_ov","source_worktree":wt,"source_branch":"override_br"}),
    ));
    fs::write(wt.join("ok.txt"), "hello").unwrap();
    git(&wt, &["add", "ok.txt"]);
    git(&wt, &["commit", "-m", "worker change"]);
    assert!(s.cli(&wt, &["close", id, "--status", "done", "--summary", "done"]));
    assert!(
        s.call("ltg_settle", json!({"action":"land","attempt_id":id}))
            .to_string()
            .contains("review_required")
    );
    let landed = tool_json(&s.call(
        "ltg_settle",
        json!({"action":"land","attempt_id":id,"allow_unreviewed":true}),
    ));
    assert_eq!(landed["verify_class"], "verified_self_test");
    assert_eq!(landed["unreviewed_override"], true);
}

#[test]
fn strategy_bridge_and_native_wake_share_one_driver_and_reservation() {
    let s = Scenario::new();
    let home = fs::read_dir(s.home.join("repos")).unwrap().next().unwrap().unwrap().path();
    fs::write(home.join("driver-guard.json"), json!({
        "root":s.repo,"project":"test","thread":"main","human":"test","hold":false
    }).to_string()).unwrap();
    for _ in 0..2 {
        assert!(s.cli(&s.repo, &["strategy", "bridge"]));
    }
    let other = tool_json(&s.call("ltg_wake", json!({"thread_id":"other"})));
    assert_eq!(other["strategy"]["scope"], "other_thread");
    assert!(!s.cli(&s.repo, &["strategy","check","--thread","other"]));
    let main = tool_json(&s.call("ltg_wake",json!({"thread_id":"main","host":"t3",
        "capabilities_json":{"providers":[
            {"providerInstanceId":"antigravity","models":["gemini-4-carbon","gemini-4-neon"]},
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-fable-5-2"]}
        ]}})));
    assert!(main["strategy"]["checks"].is_object());
    assert!(main["reminders_due"].is_null());
    let cli = |args:&[&str]| {
        let out = Command::new(bin()).args(args).current_dir(&s.repo)
            .env("LTG_HOME",&s.home).env("LTG_T3_STATE_DB",s.home.join("absent.sqlite"))
            .env("LTG_DISABLE_WEBHOOK","1").output().unwrap();
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let result=cli(&["strategy","event","--thread","main","--kind","major","--ref","decision1"]);
    let mut req=result["dispatch"][0].clone();
    assert_eq!(req["override_model"],"gemini-4-carbon");
    assert_eq!(req["override_effort"],"high");
    req["title"]=json!("Strategy");
    req["objective"]=json!("Evaluate track T1 before stopping");
    let a=tool_json(&s.call("ltg_dispatch",req.clone()));
    assert_eq!(a["route"]["model"],"gemini-4-carbon");
    assert!(a["delegate_task_args"]["task"].as_str().unwrap().contains("Read-only pre-decision strategy review"));
    assert_eq!(s.call("ltg_dispatch",req)["result"]["isError"],true);
    assert!(cli(&["strategy","check","--thread","main"])["dispatch"].is_null());
    let id=a["attempt_id"].as_str().unwrap();
    assert!(s.cli(&s.repo,&["close",id,"--status","done","--summary","One finding"]));
    cli(&["strategy","outcome","--thread","main","--ref",id,"--kind","useful,changed","--wait-seconds","17"]);

    let stuck=cli(&["strategy","event","--thread","main","--kind","stuck","--ref","stall1"]);
    assert_eq!(stuck["dispatch"][0]["override_model"],"gpt-6.3-astra");
    assert_eq!(stuck["dispatch"][0]["override_effort"],"xhigh");

    let replan=cli(&["strategy","event","--thread","main","--kind","pivot","--ref","piv1"]);
    assert_eq!(replan["dispatch"].as_array().unwrap().len(),3);

    let status=tool_json(&s.call("ltg_status",json!({})));
    assert_eq!(status["strategy"]["weekly"]["outcomes"]["changed"],1);
    assert_eq!(status["strategy"]["weekly"]["reported_driver_wait_seconds"],17);
    assert_eq!(status["strategy"]["bridge"],true);
    assert_eq!(status["epoch"],main["epoch"]);
}

#[test]
fn wake_reads_the_model_list_t3_recorded_instead_of_the_drivers_copy() {
    let s = Scenario::new();
    let list = |codex: &str| json!({"providers":[{"providerInstanceId":"codex","omittedModels":5,"models":[{"id":"gpt-6.3-astra"},{"id":codex}]}]});
    // What a Gemini driver did on 2026-12-22: T3 answered gpt-6-luna, the wake said gpt-6.1-luna.
    let typo = json!({"host":"t3","thread_id":"driver","capabilities_json":list("gpt-6.1-luna")});
    let db = rusqlite::Connection::open(s.home.join("no-statev2.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE orchestration_v2_projection_turn_items(turn_item_id TEXT,thread_id TEXT,ordinal INTEGER,type TEXT,status TEXT,updated_at TEXT,payload_json TEXT);").unwrap();
    let answer = |age: &str| {
        db.execute("DELETE FROM orchestration_v2_projection_turn_items", []).unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES('i','driver',1,'dynamic_tool','completed',strftime('%Y-%m-%dT%H:%M:%SZ','now',?1),?2)",
            rusqlite::params![age, json!({"toolName":"t3-code.orchestrator_capabilities","input":{},"output":list("gpt-6-luna").to_string()}).to_string()],
        ).unwrap();
    };
    answer("-20 seconds");
    let woke = tool_json(&s.call("ltg_wake", typo.clone()));
    assert_eq!(woke["new_models"], json!([]), "{woke}");
    assert_eq!(woke["refresh_capabilities"], false, "{woke}");
    let issues = fs::read_to_string(s.home.join("logs").join("harness_issues.jsonl")).unwrap_or_default();
    assert!(!issues.contains("gpt-6.1-luna"), "{issues}");
    // The driver no longer has to pass the list at all, and malformed copies do not matter.
    tool_json(&s.call("ltg_wake", json!({"host":"t3","thread_id":"driver","capabilities_json":"{"})));
    // Once T3's record has expired, a copy is accepted so that a refresh can complete.
    answer("-40 minutes");
    let woke = tool_json(&s.call("ltg_wake", typo));
    assert_eq!(woke["new_models"], json!(["codex/gpt-6.1-luna"]), "{woke}");
}

#[test]
fn antigravity_command_tasks_state_the_post_turn_kill_limit() {
    let s = Scenario::new();
    let caps = json!({"providers":[
        {"providerInstanceId":"antigravity","models":["gemini-helium"]},
        {"providerInstanceId":"codex","models":["gpt-6.2-sol"]}
    ]});
    tool_json(&s.call("ltg_wake", json!({"host":"t3","capabilities_json":caps})));
    let dispatch = |kind: &str, provider: &str, model: &str| {
        let d = tool_json(&s.call("ltg_dispatch", json!({
            "host":"t3","kind":kind,"title":format!("{kind} {provider}"),"objective":"train 40 iterations","isolation":"shared",
            "isolation_reason":"fixture","scope_paths":["src"],"override_provider":provider,"override_model":model,"override_reason":"fixture"
        })));
        assert_eq!(d["route"]["provider_instance"], provider, "{d}");
        let task = d["delegate_task_args"]["task"].as_str().unwrap().to_owned();
        assert!(fs::read_to_string(d["brief_path"].as_str().unwrap()).unwrap().starts_with(&task));
        task
    };
    for kind in ["run", "experiment", "edit"] {
        let task = dispatch(kind, "antigravity", "gemini-helium");
        assert!(task.contains("30 minutes after your turn ends"), "{task}");
        assert!(!dispatch(kind, "codex", "gpt-6.2-sol").contains("after your turn ends"));
    }
    assert!(!dispatch("read", "antigravity", "gemini-helium").contains("after your turn ends"));
}
