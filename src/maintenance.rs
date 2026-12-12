//! Explicit operations outside the driver epoch. Never synthesize a wake or a worker landing.
use super::*;

fn migrate(text: &str) -> LtgResult<(String, String)> {
    let template = common::render_agents_md();
    let legacy = include_str!("legacy-agents.txt");
    if text.lines().next() != template.lines().next() {
        return Err(invalid("unmanaged AGENTS.md"));
    }
    let mut diff = String::new();
    let mut result = String::new();
    let mut current = template.lines();
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    for line in text.lines() {
        if legacy.lines().any(|l| l == line) && !template.lines().any(|l| l == line) {
            diff.push_str(&format!("-{line}\n"));
            continue;
        }
        if template.lines().any(|l| l == line && !l.is_empty()) {
            let mut copy = current.clone();
            if copy.any(|l| l == line) {
                for missing in current.by_ref().take_while(|l| *l != line) {
                    if missing.starts_with("- ") || missing.starts_with("Optional lenses") {
                        diff.push_str(&format!("+{missing}\n"));
                        result.push_str(missing);
                        result.push_str(newline);
                    }
                }
            }
        }
        result.push_str(line);
        result.push_str(newline);
    }
    for missing in current.filter(|l| l.starts_with("- ") || l.starts_with("Optional lenses")) {
        diff.push_str(&format!("+{missing}\n"));
        result.push_str(missing);
        result.push_str(newline);
    }
    if diff.is_empty() {
        result = text.to_owned();
    }
    Ok((result, diff))
}

pub fn upgrade(cwd: &Path, apply: bool) -> LtgResult<String> {
    let repo = Repo::new(git::compute_repo_id(cwd)?)?;
    let _lock = repo.mutation_lock()?;
    let path = repo.root.join("AGENTS.md");
    let old = fs::read_to_string(&path)?;
    let (new, mut diff) = migrate(&old)?;
    if new == old {
        return Ok("AGENTS.md current".into());
    }
    if apply {
        let dir = repo.layout.root.join("backups");
        fs::create_dir_all(&dir)?;
        let backup = dir.join(format!("AGENTS-{}.md", common::sha256_hex(old.as_bytes())));
        win::atomic_write_bytes(&backup, old.as_bytes())?;
        if fs::read_to_string(&path)? != old {
            return Err(invalid("concurrent edit"));
        }
        win::atomic_write_bytes(&path, new.as_bytes())?;
        diff.push_str(&format!("Backup {}", backup.display()));
    }
    Ok(diff)
}

