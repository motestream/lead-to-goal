use super::*;

fn research_fixture(rollout: &str, transport: &str) -> Scenario {
    let s = Scenario::new();
    let config = s.repo.join("ltg.toml");
    let original = fs::read_to_string(&config).unwrap();
    let profile = format!(
        r#"
[checks.fast]
cmd=['git','status']
[checks.dev]
cmd=['git','show','HEAD:score.txt']
[checks.fresh]
cmd=['git','cat-file','blob','HEAD:score.txt']
is_holdout=true
[research]
rollout='{rollout}'
[research.objectives.fixture]
task="Reduce fixture cost"
transport="{transport}"
stubs={{"score.txt"="interface"}}
benchmark="dev"
confirm="fresh"
metric="cost"
direction="min"
min_delta=2
goal=80
barrier="compare alternative approaches under the same deadline"
hypotheses=["layout","fusion"]
[research.objectives.fixture.budget]
id="trial"
max_width=2
max_legs=8
max_tokens=50000
leg_tokens=2000
review_tokens=1000
max_mcu=0
check_mcu=0
max_wall_s=3600
leg_timeout_s=1200
"#
    );
    fs::write(
        config,
        original.replace(
            "frozen_check_globs = [\"ltg.toml\"]",
            "frozen_check_globs = [\"ltg.toml\", \"judge/**\"]",
        ) + &profile,
    )
    .unwrap();
    fs::write(s.repo.join("score.txt"), "LTG_METRIC cost=100\n").unwrap();
    git(&s.repo, &["add", "ltg.toml", "score.txt"]);
    git(&s.repo, &["commit", "-m", "fixture"]);
    assert!(s.cli(&s.repo, &["trust"]));
    assert!(s.cli(&s.repo, &["x", "--check", "dev"]));
    s
}
fn research(s: &Scenario, rid: &str, seq: u64, action: &str, extra: Value) -> Value {
    let mut a = json!({"epoch":1,"generation":1,"expected_seq":seq,"relay_id":rid,"objective_id":"fixture",
        "idempotency_key":format!("request-{seq}"),"action":action});
    a.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    s.call("ltg_relay", a)
}
fn candidate(s: &Scenario, aid: &str, cost: i32, normal: bool) -> PathBuf {
    let wt = s._tmp.path().join(aid);
    git(
        &s.repo,
        &["worktree", "add", "-b", aid, wt.to_str().unwrap()],
    );
    tool_json(&s.call("ltg_settle",json!({"action":"bind","attempt_id":aid,"task_id":format!("job-{aid}"),"source_worktree":wt,"source_branch":aid})));
    fs::write(wt.join("score.txt"), format!("LTG_METRIC cost={cost}\n")).unwrap();
    git(&wt, &["commit", "-am", "fixture update"]);
    if normal {
        assert!(s.cli(&wt, &["x", "--attempt", aid, "--check", "dev"]));
    }
    assert!(s.cli(
        &wt,
        &[
            "close",
            aid,
            "--status",
            "done",
            "--summary",
            "implementation done"
        ]
    ));
    wt
}

#[test]
fn research_defaults_shadow_and_cli() {
    let s = Scenario::new();
    assert!(
        tool_json(&s.call("ltg_status", json!({})))
            .get("research")
            .is_none()
    );
    assert_eq!(
        tool_json(&research(&s, "x", 0, "decide", json!({})))["reason"],
        "off"
    );
    let s = research_fixture("shadow_baton", "disabled");
    let view = tool_json(&research(
        &s,
        "demo",
        0,
        "create",
        json!({"requested_mode":"relay"}),
    ));
    assert_eq!(view["suggested_mode"], "relay", "{view}");
    assert_eq!(view["research_mode"], "normal");
    assert_eq!(view["admitted"], false);
    assert!(s.cli(
        &s.repo,
        &[
            "relay",
            "decide",
            "--objective",
            "fixture",
            "--mode",
            "relay"
        ]
    ));
    assert!(!s.cli(&s.repo, &["relay", "status", "--relay", "demo"]));
    assert_eq!(
        tool_json(&s.call("ltg_status", json!({})))["research"]["rollout"],
        "shadow_baton"
    );
}

