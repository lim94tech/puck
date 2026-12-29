#!/usr/bin/env python3
"""Isolated end-to-end self-test for Puck's E2E verification feature.

What it proves (against a throw-away puck-server data dir):
  puck.verify.json -> start isolate env on random port -> health wait -> seed + Playwright browser test
  -> screenshot/trace/log evidence -> verification/report.json schema+evidence gate -> invalid-evidence gate -> stop cleanup.

Usage:
  python3 scripts/verify_selftest.py          # needs server/target/release/puck-server (cargo build --release)
  PUCK_TEST_CHROME='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' python3 scripts/verify_selftest.py   # optional fallback
"""
import argparse, json, os, shutil, socket, sqlite3, subprocess, sys, tempfile, time, urllib.error, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CODE = "T-9001"
TASK_ID = "task_verify_selftest"
BASE = None
PASSED = []


def say(msg, ok=True):
    print(("  ✓ " if ok else "  ✗ ") + msg, flush=True)


def api(method, path, body=None, timeout=120):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method, headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read().decode()
            return json.loads(raw) if raw else {}
    except urllib.error.HTTPError as e:
        raise RuntimeError("HTTP %s %s: %s" % (e.code, path, e.read().decode()[:800]))


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def port_open(port):
    s = socket.socket()
    s.settimeout(0.4)
    try:
        return s.connect_ex(("127.0.0.1", port)) == 0
    except OSError:
        return False
    finally:
        s.close()


def wait(pred, timeout, what):
    end = time.time() + timeout
    last = None
    while time.time() < end:
        try:
            last = pred()
            if last:
                return last
        except Exception as e:  # transient during server boot
            last = e
        time.sleep(0.25)
    raise AssertionError("timeout waiting for " + what + " (last=" + repr(last) + ")")


def write(ws, rel, text, mode=None):
    p = ws / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text)
    if mode:
        p.chmod(mode)


