"""Offline integration test. Provide a built ltg binary as the sole argument."""
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


def native_cases(run, db, repo, native):
    """An old child is finished twice while an untracked successor is still training."""
    db.executescript("""
ALTER TABLE orchestration_v2_projection_threads ADD COLUMN provider_instance_id TEXT DEFAULT 'codex';
ALTER TABLE orchestration_v2_projection_threads ADD COLUMN active_provider_thread_id TEXT;
ALTER TABLE orchestration_v2_projection_subagents ADD COLUMN origin TEXT;
ALTER TABLE orchestration_v2_projection_subagents ADD COLUMN payload_json TEXT;
CREATE TABLE orchestration_v2_projection_provider_threads(thread_id,provider_thread_id,driver,payload_json);
""")
    # The first Codex recovery should also work without an OpenCode database.
    def setup():
        db.executescript("""
UPDATE orchestration_v2_projection_threads SET provider_instance_id='opencode',active_provider_thread_id='pt';
INSERT INTO orchestration_v2_projection_provider_threads VALUES('t','pt','opencode',
  '{"nativeThreadRef":{"nativeId":"ses_main"},"pendingBackgroundTasks":[{"taskId":"old","kind":"subagent"}]}');
INSERT INTO orchestration_v2_projection_subagents VALUES('t',NULL,'provider_native','{"nativeTaskRef":{"nativeId":"old"}}');
INSERT INTO orchestration_v2_projection_runs(thread_id,run_id,ordinal,status,completed_at) VALUES('t','three',3,'completed','2025-12-11T03:54:40Z');
""")
        oc = sqlite3.connect(native, isolation_level=None)
        try:
            oc.executescript("""
CREATE TABLE session_v2(id TEXT PRIMARY KEY,parent_id,directory,time_updated,time_idle,time_busy,time_suspended,time_archived,idle_outcome);
CREATE TABLE session_message(session_id,seq,type);
CREATE TABLE session_inbox(session_id);
CREATE TABLE session_part(session_id,call_id,type,data);
INSERT INTO session_v2 VALUES('ses_main',NULL,NULL,10000,10000,1,NULL,NULL,'succeeded');
INSERT INTO session_v2 VALUES('ses_old','ses_main',NULL,9000,9000,1,NULL,NULL,'succeeded');
INSERT INTO session_v2 VALUES('ses_live','ses_main',NULL,11000,NULL,11000,11000,NULL,NULL);
INSERT INTO session_part VALUES('ses_main','old','tool','{"name":"subagent","state":{"metadata":{"sessionID":"ses_old"}}}');
INSERT INTO session_message VALUES('ses_old',1,'idle'),('ses_old',2,'idle');
""")
            oc.execute("UPDATE session_v2 SET directory=?", (str(repo),))
            blocked = run("guard", "scan")
            entry = blocked["drivers"][0]
            assert blocked["notification_attempted"] and entry["state"] == "provider_conflict", blocked
            assert entry["alert"] and not entry["pending"]
            h = entry["provider_health"]
            assert h["stale_receipts"] == h["untracked_busy"] == h["duplicate_completions"] == 1, h
            assert not run("guard", "scan")["notification_attempted"]
            assert run("guard", "pending")["drivers"][0]["alert"]
            # A tracked live child blocks recovery without a false discrepancy.
            oc.execute("UPDATE session_part SET data=replace(data,'ses_old','ses_live')")
            state = run("guard", "status")["drivers"][0]
            assert state["state"] == "busy_or_blocked" and not state["pending"], state
            def must_block():
                try:
                    run("guard", "restart-check")
                except subprocess.CalledProcessError:
                    return
                raise AssertionError("unsafe restart allowed")
            must_block()
            oc.execute("UPDATE session_v2 SET time_idle=12000,time_suspended=NULL,idle_outcome='succeeded'")
            assert run("guard", "restart-check")["opencode_busy"] == 0
            # Unrelated work elsewhere must block a shared restart, not this driver's recovery.
            oc.execute("INSERT INTO session_v2 VALUES('other',NULL,NULL,11000,NULL,11000,NULL,NULL,NULL)")
            must_block()
            db.execute("DELETE FROM orchestration_v2_projection_subagents")
            db.execute("""UPDATE orchestration_v2_projection_provider_threads
                          SET payload_json='{"nativeThreadRef":{"nativeId":"ses_main"}}'""")
            assert run("guard", "status")["drivers"][0]["state"] == "ready"
            oc.execute("UPDATE session_v2 SET time_updated=1800000000000 WHERE id='ses_main'")
            assert run("guard", "status")["drivers"][0]["provider_health"]["ahead"]
            oc.execute("DROP TABLE session_inbox")
            bad = run("guard", "status")["drivers"][0]
            assert bad["state"] == "provider_unverified" and not bad["pending"]
        finally:
            oc.close()
    return setup