#[test]
fn research_plateau_handoff_confirm_review_and_land() {
    let s = research_fixture("serial_v1", "context_only");
    for cost in [101, 99] {
        let a=tool_json(&s.call("ltg_dispatch",json!({"kind":"edit","lineage_id":"fixture","title":format!("normal {cost}"),"objective":"measure","check_id":"dev"})));
        candidate(&s, a["attempt_id"].as_str().unwrap(), cost, true);
    }
    let step = |seq, action, extra| research(&s, "trial", seq, action, extra);
    let view = tool_json(&step(0, "create", json!({})));
    assert_eq!(view["decision"]["flat"], 2, "{view}");
    assert_eq!(
        view["decision"]["strategies"],
        json!(["alternative_principle", "from_scratch"])
    );
    let baton = tool_json(&step(1, "audit_baton", json!({})));
    assert_eq!(baton["packet"]["files"]["score.txt"], "interface");
    let a = tool_json(&step(1, "dispatch_leg", json!({})));
    let aid = a["attempt_id"].as_str().unwrap();
    let brief = fs::read_to_string(a["brief_path"].as_str().unwrap()).unwrap();
    assert!(!brief.contains("Cards:") && !brief.contains("Bet:") && !brief.contains("Base:"));
    let replay = tool_json(&step(1, "dispatch_leg", json!({})));
    assert_eq!(replay["attempt_id"], aid);
    assert!(replay.get("delegate_task_args").is_none());
    assert!(
        step(1, "select", json!({}))
            .to_string()
            .contains("idempotency key conflict")
    );
    assert!(
        step(2, "dispatch_leg", json!({}))
            .to_string()
            .contains("finish current")
    );
    let wt = candidate(&s, aid, 96, false);
    let land = || {
        s.call("ltg_settle",json!({"action":"land","attempt_id":aid,"confirmed_terminal":true,"allow_unreviewed":true}))
    };
    assert!(land().to_string().contains("no current promotion"));
    tool_json(&step(2, "evaluate_leg", json!({"attempt_id":aid})));
    assert!(s.cli(&wt, &["x", "--check", "fresh"]));
    let select = |seq| step(seq, "select", json!({}));
    assert_eq!(tool_json(&select(3))["campaign"]["status"], "confirming");
    assert_eq!(tool_json(&select(4))["campaign"]["status"], "reviewing");
    let evidence = tool_json(&step(5, "status", json!({})));
    assert_eq!(evidence["evidence"]["confirmation"][0]["value"], 100.0);
    assert_eq!(evidence["evidence"]["confirmation"][1]["value"], 96.0);
    assert!(select(5).to_string().contains("approvals"));
    let review=tool_json(&s.call("ltg_dispatch",json!({"kind":"review","parent_attempt_id":aid,"title":"review","objective":"review independent evidence"})));
    assert!(s.cli(
        &s.repo,
        &[
            "close",
            review["attempt_id"].as_str().unwrap(),
            "--status",
            "done",
            "--summary",
            "pass",
            "--verdict",
            "approve",
            "--reviewed-hash",
            review["review_hash"].as_str().unwrap()
        ]
    ));
    let promoted = tool_json(&select(5));
    assert_eq!(promoted["campaign"]["status"], "improved");
    assert_eq!(promoted["campaign"]["research_mode"], "normal");
    assert_eq!(tool_json(&land())["verify_class"], "verified_independent");
    assert_eq!(
        git(&s.repo, &["show", "HEAD:score.txt"]),
        "LTG_METRIC cost=96"
    );
}

fn swarm_with_serial_evidence() -> Scenario {
    let s = research_fixture("parallel_experimental", "isolated_broker");
    let serial = |seq, action, extra| tool_json(&research(&s, "serial", seq, action, extra));
    assert_eq!(
        serial(0, "decide", json!({"requested_mode":"swarm"}))["admitted"],
        false
    );
    serial(0, "create", json!({"requested_mode":"relay"}));
    for i in 0..4 {
        let a = serial(1 + i * 3, "dispatch_leg", json!({}));
        assert!(a["broker_request"].is_object() && a.get("delegate_task_args").is_none());
        let aid = a["attempt_id"].as_str().unwrap();
        if i == 3 {
            assert!(
                !a["broker_request"]["packet_task"]
                    .as_str()
                    .unwrap()
                    .contains("baseline")
            );
        }
        candidate(&s, aid, 102 + i as i32, false);
        serial(2 + i * 3, "evaluate_leg", json!({"attempt_id":aid}));
        let v = serial(3 + i * 3, "select", json!({}));
        if i == 3 {
            assert_eq!(v["campaign"]["status"], "stalled");
        }
    }
    s
}

#[test]
fn research_swarm_waits_for_whole_round_and_blocks_out_of_scope_edits() {
    let s = swarm_with_serial_evidence();
    let swarm = |seq, action, extra| research(&s, "swarm", seq, action, extra);
    let x = tool_json(&swarm(0, "create", json!({})));
    assert_eq!(x["campaign"]["research_mode"], "swarm", "{x}");
    let a = tool_json(&swarm(1, "dispatch_leg", json!({})));
    let b = tool_json(&swarm(2, "dispatch_leg", json!({})));
    let first = a["attempt_id"].as_str().unwrap();
    let second = b["attempt_id"].as_str().unwrap();
    candidate(&s, second, 95, false);
    tool_json(&swarm(3, "evaluate_leg", json!({"attempt_id":second})));
    assert!(
        swarm(4, "select", json!({}))
            .to_string()
            .contains("finish all")
    );
    let wt = candidate(&s, first, 90, false);
    fs::write(wt.join("out-of-scope.txt"), "not allowed").unwrap();
    git(&wt, &["add", "out-of-scope.txt"]);
    git(&wt, &["commit", "--amend", "--no-edit"]);
    assert!(s.cli(
        &wt,
        &["close", first, "--status", "done", "--summary", "updated"]
    ));
    let v = tool_json(&swarm(4, "evaluate_leg", json!({"attempt_id":first})));
    assert_eq!(v["campaign"]["status"], "aborted");
    assert_eq!(tool_json(&swarm(0, "decide", json!({})))["admitted"], false);
}

