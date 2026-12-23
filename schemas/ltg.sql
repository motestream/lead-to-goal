-- ltg (Lead-to-Goal) — SQLite WAL schema
-- Location: %LOCALAPPDATA%\ltg\repos\<repo-id>\state.db (STRICTLY outside the git working tree)
-- Cross-project sharing is intentionally absent: one database per trusted repository.
--
-- Connection bootstrap order in Rust (src/db.rs) — MUST preserve this order:
--   1. PRAGMA busy_timeout = 5000;
--   2. PRAGMA journal_mode = WAL;          -- retry up to 5x with jitter on SQLITE_BUSY
--   3. PRAGMA synchronous = NORMAL;
--   4. PRAGMA wal_autocheckpoint = 1000;
--   5. PRAGMA journal_size_limit = 67108864; -- 64 MiB cap
--   6. PRAGMA foreign_keys = ON;
-- Use BEGIN IMMEDIATE for every write and generation-fenced CAS transaction.

PRAGMA busy_timeout = 5000;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA wal_autocheckpoint = 1000;
PRAGMA journal_size_limit = 67108864;
PRAGMA foreign_keys = ON;

-- 1. meta: repository anchor, epoch/generation fencing, frozen frontier note (<= 1,500 B),
--    last landed OID (for out-of-band default-branch drift detection), trace cursor, capabilities & quota cache.
CREATE TABLE IF NOT EXISTS meta (
    key         TEXT PRIMARY KEY,
    value_json  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

-- 2. attempts: single lifecycle table for every reserved child delegation (or driver-landed branch).
--    Created atomically by ltg_dispatch inside BEGIN IMMEDIATE before calling delegate_task.
--    All editing attempts (including failed/abandoned) stay in the verification denominator.
CREATE TABLE IF NOT EXISTS attempts (
    id                      TEXT PRIMARY KEY,              -- ^[A-Za-z0-9_-]{1,64}$, e.g. "a0044"
    epoch                   INTEGER NOT NULL CHECK (epoch >= 1),
    generation              INTEGER NOT NULL CHECK (generation >= 1),
    client_request_id       TEXT NOT NULL UNIQUE,          -- Idempotent retry key for delegate_task
    t3_task_id              TEXT,                          -- Populated after delegate_task returns
    t3_thread_id            TEXT,                          -- Child thread id matched from T3 trace
    parent_attempt_id       TEXT REFERENCES attempts(id),  -- Escalation / retry chain link
    lineage_id              TEXT,                          -- Stable (objective + evaluator + dataset) key

    -- Requested shape & routed 4-identity binding (explicit clamped effort always persisted).
    kind                    TEXT NOT NULL CHECK (kind IN ('read', 'run', 'edit', 'experiment', 'view', 'review', 'design')),
    rung                    INTEGER NOT NULL DEFAULT 1 CHECK (rung BETWEEN 1 AND 3),
    underlying_vendor       TEXT NOT NULL,                 -- google | openai | anthropic (independence key)
    provider_instance       TEXT NOT NULL,                 -- antigravity | codex | claudeAgent
    model                   TEXT NOT NULL,
    effort_key              TEXT NOT NULL,                 -- thought_level | reasoningEffort | effort
    effort_value            TEXT NOT NULL,                 -- Explicit clamped enum value
    quota_pools_json        TEXT NOT NULL,                 -- JSON array of every charged pool (supports overlap)
    is_override             INTEGER NOT NULL DEFAULT 0 CHECK (is_override IN (0, 1)),
    override_reason         TEXT,

    -- Workspace & isolation ownership.
    isolation               TEXT NOT NULL CHECK (isolation IN ('shared', 'worktree', 'driver_branch')),
    base_oid                TEXT NOT NULL,
    branch_name             TEXT,
    worktree_path           TEXT,
    worktree_state          TEXT NOT NULL DEFAULT 'none' CHECK (
                                worktree_state IN ('none', 'open', 'parked', 'pending_gc', 'removed')
                            ),
    attic_ref               TEXT,                          -- refs/ltg/attic/<id> when abandoned (14d TTL)
    landed_oid              TEXT,                          -- Default-branch OID after CAS land

    -- Task intent, optional pre-registered experiment bet, and Phase-3 zero-API card holdout flag.
    title                   TEXT NOT NULL DEFAULT '',
    title_ja                TEXT NOT NULL DEFAULT '',      -- Rolling-upgrade compatibility alias for pre-v2.0 MCP servers
    objective               TEXT NOT NULL,
    check_id                TEXT,                          -- Key in trusted ltg.toml [checks.*]
    scope_json              TEXT NOT NULL DEFAULT '[]',
    brief_path              TEXT,                          -- %LOCALAPPDATA%\ltg\repos\<id>\briefs\<id>.md
    bound_card_ids_json     TEXT NOT NULL DEFAULT '[]',
    is_withheld_control     INTEGER NOT NULL DEFAULT 0 CHECK (is_withheld_control IN (0, 1)),
    bet_json                TEXT,                          -- Optional {metric, min_useful_gain, seed_count, expect, if_wrong}; write-once in Rust

    -- Terminal outcome & verification classification (separates infra stalls from gate failures).
    status                  TEXT NOT NULL CHECK (
                                status IN (
                                    'reserved', 'running', 'waiting', 'closed',
                                    'landed', 'abandoned', 'parked',
                                    'gate_fail', 'infra_stall', 'cancelled'
                                )
                            ),
    has_code_mutation       INTEGER NOT NULL DEFAULT 0 CHECK (has_code_mutation IN (0, 1)),
    verify_class            TEXT NOT NULL DEFAULT 'pending' CHECK (
                                verify_class IN (
                                    'pending', 'verified_independent', 'verified_self_test',
                                    'deferred_external', 'unverified', 'not_applicable'
                                )
                            ),
    verified_run_id         INTEGER,                       -- References runs(id)
    prosecutor_attempt_id   TEXT REFERENCES attempts(id),
    summary_text            TEXT,

    -- Trace-derived objective telemetry (normalized per provider; no double-counted reasoning tokens).
    tool_calls              INTEGER NOT NULL DEFAULT 0,
    uncached_in_tok         INTEGER NOT NULL DEFAULT 0,
    cached_in_tok           INTEGER NOT NULL DEFAULT 0,
    cache_create_tok        INTEGER NOT NULL DEFAULT 0,
    billed_out_tok          INTEGER NOT NULL DEFAULT 0,
    cw_tok                  INTEGER NOT NULL DEFAULT 0,
    big_stdout_cnt          INTEGER NOT NULL DEFAULT 0,
    policy_reread_cnt       INTEGER NOT NULL DEFAULT 0,

    created_at              TEXT NOT NULL,
    last_event_at           TEXT,
    closed_at               TEXT,
    settled_at              TEXT
);

CREATE INDEX IF NOT EXISTS idx_attempts_status
    ON attempts(status, worktree_state, created_at);
CREATE INDEX IF NOT EXISTS idx_attempts_lineage
    ON attempts(lineage_id, created_at);
CREATE INDEX IF NOT EXISTS idx_attempts_epoch
    ON attempts(epoch, generation);
CREATE INDEX IF NOT EXISTS idx_attempts_thread
    ON attempts(t3_thread_id);

-- 3. runs: every command executed through `ltg x` (checks, builds, benchmarks, merge-queue re-verifications).
--    Exact verification requires pre_hash == post_hash and exit_code == 0 against a trusted check_def_sha256.
CREATE TABLE IF NOT EXISTS runs (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id          TEXT REFERENCES attempts(id),      -- NULL allowed for manual CLI or wake/land checks
    phase               TEXT NOT NULL DEFAULT 'child' CHECK (phase IN ('child', 'land_queue', 'wake_async', 'manual')),
    check_id            TEXT,                              -- Key in trusted ltg.toml [checks.*]
    check_def_sha256    TEXT,                              -- SHA-256 of trusted check command + timeout
    cmd_fingerprint     TEXT NOT NULL,                     -- Redacted short label (never stores raw secrets)
    base_oid            TEXT,
    pre_hash            TEXT,                              -- blake3(HEAD^{tree} + sorted porcelain v2 status) before spawn
    post_hash           TEXT,                              -- blake3(...) immediately after exit 0
    tree_clean_during   INTEGER NOT NULL DEFAULT 0 CHECK (tree_clean_during IN (0, 1)),
    is_independent      INTEGER NOT NULL DEFAULT 0 CHECK (is_independent IN (0, 1)),
    is_holdout          INTEGER NOT NULL DEFAULT 0 CHECK (is_holdout IN (0, 1)),
    exit_code           INTEGER,                           -- NULL while running or timed out / killed
    timed_out           INTEGER NOT NULL DEFAULT 0 CHECK (timed_out IN (0, 1)),
    duration_ms         INTEGER,

    -- Post-redaction compressed blob metadata (payload file stored at blobs/<aa>/<sha>.<ext>).
    blob_sha256         TEXT,
    blob_codec          TEXT CHECK (blob_codec IS NULL OR blob_codec IN ('gzip', 'zstd')),
    raw_bytes           INTEGER NOT NULL DEFAULT 0,
    stored_bytes        INTEGER NOT NULL DEFAULT 0,
    redaction_count     INTEGER NOT NULL DEFAULT 0,
    metrics_json        TEXT,                              -- Parsed strict ^LTG_METRIC lines (capped 200 keys / 2,000 samples)

    created_at          TEXT NOT NULL,
    finished_at         TEXT
);

CREATE INDEX IF NOT EXISTS idx_runs_attempt_check
    ON runs(attempt_id, check_id, post_hash, exit_code);
CREATE INDEX IF NOT EXISTS idx_runs_created
    ON runs(created_at);

-- Research campaigns use their own revision clock. A worker reservation and
-- the corresponding leg/event must commit in the same transaction.
CREATE TABLE IF NOT EXISTS research_campaigns (
    id TEXT PRIMARY KEY,
    objective TEXT NOT NULL,
    budget_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    state_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS research_by_objective ON research_campaigns(objective);
CREATE TABLE IF NOT EXISTS research_legs (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    campaign TEXT NOT NULL REFERENCES research_campaigns(id)
);
CREATE TABLE IF NOT EXISTS research_events (
    campaign TEXT NOT NULL REFERENCES research_campaigns(id),
    seq INTEGER NOT NULL,
    request_id TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    event_json TEXT NOT NULL,
    event_hash TEXT NOT NULL,
    PRIMARY KEY(campaign,seq),
    UNIQUE(campaign,request_id)
);
-- Claim an external effect before starting it. An interrupted measurement
-- never silently re-runs on a retried MCP request.
CREATE TABLE IF NOT EXISTS research_checks (
    campaign TEXT NOT NULL REFERENCES research_campaigns(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    stage TEXT NOT NULL CHECK(stage IN ('dev','parent','candidate')),
    oid TEXT NOT NULL,
    run_id INTEGER UNIQUE REFERENCES runs(id),
    PRIMARY KEY(campaign,attempt_id,stage)
);

-- 4. cards: optional driver-authored durable lessons for knowledge that cannot be encoded as an executable test.
--    Matches the exact minimal fields surviving live production across Types A, B, and C.
CREATE TABLE IF NOT EXISTS cards (
    id                  TEXT PRIMARY KEY,                  -- e.g. "c0019"
    attempt_id          TEXT REFERENCES attempts(id),
    lineage_id          TEXT,
    state               TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'reopened', 'superseded', 'closed')),
    failure_mode        TEXT NOT NULL,                     -- Concise tag + 1-line mechanism (or "idea" / "contrast")
    insight             TEXT,                              -- Optional interpretation written by the driver
    reopen_when         TEXT,                              -- e.g. "after:2026-12-21", "path:src/sync.rs@!<sha8>", "model_gen:<id>"
    evidence_ref        TEXT NOT NULL,                     -- run:<id> | blob:<sha12> | commit:<sha> | attempt:<id>
    binds_to_json       TEXT NOT NULL DEFAULT '[]',        -- Paths / topics / lineage_id for automatic brief injection
    model_gen           TEXT,                              -- Recorded frontier model family+generation for M1->M2 reopen
    superseded_by       TEXT REFERENCES cards(id),
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_cards_state
    ON cards(state, updated_at);

-- 5. waits: durable external waits across session rolls and restarts (Type A GPU jobs, Type B soaks, Type C delayed human/market outcomes).
CREATE TABLE IF NOT EXISTS waits (
    id                  TEXT PRIMARY KEY,                  -- e.g. "w0007"
    attempt_id          TEXT REFERENCES attempts(id),
    lineage_id          TEXT,
    kind                TEXT NOT NULL CHECK (kind IN ('detached_job', 'soak_window', 'human_decision', 'delayed_date')),
    status              TEXT NOT NULL DEFAULT 'waiting' CHECK (status IN ('waiting', 'resolved', 'alerted', 'expired', 'cancelled')),
    label               TEXT NOT NULL,
    -- Windows PID-reuse-safe process identity for detached supervisors (Phase 2).
    os_pid              INTEGER,
    proc_creation_ft    INTEGER,                           -- GetProcessTimes creation FILETIME as u64-bit integer
    artifact_path       TEXT,                              -- External path outside disposable worktree (e.g. checkpoint dir)
    option_a_ref        TEXT,                              -- Concrete artifact A for human_decision escalations
    option_b_ref        TEXT,                              -- Concrete artifact B for human_decision escalations
    review_by           TEXT,                              -- ISO-8601 timestamp for delayed wakeup / expiry
    defer_until         TEXT,                              -- Escalation throttle per lineage/label
    result_blob_sha256  TEXT,
    resolution_text     TEXT,
    created_at          TEXT NOT NULL,
    resolved_at         TEXT
);

CREATE INDEX IF NOT EXISTS idx_waits_status_review
    ON waits(status, review_by);

-- Additive side tables preserve prior attempts and allow rolling upgrades.
CREATE TABLE IF NOT EXISTS evidence (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    host TEXT, stakes TEXT, isolation_reason TEXT, receipt_json TEXT,
    closed_oid TEXT, reviewed_hash TEXT, verdict TEXT, findings TEXT,
    review_required INTEGER NOT NULL DEFAULT 0, extra_run_id INTEGER REFERENCES runs(id),
    adopted_ref TEXT
);
CREATE TABLE IF NOT EXISTS baselines (
    id INTEGER PRIMARY KEY, previous_oid TEXT, oid TEXT NOT NULL, reason TEXT NOT NULL,
    run_id INTEGER NOT NULL REFERENCES runs(id), created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS turn_usage (
    host TEXT NOT NULL, thread_id TEXT NOT NULL, turn_id TEXT NOT NULL,
    driver INTEGER NOT NULL, session_id TEXT, prompt_tok INTEGER, input_tok INTEGER,
    cached_tok INTEGER, cache_write_tok INTEGER, output_tok INTEGER, cw_tok INTEGER,
    context_limit INTEGER, finished_at TEXT, measured_at TEXT NOT NULL,
    PRIMARY KEY(host, thread_id, turn_id)
);
CREATE INDEX IF NOT EXISTS usage_finished ON turn_usage(finished_at);
CREATE TABLE IF NOT EXISTS tool_usage (
    host TEXT NOT NULL, thread_id TEXT NOT NULL, item_id TEXT NOT NULL,
    big INTEGER NOT NULL, reread INTEGER NOT NULL,
    PRIMARY KEY(host, thread_id, item_id)
);
-- 6. reminders: project-registered recurring or one-shot prompts surfaced by ltg_wake once due.
--    ltg never runs them; the driver completes, delegates, snoozes or edits each one.
CREATE TABLE IF NOT EXISTS reminders (
    id            TEXT PRIMARY KEY,                       -- e.g. "r0001" or a caller-chosen id
    name          TEXT NOT NULL,
    prompt        TEXT NOT NULL,                          -- Project-authored instructions (data under RULES.md)
    kind          TEXT CHECK (kind IS NULL OR kind IN ('read', 'run', 'edit', 'experiment', 'view', 'review', 'design')),
    schedule_json TEXT NOT NULL,                          -- {"every":"12h"} | {"times":[..],"weekdays":[..],"monthdays":[..]} | {"at":".."}, plus utc_offset
    enabled       INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    next_due_at   TEXT,                                   -- UTC; NULL once a one-shot reminder is done
    last_done_at  TEXT,
    last_note     TEXT,
    done_count    INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_reminders_due ON reminders(enabled, next_due_at);
-- 7. asks: requests only the owner can answer. Each stays open until answered, handled or withdrawn.
CREATE TABLE IF NOT EXISTS asks (
    id           TEXT PRIMARY KEY,                        -- e.g. "q0001"
    title        TEXT NOT NULL,
    question     TEXT NOT NULL,
    detail       TEXT,
    blocks       TEXT,                                    -- What waits for the answer
    impact       TEXT NOT NULL DEFAULT 'part' CHECK (impact IN ('none', 'part', 'all')),
    choices_json TEXT NOT NULL,                           -- [{"label","recommended"?,"keeps_open"?,"fields"?,"total"?}]
    due_at       TEXT,                                    -- UTC
    thread_id    TEXT,                                    -- Asking thread
    status       TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'answered', 'done', 'withdrawn')),
    unread       INTEGER NOT NULL DEFAULT 0 CHECK (unread IN (0, 1)), -- Reply the driver has not acknowledged
    rev          INTEGER NOT NULL DEFAULT 1,              -- Bumped when the content changes; stale forms are refused
    replies_json TEXT NOT NULL DEFAULT '[]',
    note         TEXT,                                    -- How the driver handled or why it withdrew the request
    asked_at     TEXT NOT NULL,                           -- Last content change
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_asks_status ON asks(status, unread, due_at);