def exercise(binary, tmp):
    requests = []
    project_requests = []

    class Receiver(BaseHTTPRequestHandler):
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            (project_requests if self.path == "/project" else requests).append(body)
            self.send_response(204)
            self.end_headers()

        def log_message(self, *args):
            pass

    home = tmp / "home"
    repo = tmp / "repo"
    repo.mkdir()
    host = tmp / "fixture.sqlite"
    native = tmp / "native.db"
    env = dict(os.environ, LTG_OPENCODE_STATE_DB=str(native), LTG_HOME=str(home), LTG_T3_STATE_DB=str(host),
               LTG_DISABLE_WEBHOOK="0", NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")

    def run(*args):
        raw = subprocess.check_output([binary, *args], cwd=repo, env=env)
        return json.loads(raw)

    run("init", "--goal", "exercise guard", "--rules", "fixtures only")
    with HTTPServer(("127.0.0.1", 0), Receiver) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        config = {"url": f"http://127.0.0.1:{server.server_port}/test"}
        (home / "webhook.json").write_text(json.dumps(config), encoding="utf-8")
        db = sqlite3.connect(host, isolation_level=None)
        try:
            db.executescript("""
CREATE TABLE projection_projects(project_id,workspace_root,archived_at,deleted_at);
CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,archived_at,deleted_at,interaction_mode,payload_json);
CREATE TABLE orchestration_v2_projection_runs(thread_id,run_id,ordinal,status,completed_at,requested_at);
CREATE TABLE orchestration_v2_projection_turn_items(thread_id,run_id,updated_at);
CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id,resolved_at);
CREATE TABLE orchestration_v2_projection_messages(thread_id,message_id,role,created_at,payload_json);
CREATE TABLE orchestration_v2_projection_subagents(thread_id,completed_at);
INSERT INTO orchestration_v2_projection_threads VALUES('t','p',NULL,NULL,'default','{}');
INSERT INTO orchestration_v2_projection_runs(thread_id,run_id,ordinal,status,completed_at) VALUES('t','one',1,'completed','2025-12-11T03:04:40.000Z');
""")
            db.execute("INSERT INTO projection_projects VALUES('p',?,NULL,NULL)", (str(repo),))
            check_native = native_cases(run, db, repo, native)
            assert not run("guard", "scan")["drivers"]
            registration = run("guard", "enable", "--thread", "t", "--project", "p")
            registry = home / "repos" / registration["repo"]
            state = sqlite3.connect(registry / "state.db", isolation_level=None)
            try:
                state.execute("INSERT OR REPLACE INTO meta(key,value_json,updated_at) VALUES('frontier',?,datetime('now'))",
                              (json.dumps("NEXT Complete validation"),))
            finally:
                state.close()
            assert run("guard", "scan")["notification_attempted"]
            assert not run("guard", "scan")["notification_attempted"]
            assert [r["kind"] for r in requests] == ["driver_recovery"]
            assert run("guard", "pending")["drivers"][0]["run"] == "one"
            db.execute("INSERT INTO orchestration_v2_projection_runs(thread_id,run_id,ordinal,status,completed_at) VALUES('t','two',2,'queued',NULL)")
            assert not run("guard", "pending")["drivers"]
            db.execute("UPDATE orchestration_v2_projection_runs SET status='failed',completed_at='2025-12-11T03:54:40Z'")
            run("guard", "hold")
            assert not run("guard", "scan")["notification_attempted"]
            run("guard", "resume")
            assert run("guard", "scan")["notification_attempted"]
            # A project's monitor alert goes to that project's receiver only. Without one it
            # must fail every time instead of falling back to the harness webhook.
            for _ in range(2):
                assert subprocess.run([binary, "guard", "alert"], cwd=repo, env=env, capture_output=True).returncode
            for bad in ("", "ftp://127.0.0.1/project", "http://example.com/project"):
                assert subprocess.run([binary, "guard", "receiver"], cwd=repo, env=env, input=bad.encode(),
                                      capture_output=True).returncode, bad
            url = f"http://127.0.0.1:{server.server_port}/project\n"
            shown = subprocess.check_output([binary, "guard", "receiver"], cwd=repo, env=env, input=url.encode())
            assert b"/project" not in shown
            assert run("guard", "alert")["notification_attempted"]
            assert run("guard", "alert")["deduplicated"]
            assert run("guard", "status")["drivers"][0]["alert"]
            assert not run("guard", "pending")["drivers"][0]["alert"]
            run("guard", "hold")
            assert not run("guard", "pending")["drivers"]
            run("guard", "resume")
            assert [(r["kind"], r["repo_id"]) for r in project_requests] == [("monitor_alert", registration["repo"])]
            assert [r["kind"] for r in requests] == ["driver_recovery", "driver_recovery"]
            # A running turn silent for over an hour asks the receiver to check, once.
            db.execute("INSERT INTO orchestration_v2_projection_runs VALUES('t','live',9,'running',NULL,'2025-12-11T04:00:00Z')")
            db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES('t','live','2025-12-11T04:05:00Z')")
            assert run("guard", "scan")["notification_attempted"]
            assert not run("guard", "scan")["notification_attempted"]
            stalled = run("guard", "pending")["drivers"][0]
            assert stalled["state"] == "stalled" and stalled["action"] == "check", stalled
            assert stalled["stalled_run"] == "live" and stalled["message"].startswith("ltg check:")
            assert stalled["clientRequestId"].startswith("ltg-check-")
            assert requests[-1]["kind"] == "driver_recovery"
            db.execute("DELETE FROM orchestration_v2_projection_runs WHERE run_id='live'")
            check_native()
            db.execute("DROP TABLE orchestration_v2_projection_threads")
            assert not run("guard", "pending")["drivers"]
        finally:
            db.close()
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        exercise(str(Path(sys.argv[1]).resolve()), Path(tmp))
    print("driver recovery and alert integration passed")