pub fn reconcile(cwd: &Path, host: orca::HostKind, driver: Option<&str>) -> LtgResult<String> {
    let repo = Repo::new(git::compute_repo_id(cwd)?)?;
    let _lock = repo.mutation_lock()?;
    if !matches!(repo.trust()?, TrustState::Trusted { .. }) {
        return Err(LtgError::new("untrusted", DORMANT));
    }
    let mut conn = repo.open()?;
    let report = match host {
        orca::HostKind::T3 => {
            trace::ingest_t3_trace(&mut conn, common::default_t3_state_db().as_deref(), driver)?
        }
        orca::HostKind::Orca => orca::ingest_orca_trace(
            &mut conn,
            orca::find_orca_exe().as_deref(),
            &repo.id,
            &repo.root,
            Some(""),
        )?,
    };
    // Missing host-owned checkouts can be retired in the ledger only. Never prune Git or delete a path.
    let mut retired = Vec::new();
    if !report.stale && host == orca::HostKind::T3 {
        let list = checked_git(&repo.root, &["worktree", "list", "--porcelain", "-z"])?;
        let registered = String::from_utf8(list.stdout)
            .map_err(|_| invalid("worktree list"))?
            .replace('\\', "/")
            .to_lowercase();
        let candidates=conn.prepare("SELECT a.id,a.worktree_path FROM attempts a JOIN evidence e ON a.id=e.attempt_id
            WHERE e.host='t3' AND json_extract(e.receipt_json,'$.terminal')=1 AND a.status IN ('closed','parked','abandoned','landed','gate_fail')
            AND a.worktree_state IN ('open','parked','pending_gc') AND a.worktree_path IS NOT NULL")?
            .query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?;
        for (id, name) in candidates {
            let path = Path::new(&name);
            if !path.is_absolute()
                || !path.parent().is_some_and(Path::is_dir)
                || !matches!(path.try_exists(), Ok(false))
                || registered.contains(&win::to_git_path(path).to_lowercase())
            {
                continue;
            }
            db::with_immediate_tx(&mut conn, |tx| {
                tx.execute(
                    "UPDATE attempts SET worktree_state='removed' WHERE id=?1 AND worktree_path=?2",
                    params![id, name],
                )?;
                tx.execute("UPDATE evidence SET receipt_json=json_set(receipt_json,'$.absence_confirmed_at',?1) WHERE attempt_id=?2",params![common::utc_now_iso(),id])?;
                Ok(())
            })?;
            retired.push(id);
        }
    }
    Ok(json!({"retired_missing":retired,"stale":report.stale,"schema_drift":report.schema_drift,"updated":report.attempts_updated,"turns":report.turns_seen}).to_string())
}

pub fn baseline(cwd: &Path, expected: &str, reason: &str) -> LtgResult<String> {
    let repo = Repo::new(git::compute_repo_id(cwd)?)?;
    let _lock = repo.mutation_lock()?;
    let _land = win::lock_file_exclusive(&repo.layout.land_lock)?;
    let TrustState::Trusted { config, record } = repo.trust()? else {
        return Err(LtgError::new("untrusted", DORMANT));
    };
    let branch = repo.branch(&config)?;
    let head = git::branch_oid(&repo.root, &branch)?;
    if expected != head || reason.trim().is_empty() {
        return Err(invalid(
            "supply exact default branch --expect-oid and --reason",
        ));
    }
    let fast = config
        .checks
        .get("fast")
        .ok_or_else(|| invalid("checks.fast"))?;
    let wt = &repo.layout.wt_integrate;
    git::prepare_integration_worktree(&repo.root, wt, &head)?;
    if common::sha256_hex(&fs::read(wt.join("ltg.toml"))?) != record.ltg_toml_sha256
        || !git::is_worktree_clean(wt)?
    {
        return Err(invalid(
            "commit the trusted configuration before recording a baseline",
        ));
    }
    let mut conn = repo.open()?;
    let tree = git::compute_tree_hash(wt)?;
    let proof =
        runner::run_trusted_check_for_land(wt, &repo.layout, None, "fast", fast, &head, false)?;
    if proof.exit_code != Some(0)
        || proof.pre_hash != tree
        || proof.post_hash != tree
        || git::head_oid(wt)? != head
        || !git::is_worktree_clean(wt)?
        || git::branch_oid(&repo.root, &branch)? != head
        || !matches!(repo.trust()?,TrustState::Trusted{record:r,..} if r.ltg_toml_sha256==record.ltg_toml_sha256)
    {
        let blob: Option<String> = conn.query_row(
            "SELECT blob_sha256 FROM runs WHERE id=?1",
            [proof.run_id],
            |r| r.get(0),
        )?;
        return Err(LtgError::new(
            "baseline_failed",
            format!(
                "run {} exit {:?} or changed target. Inspect ltg slice {}",
                proof.run_id,
                proof.exit_code,
                blob.unwrap_or_default()
            ),
        ));
    }
    db::with_immediate_tx(&mut conn, |tx| {
        let previous = meta(tx, "last_landed_oid")?;
        tx.execute("INSERT INTO baselines(previous_oid,oid,reason,run_id,created_at) VALUES(?1,?2,?3,?4,?5)",params![previous.as_str(),head,reason,proof.run_id,common::utc_now_iso()])?;
        db::set_meta(tx, "last_landed_oid", &json!(head))
    })?;
    Ok(format!(
        "Baseline {branch} {head} verified by fast run {}",
        proof.run_id
    ))
}

#[test]
fn upgrades_are_idempotent_and_preserve_custom_lines() {
    assert!(
        common::render_agents_md().lines().count() <= 25,
        "AGENTS.md contract must stay compact (<=25 lines)"
    );
    let text = common::render_agents_md()
        .replace("- Start each turn", "- Custom\n- Start each turn")
        .replace(" --attempt <id> --check <check_id>", " --check <id>");
    let (updated, diff) = migrate(&text).unwrap();
    assert!(updated.contains("- Custom\n") && diff.contains("--attempt"));
    assert_eq!(migrate(&updated).unwrap().0, updated);
    assert!(migrate("custom").is_err());

    // Migrating pre-change AGENTS.md removes retired boilerplate and preserves project-specific lines.
    let old_contract = concat!(
        "# Project Agent Contract (managed by ltg)\n",
        "Do NOT edit `GOAL.md`, `RULES.md`, or `ltg.toml`. Do NOT read or print secrets, keys, tokens, or `.env*`.\n",
        "Recursive delete is allowed only on literal subdirectories inside your active workspace/worktree.\n",
        "\n",
        "## If your prompt starts with `[ltg:<id>]` (Child Task)\n",
        "- Work directly without spawning subagents. Read only scoped files (and linked `briefs/<id>.md` if needed).\n",
        "- Run tests, builds, and noisy commands via `ltg x` (checks: `ltg x --attempt <id> --check <check_id>`; compound PS: `ltg x --ps1-b64 <utf16le-b64>`). Read spooled output with `ltg slice <sha12>`.\n",
        "- For reviews report findings and close with --verdict approve|changes_requested --reviewed-hash <assigned_hash>. For waiting set --review-by <UTC> and describe the next check.\n",
        "- Never poll long background jobs. Use English for code comments, commits, and reports unless overridden.\n",
        "- Before exiting, run `ltg close <id> --status done|failed|waiting --summary \"<=10 lines: outcome, file:line, metrics, risks\"`.\n",
        "\n",
        "## Otherwise (Main Driver Thread)\n",
        "- Start each turn with `ltg_wake(cwd, thread_id, current_model, current_effort, driver_mode)`. Use routine for mechanical work, standard by default, strategy for long plans, pivots or difficult decisions. On T3 pass fresh `orchestrator_capabilities` as capabilities_json on startup or refresh_capabilities=true. Orca auto-collects.\n",
        "- Use ltg_status for same-turn checks. Resume from frontier, open receipts and recent_outcomes. Read specific attempts or host items only to fill a gap. Avoid paging through old conversations.\n",
        "- Own the final decision. For strategy use design/critical to challenge alternatives, excluding your vendor when available. Record evidence, next gate and revisit condition via ltg_settle(action=frontier).\n",
        "- Project custom rule.\n",
        "- Reserve every delegation via `ltg_dispatch(kind=read|run|edit|experiment|view|review|design, stakes=routine|high|critical, stakes_reason?, attempt?, need?, exclude_vendors?)`; use `stakes=critical` on attempt 0 for project strategy, initial architecture, eval/reward methodology, or milestone gates (`run` never edits tracked files; for review supply parent_attempt_id or exclude_vendors). Dispatch via `delegate_task(mode=\"async\")` on T3 or `orca_worker_start` on Orca, batching independent calls, and wait reactively.\n",
        "- Bind host receipts immediately via ltg_settle(action=bind), reconcile before retry and record scope and isolation_reason for shared work. Require independent review for critical edits.\n",
        "- Escalate to the user ONLY for (a) a two-artifact preference/goal ambiguity choice, (b) an unautomatable judgment, or (c) an irreversible external action or `RULES.md` change.\n",
        "\n",
        "Optional lenses when stuck (never mandatory): Split, Quotient, Substitute, Cold Lens (blind cross-vendor `design` via `exclude_vendors`).\n",
    );
    let (migrated, _) = migrate(old_contract).unwrap();
    assert!(migrated.contains("- Project custom rule.\n"));
    assert!(migrated.contains("- Reserve every delegation via `ltg_dispatch`, dispatch async"));
    assert!(!migrated.contains("stakes"));
    assert!(!migrated.contains("Require independent review for critical edits."));
    assert!(!migrated.contains("Avoid paging through old conversations."));
    assert_eq!(migrated.matches("ltg close <id>").count(), 1);
    assert!(migrated.lines().count() <= 25);
    assert_eq!(migrate(&migrated).unwrap().0, migrated);
}
