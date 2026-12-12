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


def exercise(binary, tmp):
    requests = []

    class Receiver(BaseHTTPRequestHandler):
        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *args):
            pass

    home = tmp / "home"
    repo = tmp / "repo"
    repo.mkdir()
    host = tmp / "fixture.sqlite"
    env = dict(os.environ, LTG_HOME=str(home), LTG_T3_STATE_DB=str(host),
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
CREATE TABLE orchestration_v2_projection_runs(thread_id,run_id,ordinal,status,completed_at);
CREATE TABLE orchestration_v2_projection_runtime_requests(thread_id,resolved_at);
CREATE TABLE orchestration_v2_projection_messages(thread_id,message_id,role,created_at,payload_json);
CREATE TABLE orchestration_v2_projection_subagents(thread_id,completed_at);
INSERT INTO orchestration_v2_projection_threads VALUES('t','p',NULL,NULL,'default','{}');
INSERT INTO orchestration_v2_projection_runs VALUES('t','one',1,'completed','2025-12-11T03:04:40.000Z');
""")
            db.execute("INSERT INTO projection_projects VALUES('p',?,NULL,NULL)", (str(repo),))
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
            db.execute("INSERT INTO orchestration_v2_projection_runs VALUES('t','two',2,'queued',NULL)")
            assert not run("guard", "pending")["drivers"]
            db.execute("UPDATE orchestration_v2_projection_runs SET status='failed',completed_at='2025-12-11T03:54:40Z'")
            run("guard", "hold")
            assert not run("guard", "scan")["notification_attempted"]
            run("guard", "resume")
            assert run("guard", "scan")["notification_attempted"]
            assert run("guard", "alert")["notification_attempted"]
            assert run("guard", "alert")["deduplicated"]
            assert run("guard", "pending")["drivers"][0]["alert"]
            assert [r["kind"] for r in requests] == ["driver_recovery", "driver_recovery", "monitor_alert"]
            db.execute("DROP TABLE orchestration_v2_projection_threads")
            assert not run("guard", "pending")["drivers"]
        finally:
            db.close()
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        exercise(str(Path(sys.argv[1]).resolve()), Path(tmp))
    print("driver recovery and alert integration passed")