def make_workspace(ws, with_browser_fallback):
    server_js = r'''
const http = require('node:http');
const port = Number(process.env.PORT || 3000);
let items = [], seq = 1;
function send(res, status, body, type='application/json') { res.writeHead(status, {'Content-Type': type, 'Cache-Control': 'no-store'}); res.end(typeof body === 'string' ? body : JSON.stringify(body)); }
function html() { return `<!doctype html><html lang="zh"><head><meta charset="utf-8"><title>待办 E2E</title>
<style>body{font-family:system-ui;margin:40px;max-width:720px}li{padding:6px 0}input{padding:6px;width:60%}button{padding:6px 12px}</style></head>
<body><h1>我的待办</h1><label for="title">待办标题</label><br><input id="title" aria-label="待办标题" placeholder="输入待办" />
<button id="add" type="button">添加待办</button><ul id="list"></ul>
<script>async function render(){const r=await fetch('/api/items');const items=await r.json();document.getElementById('list').innerHTML=items.map(x=>'<li>'+x.title.replace(/</g,'&lt;')+'</li>').join('');}
document.getElementById('add').addEventListener('click',async()=>{const el=document.getElementById('title');await fetch('/api/items',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({title:el.value})});el.value='';await render();});render();</script></body></html>`; }
const server = http.createServer((req, res) => {
  if (req.url === '/favicon.ico') { res.writeHead(204); return res.end(); }
  if (req.url === '/api/health') return send(res, 200, {ok: true});
  if (req.url === '/api/reset' && req.method === 'POST') { items = []; return send(res, 200, {ok: true}); }
  if (req.url === '/api/items' && req.method === 'GET') return send(res, 200, items);
  if (req.url === '/api/items' && req.method === 'POST') { let body=''; req.on('data', c => body += c); req.on('end', () => { try { const j=JSON.parse(body||'{}'); const title=String(j.title||'').trim(); if (!title) return send(res,400,{error:'title required'}); const item={id:seq++,title}; items.push(item); send(res,201,item); } catch(e) { send(res,400,{error:'bad json'}); } }); return; }
  if ((req.url === '/' || req.url.startsWith('/?')) && req.method === 'GET') return send(res, 200, html(), 'text/html; charset=utf-8');
  send(res, 404, {error: 'not found'});
});
server.listen(port, '127.0.0.1', () => console.log('todo app on ' + port));
'''.lstrip()
    seed_js = r'''
(async () => {
  const base = process.env.PUCK_VERIFY_BASE_URL;
  await fetch(base + '/api/reset', {method: 'POST'});
  const r = await fetch(base + '/api/items', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({title: '种子待办'})});
  if (!r.ok) throw new Error('seed failed: ' + r.status);
  console.log('seed done at ' + base);
})().catch((e) => { console.error(e); process.exit(1); });
'''.lstrip()
    smoke_js = r'''
const { chromium } = require('playwright-core');
const assert = require('node:assert');
(async () => {
  const base = process.env.PUCK_VERIFY_BASE_URL;
  assert.equal(process.env.PORT, new URL(base).port, 'seed/test should get base portEnv/PORT');
  assert.ok(process.env.PUCK_VERIFY_PORT_WEB, 'seed/test should get PUCK_VERIFY_PORT_<NAME>');
  assert.ok((process.env.NODE_PATH || '').includes('verifier'), 'NODE_PATH should include verifier node_modules');
  const opts = { headless: true, channel: 'chromium' };
  if (process.env.PUCK_TEST_CHROME) { delete opts.channel; opts.executablePath = process.env.PUCK_TEST_CHROME; }
  const browser = await chromium.launch(opts);
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
  await context.tracing.start({ screenshots: true, snapshots: true });
  await page.goto(base + '/', { waitUntil: 'networkidle' });
  await page.getByText('种子待办').waitFor();
  await page.getByLabel('待办标题').fill('端到端验证');
  await page.getByRole('button', { name: '添加待办' }).click();
  await page.getByText('端到端验证').waitFor();
  await page.screenshot({ path: 'verification/evidence/todo.png', fullPage: true });
  await page.reload({ waitUntil: 'networkidle' });
  await page.getByText('端到端验证').waitFor();
  const resp = await page.request.get(base + '/api/items');
  assert.equal(resp.status(), 200);
  const items = await resp.json();
  assert.ok(items.some((x) => x.title === '端到端验证'), 'new todo should persist after reload');
  assert.equal(errors.length, 0, 'console errors: ' + errors.join(' | '));
  await context.tracing.stop({ path: 'verification/evidence/todo-trace.zip' });
  await browser.close();
  console.log('E2E OK');
})().catch((e) => { console.error(e); process.exit(1); });
'''.lstrip()
    write(ws, "app/server.cjs", server_js)
    write(ws, "verification/e2e/seed.cjs", seed_js)
    write(ws, "verification/e2e/smoke.cjs", smoke_js)
    profile = {
        "version": 1, "baseService": "web",
        "services": [{"name": "web", "cwd": "app", "command": "node server.cjs", "portEnv": "PORT",
                      "ready": "/api/health", "readyTimeoutSec": 20}],
        "seed": "node verification/e2e/seed.cjs", "seedTimeoutSec": 30,
        "test": "node verification/e2e/smoke.cjs", "testTimeoutSec": 90,
    }
    if with_browser_fallback:
        profile["env"] = {"PUCK_TEST_CHROME": with_browser_fallback}
    write(ws, "puck.verify.json", json.dumps(profile, ensure_ascii=False, indent=2) + "\n")
    (ws / "verification" / "evidence").mkdir(parents=True, exist_ok=True)