#[test]
fn research_swarm_selects_on_dev_and_rollback_fences_landing() {
    let s = swarm_with_serial_evidence();
    let before = git(&s.repo, &["rev-parse", "HEAD"]);
    let swarm = |seq, action, extra| tool_json(&research(&s, "round", seq, action, extra));
    swarm(0, "create", json!({}));
    let a = swarm(1, "dispatch_leg", json!({}));
    let b = swarm(2, "dispatch_leg", json!({}));
    let first = a["attempt_id"].as_str().unwrap();
    let second = b["attempt_id"].as_str().unwrap();
    candidate(&s, second, 92, false);
    swarm(3, "evaluate_leg", json!({"attempt_id":second}));
    candidate(&s, first, 88, false);
    swarm(4, "evaluate_leg", json!({"attempt_id":first}));
    assert_eq!(swarm(5, "select", json!({}))["campaign"]["nominee"], first);
    swarm(6, "select", json!({}));
    let review = tool_json(&s.call(
        "ltg_dispatch",
        json!({"kind":"review","parent_attempt_id":first,"title":"review","objective":"confirm"}),
    ));
    assert!(s.cli(
        &s.repo,
        &[
            "close",
            review["attempt_id"].as_str().unwrap(),
            "--status",
            "done",
            "--summary",
            "pass",
            "--verdict",
            "approve",
            "--reviewed-hash",
            review["review_hash"].as_str().unwrap()
        ]
    ));
    assert_eq!(
        swarm(7, "select", json!({}))["campaign"]["status"],
        "improved"
    );
    let state = swarm(8, "status", json!({}));
    assert_eq!(state["checks"].as_array().unwrap().len(), 4);
    assert_eq!(
        swarm(8, "rollback", json!({"reason":"withdraw before landing"}))["campaign"]["status"],
        "rolled_back"
    );
    for aid in [first, second] {
        let result=s.call("ltg_settle",json!({"action":"land","attempt_id":aid,"confirmed_terminal":true,"allow_unreviewed":true}));
        assert!(result.to_string().contains("no current promotion"));
    }
    assert_eq!(git(&s.repo, &["rev-parse", "HEAD"]), before);
}

#[test]
fn research_interrupted_check_is_not_relaunched() {
    let s = research_fixture("serial_v1", "context_only");
    let req = |seq, action, extra| tool_json(&research(&s, "interrupted", seq, action, extra));
    req(0, "create", json!({"requested_mode":"relay"}));
    let a = req(1, "dispatch_leg", json!({}));
    let aid = a["attempt_id"].as_str().unwrap();
    let wt = candidate(&s, aid, 89, false);
    let oid = git(&wt, &["rev-parse", "HEAD"]);
    let state = fs::read_dir(s.home.join("repos"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("state.db");
    let c = rusqlite::Connection::open(state).unwrap();
    c.execute("INSERT INTO research_checks(campaign,attempt_id,stage,oid) VALUES('interrupted',?1,'dev',?2)",
        rusqlite::params![aid,oid]).unwrap();
    let v = req(2, "evaluate_leg", json!({"attempt_id":aid}));
    assert_eq!(v["campaign"]["status"], "paused");
    assert!(
        v["campaign"]["reason"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    assert!(req(3, "status", json!({}))["checks"][0]["run_id"].is_null());
    assert_eq!(
        req(3, "abort", json!({"reason":"reconciled"}))["campaign"]["status"],
        "aborted"
    );
}

#[test]
fn research_fences_stale_requests_and_late_workers() {
    let s = research_fixture("serial_v1", "context_only");
    let req = |seq, action, extra| research(&s, "stop", seq, action, extra);
    tool_json(&req(0, "create", json!({"requested_mode":"relay"})));
    let a = tool_json(&req(1, "dispatch_leg", json!({})));
    assert!(
        req(
            1,
            "abort",
            json!({"idempotency_key":"other","reason":"stale"})
        )
        .to_string()
        .contains("stale campaign")
    );
    assert_eq!(
        tool_json(&req(2, "abort", json!({"reason":"cancelled"})))["campaign"]["status"],
        "aborted"
    );
    let aid = a["attempt_id"].as_str().unwrap();
    candidate(&s, aid, 85, false);
    assert!(
        req(3, "evaluate_leg", json!({"attempt_id":aid}))
            .to_string()
            .contains("stopped")
    );
    assert_eq!(tool_json(&req(3, "status", json!({})))["checks"], json!([]));
}