def make_task(db_path, workspace):
    ts = int(time.time() * 1000)
    con = sqlite3.connect(db_path)
    con.execute("DELETE FROM tasks WHERE id=? OR code=?", (TASK_ID, CODE))
    con.execute("""INSERT INTO tasks(id, code, title, prompt, status, stage, workspace, group_id, workflow, workflow_config,
                       created_at, updated_at, builder_summary, review_summary, test_summary)
                   VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)""",
                (TASK_ID, CODE, "E2E 验证自测任务", "实现一个待办应用并验证它可以添加待办；刷新后仍在。",
                 "awaiting_signoff", "awaiting_signoff", str(workspace), "default", "standard", "{}",
                 ts, ts, "工作区已准备待办应用与验证配置。", "", ""))
    con.commit(); con.close()


def main():
    global BASE
    ap = argparse.ArgumentParser()
    ap.add_argument("--keep", action="store_true", help="keep temp data/workspaces for inspection")
    ap.add_argument("--chrome", default=os.environ.get("PUCK_TEST_CHROME", ""), help="optional Chrome/Chromium executablePath fallback")
    args = ap.parse_args()

    bin_path = ROOT / "server/target/release/puck-server"
    if not bin_path.exists():
        sys.exit("missing %s — run: cd server && cargo build --release" % bin_path)

    tmp = Path(tempfile.mkdtemp(prefix="puck_verify_selftest_"))
    data_dir, workspace = tmp / "data", tmp / "workspaces" / CODE
    data_dir.mkdir(parents=True); workspace.mkdir(parents=True)
    make_workspace(workspace, args.chrome)
    port = free_port()
    BASE = "http://127.0.0.1:%d" % port
    env = dict(os.environ)
    env.update({"PORT": str(port), "PUCK_DATA_DIR": str(data_dir), "PUCK_WORKSPACE_ROOT": str(tmp / "workspaces"),
                "PUCK_PUBLIC_BASE_URL": BASE, "PUCK_RUNTIME_URL": "local"})
    log_f = open(tmp / "server.log", "w")
    proc = subprocess.Popen([str(bin_path)], cwd=str(ROOT), env=env, stdout=log_f, stderr=subprocess.STDOUT)
    print("temp data:", tmp, "\nserver:", BASE, "(pid %s)" % proc.pid)
    try:
        wait(lambda: api("GET", "/api/health").get("ok"), 20, "server /api/health")
        make_task(data_dir / "puck.sqlite", workspace)

        st = api("GET", "/api/tasks/%s/verify" % CODE)
        assert st["profile"]["found"] and st["profile"]["test"].endswith("smoke.cjs"), st["profile"]
        assert st["report"]["exists"] is False
        assert (workspace / "puck-verify").exists(), "CLI should be materialized by GET verify state"
        PASSED.append("verify state + profile + puck-verify CLI materialized"); say(PASSED[-1])

        # stopping while the env is still starting must not later flip to ready or leak the port
        e0 = api("POST", "/api/tasks/%s/verify/env" % CODE)["env"]
        api("POST", "/api/tasks/%s/verify/env/%s/stop" % (CODE, e0["id"]))
        time.sleep(1.2)
        s0 = api("GET", "/api/tasks/%s/verify/env/%s" % (CODE, e0["id"]))["env"]
        assert s0["status"] == "stopped", s0
        assert not port_open(e0["ports"]["web"]), "port should be closed after stop-during-start"
        PASSED.append("stop during startup wins (no resurrection / port leak)"); say(PASSED[-1])

        e = api("POST", "/api/tasks/%s/verify/env" % CODE)["env"]
        eid = e["id"]
        e = wait(lambda: (lambda x: x if x["status"] != "starting" else None)(api("GET", "/api/tasks/%s/verify/env/%s" % (CODE, eid))["env"]), 30, "env ready")
        assert e["status"] == "ready", e
        assert e["baseUrl"].startswith("http://127.0.0.1:") and e["services"][0]["status"] == "ready" and e["ports"]["web"] > 0
        assert port_open(e["ports"]["web"])
        PASSED.append("env started on random port with ready service (baseUrl=%s)" % e["baseUrl"]); say(PASSED[-1])

        logs = api("GET", "/api/tasks/%s/verify/env/%s/logs?service=web&tail=20" % (CODE, eid))
        assert "todo app on" in logs["logs"][0]["content"]
        PASSED.append("service logs readable via API"); say(PASSED[-1])

        run = api("POST", "/api/tasks/%s/verify/run" % CODE, {"envId": eid})["run"]
        rid = run["id"]
        run = wait(lambda: (lambda x: x if x["status"] != "running" else None)(api("GET", "/api/tasks/%s/verify/run/%s" % (CODE, rid))["run"]), 120, "browser E2E run")
        assert run["status"] == "passed" and run["exitCode"] == 0, run
        assert "E2E OK" in (run.get("logTail") or ""), run.get("logTail")
        assert (workspace / "verification/evidence/todo.png").stat().st_size > 1000
        assert (workspace / "verification/evidence/todo-trace.zip").stat().st_size > 1000
        PASSED.append("seed + real Playwright Chromium flow passed, screenshot + trace produced"); say(PASSED[-1])

        report = {
            "schemaVersion": 1, "verdict": "PASS", "summary": "待办应用：种子可见、添加成功、刷新仍在，无 console error。",
            "environment": {"envId": eid, "baseUrl": e["baseUrl"]},
            "requirements": [{"id": "AC-1", "text": "用户可以在待办应用中添加新待办，刷新后仍然存在"}],
            "checks": [
                {"id": "TC-1", "requirementIds": ["AC-1"], "title": "浏览器端到端：种子可见→添加待办→刷新仍在", "result": "passed",
                 "detail": "Playwright Chromium: 点击添加待办并 reload 校验",
                 "evidence": ["verification/evidence/todo.png", "verification/evidence/todo-trace.zip",
                              "verification/evidence/runs/%s.log" % rid]},
                {"id": "TC-2", "requirementIds": ["AC-1"], "title": "API 校验待办持久化", "result": "passed",
                 "detail": "GET /api/items 返回新条目", "evidence": ["verification/evidence/runs/%s.log" % rid]},
            ],
        }
        (workspace / "verification/report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2))
        g = api("GET", "/api/tasks/%s/verify" % CODE)["report"]["gate"]
        assert g["valid"] and g["pass"] and g["verdict"] == "PASS" and g["counts"]["passed"] == 2 and g["counts"]["evidence"] == 4, g
        PASSED.append("verification/report.json accepted by evidence gate (2 checks / 4 evidence refs)"); say(PASSED[-1])

        # Missing evidence must not pass.
        bad = json.loads(json.dumps(report))
        bad["checks"][0]["evidence"] = ["verification/evidence/does-not-exist.png"]
        (workspace / "verification/report.json").write_text(json.dumps(bad, ensure_ascii=False))
        gbad = api("GET", "/api/tasks/%s/verify" % CODE)["report"]["gate"]
        assert gbad["pass"] is False and any("不存在" in e for e in gbad["errors"]), gbad["errors"]
        PASSED.append("missing evidence is rejected by the gate"); say(PASSED[-1])
        (workspace / "verification/report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2))

        stop = api("POST", "/api/tasks/%s/verify/env/%s/stop" % (CODE, eid))["env"]
        assert stop["status"] == "stopped"
        wait(lambda: not port_open(e["ports"]["web"]), 5, "port closed after stop")
        PASSED.append("env stop terminates the service port"); say(PASSED[-1])

        print("\nALL PASSED (%d checks)" % len(PASSED))
        return 0
    finally:
        try: proc.terminate(); proc.wait(timeout=5)
        except Exception:
            try: proc.kill()
            except Exception: pass
        log_f.close()
        if args.keep:
            print("kept:", tmp)
        else:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as e:
        print("\nSELFTEST FAILED: %s" % e, file=sys.stderr)
        raise
