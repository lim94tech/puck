use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::acp::{self, AcpOptions, AgentResult, TraceEvent};
use crate::config::Config;
use crate::db::*;
use crate::prompts::*;
use crate::resources::*;
use crate::state::AppState;

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn chars_len(t: &str) -> usize { t.chars().count() }
fn trunc_chars(t: &str, n: usize) -> String { t.chars().take(n).collect() }

fn ev(state: &AppState, task_id: &str, kind: &str, text: &str, meta: Option<Value>) {
    let conn = state.db.lock().unwrap();
    add_event(&conn, task_id, kind, text, meta);
}

fn task_gid(task: &Value, conn: &rusqlite::Connection, cfg: &Config) -> String {
    let g = s(task, "group_id");
    if g.is_empty() { active_group_id(conn, cfg) } else { g }
}

// ---------------------------------------------------------------------------
// Workspace prep: git init, repo checkout, skills materialization
// ---------------------------------------------------------------------------
pub struct Prep { pub agents_home: String, pub skill_names: Vec<String>, pub repos: Vec<Value> }

fn workspace_for(conn: &rusqlite::Connection, cfg: &Config, task: &Value) -> String {
    let w = s(task, "workspace");
    if !w.is_empty() { return w; }
    let dir = cfg.workspace_root.join(s(task, "code"));
    let _ = std::fs::create_dir_all(&dir);
    let _ = conn.execute("UPDATE tasks SET workspace=? WHERE id=?", rusqlite::params![dir.to_string_lossy(), task_id(task)]);
    dir.to_string_lossy().to_string()
}

pub(crate) async fn prepare_task_runtime(state: &AppState, task: &Value) -> Result<Prep, String> {
    if s(task, "status") == "archived" {
        return Err("任务已归档，仅保留过程记录与交付物，工作区代码副本已回收，不可再准备执行环境".into());
    }
    let tid = task_id(task);
    let workspace = s(task, "workspace");
    let _ = std::fs::create_dir_all(&workspace);
    if !Path::new(&workspace).join(".git").exists() {
        let _ = tokio::process::Command::new("git").args(["init", "-q"]).current_dir(&workspace).output().await;
    }
    let (repos, agents_home, skill_names) = {
        let conn = state.db.lock().unwrap();
        let repos = resolve_task_repos(&conn, task);
        let gid = task_gid(task, &conn, &state.cfg);
        let (agents_home, _, names) = materialize_skills(&conn, &workspace, &gid);
        (repos, agents_home, names)
    };
    for r in &repos {
        let dir_name = s(r, "dir_name");
        let dest = Path::new(&workspace).join("repos").join(&dir_name);
        if dest.join(".git").exists() { continue; }
        let _ = std::fs::create_dir_all(dest.parent().unwrap_or(Path::new(&workspace)));
        let local = s(r, "local_path");
        let from_local = !local.is_empty() && Path::new(&local).exists();
        let src = if from_local { local } else { s(r, "url") };
        if src.is_empty() { let msg = format!("代码库「{}」没有可用的 Git 地址或本机路径", s(r, "name")); ev(state, &tid, "repo_clone_failed", &msg, None); return Err(msg); }
        ev(state, &tid, "repo_clone_started", &format!("检出代码库 {} → repos/{}", s(r, "name"), dir_name), None);
        let branch = s(r, "default_branch");
        let mut last_err = String::new();
        let mut ok = false;
        // Shared bare-object cache: a local clone from the cache hard-links .git/objects, so
        // tasks no longer duplicate the whole history. Any failure falls back to the direct
        // clone below (never worse than before). local_path repos keep the direct path.
        if !from_local && crate::storage::repo_cache_enabled() {
            let cache_root = crate::storage::repo_cache_root(&state.cfg.data_dir);
            let lock = {
                let mut m = state.repo_cache_locks.lock().unwrap();
                m.entry(format!("{}|{}", s(r, "id"), src)).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
            };
            let _guard = lock.lock().await;
            match crate::storage::clone_repo_via_cache(&cache_root, &s(r, "id"), &src, &branch, &dest, crate::storage::repo_cache_refresh_ms()).await {
                Ok(()) => { ok = true; }
                Err(e) => {
                    eprintln!("[repo-cache] 代码库「{}」缓存检出失败，回退直连 clone：{}", s(r, "name"), e);
                    let _ = std::fs::remove_dir_all(&dest);
                }
            }
        }
        if !ok {
            let mut tries: Vec<Vec<String>> = vec![];
            if !branch.is_empty() { tries.push(vec!["clone".into(), "--quiet".into(), "--branch".into(), branch.clone(), "--".into(), src.clone(), dest.to_string_lossy().to_string()]); }
            tries.push(vec!["clone".into(), "--quiet".into(), "--".into(), src.clone(), dest.to_string_lossy().to_string()]);
            for args in tries {
                let out = tokio::time::timeout(Duration::from_secs(240), tokio::process::Command::new("git").args(&args).current_dir(&workspace).env("GIT_TERMINAL_PROMPT", "0").output()).await;
                match out {
                    Ok(Ok(o)) if o.status.success() => { ok = true; break; }
                    Ok(Ok(o)) => { last_err = String::from_utf8_lossy(&o.stderr).trim().chars().rev().take(400).collect::<String>().chars().rev().collect(); }
                    Ok(Err(e)) => last_err = e.to_string(),
                    Err(_) => last_err = "git clone 超时".into(),
                }
                let _ = std::fs::remove_dir_all(&dest);
            }
        }
        if !ok { let msg = format!("代码库「{}」检出失败：{}", s(r, "name"), last_err); ev(state, &tid, "repo_clone_failed", &msg, None); return Err(msg); }
        ev(state, &tid, "repo_cloned", &format!("代码库已检出：{} → repos/{}", s(r, "name"), dir_name), None);
    }
    configure_workspace_git_identity(state, task, &workspace, &repos).await;
    write_subagent_cli(state, task, &workspace);
    let vgid = { let g = s(task, "group_id"); if g.is_empty() { "default".to_string() } else { g } };
    crate::verify::write_workspace_tooling(&workspace, &s(task, "code"), &state.cfg.public_base_url, &vgid);
    Ok(Prep { agents_home, skill_names, repos })
}


/// Make commits authored as the real requester, never as a bot ("Puck Builder").
/// The platform's global git identity is used when available; otherwise the task requester
/// / owner identity is used. Local config is written into every cloned repo + the workspace
/// repo so agent CLIs (DSH / opencode / pi) inherit it automatically.
async fn configure_workspace_git_identity(state: &AppState, task: &Value, workspace: &str, repos: &[Value]) {
    let global = |key: &str| -> String {
        std::process::Command::new("git").args(["config", "--global", key]).output().ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    };
    let mut name = global("user.name");
    let mut email = global("user.email");
    if name.is_empty() { name = { let r = s(task, "requester_name"); if r.is_empty() { state.cfg.git_user_name.clone() } else { r } }; }
    if email.is_empty() { email = state.cfg.git_email.clone(); }
    if name.trim().is_empty() { name = "Puck User".into(); }
    if email.trim().is_empty() { email = "puck@localhost".into(); }
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from(workspace)];
    for r in repos {
        let d = Path::new(workspace).join("repos").join(s(r, "dir_name"));
        if d.join(".git").exists() { dirs.push(d); }
    }
    for d in dirs {
        if !d.join(".git").exists() { continue; }
        let _ = tokio::process::Command::new("git").args(["-C", &d.to_string_lossy(), "config", "user.name", &name]).output().await;
        let _ = tokio::process::Command::new("git").args(["-C", &d.to_string_lossy(), "config", "user.email", &email]).output().await;
    }
    let _ = (state, task);
}

/// Template for the per-task `./puck-subagent` helper CLI. Kept as a plain string so the shell
/// script's braces/quotes stay readable; `__CODE__` / `__GROUP__` / `__BASE__` are replaced below.
///
/// Important contracts (PUCK-28 regression):
/// - `--help` / `-h` prints usage and exits 0 — it must NEVER be treated as a subagent prompt
///   (that dispatched two useless "Builder" subagents, one of which recursively ran `--help`).
/// - Unknown flags / missing prompt fail with exit 2 instead of being concatenated into the prompt.
/// - No `--role` → inherit the caller's current stage role (`PUCK_AGENT_ROLE`, set by the runtime);
///   the server also falls back to the currently running stage run. Never silently default to Builder.
/// - `PUCK_SUBAGENT_DEPTH > 0` → refuse to spawn (subagents may not nest; no recursive fan-out).
const SUBAGENT_CLI_TEMPLATE: &str = r##"#!/usr/bin/env bash
# Puck subagent CLI — 派发独立 subagent（可并行：多次调用并用 & 后台 + wait）
# 用法: ./puck-subagent --prompt "子任务说明" [--role builder|reviewer|tester] [--executor dsh-acp|opencode-acp|pi-rpc|codex-cli] [--model ...] [--reasoning ...]
set -euo pipefail
CODE="__CODE__"; GROUP="__GROUP__"; BASE="__BASE__"
PROMPT=""; EXEC=""; MODEL=""; REASON=""
ROLE="${PUCK_AGENT_ROLE:-}"
case "$ROLE" in builder|reviewer|tester) ;; *) ROLE="";; esac
PARENT="$ROLE"
DEPTH="${PUCK_SUBAGENT_DEPTH:-0}"
case "$DEPTH" in ''|*[!0-9]*) DEPTH=0;; esac

usage() {
  cat <<'EOF'
用法: ./puck-subagent --prompt "子任务说明" [选项]

派发一个独立的 subagent 会话，只把最终文字输出返回给当前 Agent。
默认沿用当前阶段角色（Builder / Reviewer / Tester），可用 --role 显式指定。
子 Agent 不能再派发 subagent。

选项:
  -p, --prompt <说明>      子任务说明（必填）
      --role <角色>        builder | reviewer | tester（默认沿用当前阶段角色）
      --executor <id>      dsh-acp | opencode-acp | pi-rpc | codex-cli
      --model <name>       模型（默认按角色配置）
      --reasoning <level>  思考强度（默认按角色配置）
  -h, --help               显示本帮助并退出
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) usage; exit 0;;
    -p|--prompt)
      [[ $# -ge 2 ]] || { echo "缺少 --prompt 的说明" >&2; usage >&2; exit 2; }
      PROMPT="$2"; shift 2;;
    --role)
      [[ $# -ge 2 ]] || { echo "缺少 --role 的值" >&2; usage >&2; exit 2; }
      ROLE="$2"; shift 2;;
    --executor)
      [[ $# -ge 2 ]] || { echo "缺少 --executor 的值" >&2; usage >&2; exit 2; }
      EXEC="$2"; shift 2;;
    --model)
      [[ $# -ge 2 ]] || { echo "缺少 --model 的值" >&2; usage >&2; exit 2; }
      MODEL="$2"; shift 2;;
    --reasoning)
      [[ $# -ge 2 ]] || { echo "缺少 --reasoning 的值" >&2; usage >&2; exit 2; }
      REASON="$2"; shift 2;;
    --) shift; if [[ $# -gt 0 ]]; then PROMPT="$PROMPT $*"; fi; break;;
    -*) echo "未知参数：$1" >&2; usage >&2; exit 2;;
    *) PROMPT="$PROMPT $1"; shift;;
  esac
done
PROMPT="$(printf '%s' "$PROMPT" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
if [[ -z "$PROMPT" ]]; then echo "缺少子任务说明（--prompt）" >&2; usage >&2; exit 2; fi
if [[ "$DEPTH" -gt 0 ]]; then echo "Subagent 不能再派发 subagent（禁止嵌套）；请直接完成当前子任务" >&2; exit 3; fi
case "$ROLE" in builder|reviewer|tester|"") ;; *) echo "未知 --role：${ROLE}（可选 builder|reviewer|tester）" >&2; exit 2;; esac
JSON=$(BASE="$BASE" CODE="$CODE" PROMPT="$PROMPT" ROLE="$ROLE" EXEC="$EXEC" MODEL="$MODEL" REASON="$REASON" DEPTH="$DEPTH" PARENT="$PARENT" python3 -c 'import os,json; print(json.dumps({"prompt":os.environ["PROMPT"],"role":os.environ.get("ROLE") or None,"parentRole":os.environ.get("PARENT") or None,"depth":int(os.environ.get("DEPTH") or 0),"executor":os.environ.get("EXEC") or None,"model":os.environ.get("MODEL") or None,"reasoning":os.environ.get("REASON") or None}))')
RESP=$(curl -sS -m 900 -X POST "$BASE/api/tasks/$CODE/subagent?group=$GROUP" -H 'Content-Type: application/json' -d "$JSON" || true)
RESP="$RESP" python3 -c 'import os,sys,json
r=os.environ.get("RESP","")
try: d=json.loads(r)
except Exception: print(r); sys.exit(1)
if d.get("error"): print("SUBAGENT ERROR: "+str(d["error"]), file=sys.stderr); sys.exit(1)
print(d.get("output") or "")'
"##;

/// Write `./puck-subagent` into the task workspace: lets any agent dispatch independent subagents
/// (optionally several in parallel via shell `&`/`wait`). Calls POST /api/tasks/<code>/subagent.
///
/// Always refreshed (content-compared) so an existing workspace picks up CLI fixes instead of
/// keeping a stale first-version script forever.
fn write_subagent_cli(state: &AppState, task: &Value, workspace: &str) {
    let code = s(task, "code");
    let gid = { let g = s(task, "group_id"); if g.is_empty() { "default".to_string() } else { g } };
    let base = state.cfg.public_base_url.trim_end_matches('/').to_string();
    let script = SUBAGENT_CLI_TEMPLATE.replace("__CODE__", &code).replace("__GROUP__", &gid).replace("__BASE__", &base);
    let p = Path::new(workspace).join("puck-subagent");
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    if old != script { let _ = std::fs::write(&p, script); }
    #[cfg(unix)]
    { use std::os::unix::fs::PermissionsExt; let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)); }
}

/// Run an independent subagent for a task (called by ./puck-subagent CLI). Stored as a run with
/// role=subagent so it is visible in the task's 运行记录; returns its final text output.
///
/// Caller identity: the CLI sends `parentRole` from `PUCK_AGENT_ROLE`; when absent (direct API
/// call / old CLI) we infer the currently running stage run's role. Omitting `role` inherits the
/// caller's role (a Reviewer's subagent is a Reviewer subagent, not a silently mislabelled
/// Builder). A `depth > 0` request is rejected: subagents may not spawn more subagents.
fn running_stage_role(conn: &rusqlite::Connection, tid: &str) -> Option<String> {
    q1(conn, "SELECT role FROM runs WHERE task_id=? AND status='running' AND role IN ('builder','reviewer','tester') ORDER BY started_at DESC, rowid DESC LIMIT 1", &[&tid])
        .map(|r| s(&r, "role"))
        .filter(|r| !r.is_empty())
}

/// Resolve `(parent_role, spawn_role)` for a subagent request.
/// - `explicit`: `--role` value (empty = inherit the caller's role);
/// - `parent_hint`: `parentRole` sent by the CLI (from `PUCK_AGENT_ROLE`);
/// - `running`: role of the currently running stage run (fallback for direct API calls / old CLI).
///
/// A request with no role/hint/running stage falls back to `builder` only as the last resort;
/// previously the default was always `builder`, which mislabelled a Reviewer's subagents.
fn resolve_subagent_roles(explicit: &str, parent_hint: Option<&str>, running: Option<&str>) -> Result<(String, String), String> {
    let valid = |r: &str| matches!(r, "builder" | "reviewer" | "tester");
    let explicit = explicit.trim().to_lowercase();
    if !explicit.is_empty() && !valid(explicit.as_str()) {
        return Err(format!("未知 role：{}（可选 builder|reviewer|tester）", explicit));
    }
    let parent = [parent_hint, running]
        .into_iter()
        .flatten()
        .map(|x| x.trim().to_lowercase())
        .find(|r| valid(r))
        .unwrap_or_else(|| "builder".to_string());
    let spawn = if explicit.is_empty() { parent.clone() } else { explicit };
    Ok((parent, spawn))
}

pub async fn run_subagent(state: &AppState, id_or_code: &str, body: &Value) -> Result<Value, String> {
    let task = { let conn = state.db.lock().unwrap(); get_task(&conn, id_or_code).ok_or("任务不存在")? };
    if s(&task, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不可再派发子任务或继续执行".into()); }
    let raw_prompt = body.get("prompt").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if raw_prompt.is_empty() { return Err("缺少 prompt".into()); }
    let tid = task_id(&task); let code = s(&task, "code");
    let explicit_role = body.get("role").and_then(|v| v.as_str()).unwrap_or("");
    let depth = body.get("depth").and_then(|v| v.as_i64()).unwrap_or(0);
    if depth > 0 { return Err("子 Agent 不能再派发子 Agent（禁止嵌套）".into()); }
    let (parent_role, spawn_role) = {
        let conn = state.db.lock().unwrap();
        let running = running_stage_role(&conn, &tid);
        resolve_subagent_roles(explicit_role, body.get("parentRole").and_then(|v| v.as_str()), running.as_deref())?
    };
    let rt = { let conn = state.db.lock().unwrap(); role_runtime(&conn, &task, &spawn_role) };
    let executor = body.get("executor").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).unwrap_or(&rt.executor).to_string();
    let model = body.get("model").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|x| x.to_string()).or_else(|| rt.model.clone());
    let reasoning = body.get("reasoning").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|x| x.to_string()).or_else(|| rt.reasoning.clone());
    let prep = prepare_task_runtime(state, &task).await?;
    let run_id = new_id("run"); let started_at = now_ms();
    let mcp = { let conn = state.db.lock().unwrap(); acp_mcp_servers(&conn, &rt.gid) };
    let full_prompt = format!("{}

【Subagent 子任务】以下是主 Agent 派发的独立子任务。请只完成它并直接返回结果（不要等待用户输入，不要修改主交付物，除非子任务明确要求）：
{}", rt.instructions, raw_prompt);
    // Label the dispatch by WHO spawned it (and, when explicitly overridden, which role the
    // subagent runs as) so the event feed no longer says "Builder" for a Reviewer's subagent.
    let dispatch_label = if spawn_role == parent_role {
        format!("由 {} 派发", role_label(&parent_role))
    } else {
        format!("由 {} 派发 · {} 角色", role_label(&parent_role), role_label(&spawn_role))
    };
    { let conn = state.db.lock().unwrap();
      let _ = conn.execute("INSERT INTO runs(id, task_id, session_id, role, status, prompt, started_at, input_kind) VALUES(?,?,?,?,?,?,?,?)", rusqlite::params![run_id, tid, format!("subagent-{}", run_id), "subagent", "running", full_prompt, started_at, "subagent"]);
      add_event(&conn, &tid, "subagent_started", &format!("派发 Subagent（{} · {}）", dispatch_label, executor), Some(json!({"runId": run_id, "parentRole": &parent_role, "spawnRole": &spawn_role, "executor": executor})));
    }
    let (tx, collector) = spawn_trace_collector(state.db.clone(), run_id.clone(), tid.clone());
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let req = crate::runtime::ExecRequest {
        run_id: run_id.clone(), task_code: code.clone(), role: "subagent".into(), executor: executor.clone(), cwd: s(&task, "workspace"),
        prompt: full_prompt, session_id: None, model: model.clone(), reasoning: reasoning.clone(), mcp_servers: mcp,
        dsh_agents_home: prep.agents_home.clone(), dsh_bin: state.cfg.dsh_bin.clone(), dsh_args: state.cfg.dsh_args.clone(),
        pi_session_dir: state.cfg.data_dir.join("pi-sessions").to_string_lossy().to_string(), timeout_ms: state.cfg.run_timeout_ms,
    };
    let exec = crate::runtime::execute(&req, &state.cfg.runtime_url, Some(tx.clone()), cancel_rx).await;
    drop(tx); let _ = collector.await;
    match exec {
        Ok(resp) => {
            let result = resp.result;
            let mut in_tok = result.input_tokens; let mut out_tok = result.output_tokens; let mut cached_tok = result.cached_tokens; let mut thought_tok = result.thought_tokens; let mut total_tok = result.total_tokens;
            let mut effective_model = String::new(); let mut effective_provider = String::new();
            if executor == "dsh-acp" {
                if let Some(sid) = result.external_session_id.as_deref() {
                    let info = dsh_session_info(&s(&task, "workspace"), sid, started_at, 0);
                    in_tok = info.input; out_tok = info.output; cached_tok = info.cached; thought_tok = 0; total_tok = info.total;
                    effective_model = info.model; effective_provider = info.provider;
                }
            }
            if effective_model.is_empty() && executor == "opencode-acp" {
                if let Some(sid) = result.external_session_id.as_deref() { if let Some(m) = crate::runtime::opencode_session_model(sid) { effective_model = m; } }
            }
            if total_tok == 0 && (in_tok+out_tok+cached_tok) > 0 { total_tok = in_tok+out_tok+cached_tok+thought_tok; }
            let model_label = if !effective_model.is_empty() { effective_model.clone() } else { model.clone().unwrap_or_else(|| if executor == "dsh-acp" { "dsh-default".into() } else if executor == "codex-cli" { "codex-default".into() } else { executor.clone() }) };
            let cost = resolve_cost(state, &executor, &model_label, in_tok, out_tok, cached_tok, thought_tok, total_tok, result.cost_usd, started_at);
            let meta = json!({"model": &model_label, "executor": executor, "workflow": "subagent", "parentRole": &parent_role, "spawnRole": &spawn_role, "tools": result.tools.iter().map(|t| json!({"id": t.id, "title": t.title, "kind": t.kind, "status": t.status, "durationMs": t.duration_ms})).collect::<Vec<_>>(), "toolCalls": result.tools.len(), "thoughtChars": chars_len(&result.thought), "durationMs": result.duration_ms, "tokens": {"input": in_tok, "output": out_tok, "cached": cached_tok, "thought": thought_tok, "total": total_tok, "costUsd": cost.cost_usd, "costCny": cost.cost_cny, "costCurrency": &cost.currency}, "pricingSource": &cost.pricing_source, "pricingTier": &cost.tier, "pricingCurrency": &cost.currency, "modelProvider": if effective_provider.is_empty() { Value::Null } else { json!(effective_provider) }});
            { let conn = state.db.lock().unwrap();
              let _ = conn.execute("UPDATE runs SET status='succeeded', output=?, stop_reason=?, ended_at=?, input_tokens=?, output_tokens=?, cached_tokens=?, thought_tokens=?, total_tokens=?, cost_usd=?, cost_cny=?, cost_currency=?, cost_source=?, cost_tier=?, executor=?, model=?, external_session_id=?, meta=? WHERE id=?",
                rusqlite::params![result.text, result.stop_reason, now_ms(), in_tok, out_tok, cached_tok, thought_tok, total_tok, cost.cost_usd, cost.cost_cny, cost.currency, cost.source, cost.tier, executor, model_label, result.external_session_id, meta.to_string(), run_id]);
              add_event(&conn, &tid, "subagent_done", &format!("Subagent 完成（{} · {}）", dispatch_label, executor), Some(json!({"runId": run_id, "parentRole": &parent_role, "spawnRole": &spawn_role, "tools": result.tools.len(), "totalTokens": total_tok})));
            }
            Ok(json!({"ok": true, "runId": run_id, "output": result.text, "role": &spawn_role, "parentRole": &parent_role, "executor": executor, "model": &model_label, "tokens": {"input": in_tok, "output": out_tok, "cached": cached_tok, "thought": thought_tok, "total": total_tok}, "costUsd": cost.cost_usd, "costCny": cost.cost_cny, "costCurrency": &cost.currency}))
        }
        Err(e) => {
            { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE runs SET status='failed', error=?, ended_at=?, meta=? WHERE id=?", rusqlite::params![trunc_chars(&e, 800), now_ms(), json!({"model": model, "executor": executor, "workflow": "subagent", "parentRole": &parent_role, "spawnRole": &spawn_role}).to_string(), run_id]); add_event(&conn, &tid, "subagent_failed", &format!("Subagent 失败：{}", trunc_chars(&e, 200)), Some(json!({"runId": run_id, "parentRole": &parent_role, "spawnRole": &spawn_role}))); }
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// Artifacts
// ---------------------------------------------------------------------------
const TEXT_EXT: &[&str] = &[".md", ".txt", ".json", ".jsonc", ".csv", ".tsv", ".html", ".htm", ".xml", ".yaml", ".yml", ".toml", ".drawio", ".dio", ".js", ".mjs", ".cjs", ".ts", ".tsx", ".jsx", ".py", ".sh", ".css", ".log", ".sql", ".go", ".rs"];
const SKIP_DIRS: [&str; 12] = [".git", "node_modules", ".venv", "venv", "__pycache__", ".pytest_cache", ".DS_Store", "dist", "build", "repos", ".agents", ".agents-home"];

fn artifact_kind(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    let ext = Path::new(&lower).extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e)).unwrap_or_default();
    match ext.as_str() {
        ".md" => "markdown", ".pptx" => "pptx", ".ppt" | ".key" => "slides", ".xlsx" | ".xls" => "xlsx", ".csv" => "csv", ".tsv" => "tsv",
        ".docx" => "docx", ".doc" | ".rtf" => "document", ".pdf" => "pdf", ".html" | ".htm" => "html",
        ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp" | ".svg" | ".bmp" | ".avif" => "image",
        ".json" | ".jsonc" => "json", ".yaml" | ".yml" => "yaml", ".toml" => "toml", ".drawio" | ".dio" => "drawio",
        ".js" | ".ts" | ".tsx" | ".jsx" | ".py" | ".go" | ".java" | ".sh" | ".html" | ".css" => "code",
        _ if TEXT_EXT.contains(&ext.as_str()) => "text", _ => "file",
    }
}

fn walk_files(root: &str) -> Vec<Value> {
    fn visit(dir: &Path, rel: &str, out: &mut Vec<Value>) {
        if out.len() > 200 { return; }
        let Ok(rd) = std::fs::read_dir(dir) else { return; };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for ent in entries {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with('.') { continue; }
            let r = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
            let full = ent.path();
            let Ok(ft) = ent.file_type() else { continue; };
            if ft.is_symlink() { continue; }
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name.as_str()) { continue; }
                visit(&full, &r, out);
            } else if ft.is_file() {
                // Internal helper CLIs are not deliverables.
                if r == "puck-subagent" || r == "puck-verify" { continue; }
                let Ok(st) = ent.metadata() else { continue; };
                let size = st.len() as i64;
                if size > 40 * 1024 * 1024 { out.push(json!({"rel": r, "size": size, "skipped": true})); continue; }
                out.push(json!({"rel": r, "size": size}));
            }
            if out.len() > 200 { return; }
        }
    }
    let mut out = vec![];
    visit(Path::new(root), "", &mut out);
    out.sort_by_key(|f| s(f, "rel"));
    out
}

fn sync_artifacts_mode(state: &AppState, task_id: &str, prune_missing: bool) -> Vec<Value> {
    let (task, existing) = { let conn = state.db.lock().unwrap(); (get_task(&conn, task_id), q(&conn, "SELECT * FROM artifacts WHERE task_id=?", &[&task_id])) };
    let Some(task) = task else { return vec![]; };
    let workspace = s(&task, "workspace");
    if workspace.is_empty() { return vec![]; }
    let files = walk_files(&workspace);
    let mut keep: HashSet<String> = HashSet::new();
    let mut ex_map: HashMap<String, Value> = HashMap::new();
    for e in existing { ex_map.insert(s(&e, "path"), e); }
    {
        let conn = state.db.lock().unwrap();
        for f in &files {
            let rel = s(f, "rel"); let size = f.get("size").and_then(|v| v.as_i64()).unwrap_or(0);
            keep.insert(rel.clone());
            let is_ver = rel == "verification" || rel.starts_with("verification/");
            let role = if is_ver { if rel.contains("acceptance") { "tester" } else if rel.contains("review") { "reviewer" } else { "system" } } else { "" };
            let name = Path::new(&rel).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| rel.clone());
            let kind = artifact_kind(&rel);
            if ex_map.contains_key(&rel) {
                let _ = conn.execute("UPDATE artifacts SET name=?, kind=?, size=?, category=?, role=? WHERE task_id=? AND path=?", rusqlite::params![name, kind, size, if is_ver { "verification" } else { "deliverable" }, role, task_id, rel]);
            } else {
                let _ = conn.execute("INSERT INTO artifacts(id, task_id, name, path, kind, category, size, role, created_at) VALUES(?,?,?,?,?,?,?,?,?)", rusqlite::params![new_id("art"), task_id, name, rel, kind, if is_ver { "verification" } else { "deliverable" }, size, role, now_ms()]);
            }
        }
        if prune_missing {
            for e in ex_map.values() { let p = s(e, "path"); if !keep.contains(&p) { let _ = conn.execute("DELETE FROM artifacts WHERE id=?", rusqlite::params![s(e, "id")]); } }
        }
    }
    list_artifacts(&state.db.lock().unwrap(), task_id)
}

pub fn sync_artifacts(state: &AppState, task_id: &str) -> Vec<Value> {
    sync_artifacts_mode(state, task_id, true)
}

/// Capture workspace files without pruning existing artifact rows. Used when archiving:
/// the archive must retain every deliverable already on record even if the workspace is
/// unavailable/moved later, while still picking up files produced before the stop.
fn capture_artifacts_for_archive(state: &AppState, task_id: &str) -> Vec<Value> {
    sync_artifacts_mode(state, task_id, false)
}

pub(crate) fn deliverable_paths(state: &AppState, task_id: &str) -> Vec<String> {
    let Some(task) = get_task(&state.db.lock().unwrap(), task_id) else { return vec![]; };
    let ws = s(&task, "workspace");
    walk_files(&ws).into_iter().map(|f| s(&f, "rel")).filter(|r| !r.starts_with("verification/")).collect()
}

// ---------------------------------------------------------------------------
// Sessions / handoff
// ---------------------------------------------------------------------------
pub struct RoleRuntime { pub gid: String, pub instructions: String, pub executor: String, pub model: Option<String>, pub reasoning: Option<String> }

fn role_runtime(conn: &rusqlite::Connection, task: &Value, role: &str) -> RoleRuntime {
    let gid = { let g = s(task, "group_id"); if g.is_empty() { "default".into() } else { g } };
    let rc = get_role_config(conn, &gid, role);
    let executor = { let e = s(&rc, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } };
    RoleRuntime { gid, instructions: s(&rc, "instructions"), executor, model: rc.get("model").and_then(|v| v.as_str()).filter(|m| !m.is_empty()).map(|m| m.to_string()), reasoning: rc.get("reasoning").and_then(|v| v.as_str()).filter(|m| !m.is_empty()).map(|m| m.to_string()) }
}

pub(crate) fn role_prompt_args(conn: &rusqlite::Connection, task: &Value, role: &str) -> (String, String) {
    let rc = get_role_config(conn, &task_gid(task, conn, &Config::load()), role);
    let gid = task_gid(task, conn, &Config::load());
    let mut task_for_ctx = task.clone();
    task_for_ctx["group_id"] = json!(gid);
    let ctx = build_role_context(conn, &task_for_ctx, role);
    (s(&rc, "instructions"), ctx)
}

fn create_agent_session(conn: &rusqlite::Connection, task: &Value, role: &str, handoff_from: Option<&str>, reason: Option<&str>, summary: Option<&str>, executor: &str, model: Option<&str>) -> Value {
    let id = new_id(&format!("sess-{}", role));
    let ts = now_ms();
    let _ = conn.execute("INSERT INTO sessions(id, kind, task_id, role, lineage_id, external_session_id, executor, model, status, context_used, context_window, context_pct, context_source, handoff_from, handoff_reason, created_at, last_active_at, summary) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, "agent", task_id(task), role, format!("task-{}-{}", s(task, "code"), role), Option::<String>::None, if executor.is_empty() { "dsh-acp" } else { executor }, model, "active", 0, 0, 0.0, "native", handoff_from, reason, ts, ts, summary]);
    q1(conn, "SELECT * FROM sessions WHERE id=?", &[&id]).unwrap_or(Value::Null)
}

fn get_or_create_session(conn: &rusqlite::Connection, task: &Value, role: &str, rt: &RoleRuntime) -> Value {
    let tid = task_id(task);
    if let Some(existing) = active_agent_session(conn, &tid, role) {
        let old_exec = { let e = s(&existing, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } };
        let old_model = existing.get("model").and_then(|v| v.as_str()).map(|x| x.to_string());
        let exec_changed = old_exec != rt.executor;
        let model_changed = rt.model.is_some() && old_model != rt.model;
        if exec_changed || model_changed {
            let old_desc = format!("{}{}", old_exec, old_model.as_ref().map(|m| format!(" · {}", m)).unwrap_or_default());
            let new_desc = format!("{}{}", rt.executor, rt.model.as_ref().map(|m| format!(" · {}", m)).unwrap_or_default());
            let _ = conn.execute("UPDATE sessions SET status='handoff', last_active_at=?, handoff_reason=? WHERE id=?", rusqlite::params![now_ms(), format!("切换执行器/模型：{} → {}", old_desc, new_desc), s(&existing, "id")]);
            add_event(conn, &tid, "executor_switch", &format!("{} 切换执行器/模型：{} → {}，旧会话归档并新建会话", role, old_desc, new_desc), Some(json!({"role": role, "from": s(&existing, "id"), "fromExecutor": old_exec, "toExecutor": rt.executor})));
        } else { return existing; }
    }
    let sess = create_agent_session(conn, task, role, None, None, None, &rt.executor, rt.model.as_deref());
    add_event(conn, &tid, "session_created", &format!("创建 {} Agent Session（{}{}）", role, rt.executor, rt.model.as_ref().map(|m| format!(" · {}", m)).unwrap_or_default()), Some(json!({"sessionId": s(&sess, "id"), "role": role, "executor": rt.executor, "model": rt.model})));
    sess
}

fn maybe_handoff(conn: &rusqlite::Connection, cfg: &Config, task: &Value, session: &Value, role: &str) -> (Value, String) {
    let settings = get_settings(conn, cfg);
    let reuse = settings.get("reuseSession").and_then(|v| v.as_bool()).unwrap_or(true);
    let soft = settings.get("softHandoffPct").and_then(|v| v.as_f64()).unwrap_or(70.0);
    let pct = session.get("context_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if !reuse || s(session, "external_session_id").is_empty() || pct < soft { return (session.clone(), String::new()); }
    let files = deliverable_paths_from_conn(conn, task);
    let tid = task_id(task);
    let last_run = q1(conn, "SELECT * FROM runs WHERE task_id=? AND role=? ORDER BY started_at DESC LIMIT 1", &[&tid, &role]);
    let mut parts: Vec<String> = vec![format!("任务：{} · {}", s(task, "code"), s(task, "title"))];
    if !s(task, "builder_summary").is_empty() { parts.push(format!("Builder 最近总结：{}", trunc_chars(&s(task, "builder_summary"), 1200))); }
    if !s(task, "review_summary").is_empty() { parts.push(format!("Reviewer 最近结论：{}", trunc_chars(&s(task, "review_summary"), 800))); }
    if !s(task, "test_summary").is_empty() { parts.push(format!("Tester 最近结论：{}", trunc_chars(&s(task, "test_summary"), 800))); }
    if let Some(r) = &last_run { if !s(r, "output").is_empty() { parts.push(format!("{} 上一轮输出：{}", role, trunc_chars(&s(r, "output"), 1500))); } }
    if !files.is_empty() { parts.push(format!("当前工作区交付文件：{}", files.join("、"))); }
    parts.push(format!("上一次运行上下文占用 {:.0}% ≥ 软阈值 {:.0}%，已按交接摘要续接。", pct, soft));
    let summary = parts.join("\n");
    let old = session.clone();
    let ts = now_ms();
    let _ = conn.execute("UPDATE sessions SET status='handoff', last_active_at=? WHERE id=?", rusqlite::params![ts, s(&old, "id")]);
    let reason = format!("上下文 {:.0}% ≥ 阈值 {:.0}%", pct, soft);
    let old_exec = { let e = s(&old, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } };
    let old_model = old.get("model").and_then(|v| v.as_str()).map(|x| x.to_string());
    let next = create_agent_session(conn, task, role, Some(&s(&old, "id")), Some(&reason), Some(&summary), &old_exec, old_model.as_deref());
    let _ = conn.execute("INSERT INTO handoffs(id, task_id, role, from_session_id, to_session_id, reason, trigger_pct, packet, created_at) VALUES(?,?,?,?,?,?,?,?,?)",
        rusqlite::params![new_id("handoff"), tid, role, s(&old, "id"), s(&next, "id"), reason, pct, summary, ts]);
    add_event(conn, &tid, "handoff", &format!("{} 自动 handoff：{} → {}（{:.0}% ≥ {:.0}%）", role, s(&old, "id"), s(&next, "id"), pct, soft), Some(json!({"role": role, "from": s(&old, "id"), "to": s(&next, "id")})));
    let prefix = handoff_prompt(task, role, pct, &summary, &files) + "\n\n";
    (next, prefix)
}

fn deliverable_paths_from_conn(conn: &rusqlite::Connection, task: &Value) -> Vec<String> {
    let Some(task) = get_task(conn, &task_id(task)) else { return vec![]; };
    walk_files(&s(&task, "workspace")).into_iter().map(|f| s(&f, "rel")).filter(|r| !r.starts_with("verification/")).collect()
}

// ---------------------------------------------------------------------------
// Trace collector task
// ---------------------------------------------------------------------------
fn spawn_trace_collector(db: Db, run_id: String, task_id: String) -> (mpsc::UnboundedSender<TraceEvent>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<TraceEvent>();
    let handle = tokio::spawn(async move {
        let mut seq: i64 = 0;
        let mut tool_rows: HashMap<String, i64> = HashMap::new();
        let mut thought = String::new();
        let flush = |thought: &mut String, seq: &mut i64, tool_rows: &mut HashMap<String, i64>| {
            let t = thought.trim().to_string();
            thought.clear();
            if t.is_empty() { return; }
            let conn = db.lock().unwrap();
            *seq += 1;
            let _ = conn.execute("INSERT INTO run_events(run_id, task_id, seq, kind, text, created_at, updated_at) VALUES(?,?,?,?,?,?,?)", rusqlite::params![run_id, task_id, *seq, "thought", trunc_chars_from_end(&t, 12000), now_ms(), now_ms()]);
            let _ = tool_rows;
        };
        while let Some(ev) = rx.recv().await {
            match ev {
                TraceEvent::Thought(t) => { thought.push_str(&t); if chars_len(&thought) > 6000 { flush(&mut thought, &mut seq, &mut tool_rows); } }
                TraceEvent::ToolStart { id, title, kind, status, input } => {
                    flush(&mut thought, &mut seq, &mut tool_rows);
                    let input_s = if input.is_null() { None } else if let Some(x) = input.as_str() { Some(x.to_string()) } else { Some(input.to_string()) };
                    let input_s = input_s.map(|x| trunc_chars(&x, 6000));
                    let conn = db.lock().unwrap();
                    seq += 1;
                    let _ = conn.execute("INSERT INTO run_events(run_id, task_id, seq, kind, title, status, input, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?)", rusqlite::params![run_id, task_id, seq, "tool", title, status, input_s, now_ms(), now_ms()]);
                    tool_rows.insert(id, conn.last_insert_rowid());
                }
                TraceEvent::ToolUpdate { id, title, kind: _, status, input, output } => {
                    flush(&mut thought, &mut seq, &mut tool_rows);
                    let out = trunc_chars(&output, 14000);
                    let input_s = input.map(|i| if let Some(x) = i.as_str() { x.to_string() } else { i.to_string() }).map(|x| trunc_chars(&x, 6000));
                    let conn = db.lock().unwrap();
                    if let Some(row_id) = tool_rows.get(&id) {
                        let _ = conn.execute("UPDATE run_events SET title=COALESCE(?, title), status=?, input=COALESCE(?, input), output=CASE WHEN ?<>'' THEN ? ELSE output END, updated_at=? WHERE id=?",
                            rusqlite::params![title, status, input_s, out, out, now_ms(), row_id]);
                    } else {
                        seq += 1;
                        let _ = conn.execute("INSERT INTO run_events(run_id, task_id, seq, kind, title, status, input, output, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)", rusqlite::params![run_id, task_id, seq, "tool", title.unwrap_or_else(|| "tool".into()), status, input_s, out, now_ms(), now_ms()]);
                        tool_rows.insert(id, conn.last_insert_rowid());
                    }
                }
            }
        }
        flush(&mut thought, &mut seq, &mut tool_rows);
    });
    (tx, handle)
}

fn trunc_chars_from_end(t: &str, n: usize) -> String { let len = chars_len(t); if len <= n { t.to_string() } else { t.chars().skip(len - n).collect() } }

/// Token usage + real model selection read from a DSH session transcript (zstd JSONL).
/// DSH's ACP usage_update only carries context occupancy (used/size), not token counts,
/// and the executor does not echo the default model back. The transcript has both:
/// `assistant/message.data.usage` for tokens and `request/header.data.header.config`
/// (`provider`, `model`) for the model actually used by that request.
#[derive(Debug, Clone, Default)]
pub struct DshSessionInfo {
    pub input: i64,
    pub output: i64,
    pub cached: i64,
    pub total: i64,
    pub model: String,
    pub provider: String,
}

pub fn dsh_session_info(cwd: &str, session_id: &str, started_at: i64, ended_at: i64) -> DshSessionInfo {
    let home = std::env::var("HOME").unwrap_or_default();
    let enc = format!("--{}--", cwd.trim_start_matches('/').replace('/', "-"));
    let path = std::path::Path::new(&home).join(".dsh").join("sessions").join(enc).join(session_id).join("session.v4.jsonl.zstd");
    let Ok(file) = std::fs::File::open(&path) else { return DshSessionInfo::default(); };
    let Ok(raw) = zstd::stream::decode_all(std::io::BufReader::new(file)) else { return DshSessionInfo::default(); };
    parse_dsh_session_text(&String::from_utf8_lossy(&raw), started_at, ended_at)
}

/// Pure parser for a decoded DSH `session.v4.jsonl` transcript (split out for unit tests).
pub fn parse_dsh_session_text(text: &str, started_at: i64, ended_at: i64) -> DshSessionInfo {
    let mut out = DshSessionInfo::default();
    let after = started_at.saturating_sub(1500);
    let before = if ended_at > 0 { ended_at.saturating_add(1500) } else { i64::MAX };
    for line in text.lines() {
        let Ok(ev) = serde_json::from_str::<Value>(line) else { continue; };
        let time = ev.get("time").and_then(|v| v.as_i64()).unwrap_or(0);
        if time < after || time > before { continue; }
        match ev.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "assistant/message" => {
                let Some(u) = ev.get("data").and_then(|d| d.get("usage")) else { continue; };
                out.input += u.get("inputTokens").and_then(|v| v.as_i64()).unwrap_or(0);
                out.output += u.get("outputTokens").and_then(|v| v.as_i64()).unwrap_or(0);
                out.cached += u.get("cacheReadTokens").and_then(|v| v.as_i64()).unwrap_or(0) + u.get("cacheWriteTokens").and_then(|v| v.as_i64()).unwrap_or(0);
                out.total += u.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0);
            }
            "request/header" => {
                if let Some(cfg) = ev.get("data").and_then(|d| d.get("header")).and_then(|h| h.get("config")) {
                    if let Some(m) = cfg.get("model").and_then(|v| v.as_str()).filter(|m| !m.trim().is_empty()) { out.model = m.trim().to_string(); }
                    if let Some(p) = cfg.get("provider").and_then(|v| v.as_str()).filter(|p| !p.trim().is_empty()) { out.provider = p.trim().to_string(); }
                }
            }
            "request/context" => {
                if out.model.is_empty() {
                    if let Some(m) = ev.get("data").and_then(|d| d.get("model")).and_then(|v| v.as_str()).filter(|m| !m.trim().is_empty()) { out.model = m.trim().to_string(); }
                }
                if out.provider.is_empty() {
                    if let Some(p) = ev.get("data").and_then(|d| d.get("provider")).and_then(|v| v.as_str()).filter(|p| !p.trim().is_empty()) { out.provider = p.trim().to_string(); }
                }
            }
            _ => {}
        }
    }
    out
}

/// Real model name for one DSH run (from the session transcript), or "" when unavailable.
pub fn dsh_session_model(cwd: &str, session_id: &str, started_at: i64, ended_at: i64) -> String {
    dsh_session_info(cwd, session_id, started_at, ended_at).model
}

/// Cost decision for one run:
/// - configured price row (exact model, then executor `*`) always wins and gives a
///   USD or CNY estimate using three buckets (thinking billed as output);
/// - executor-native USD cost is used only when no price row matches at all.
#[derive(Debug, Clone)]
struct CostResolution {
    cost_usd: f64,
    cost_cny: f64,
    currency: String,
    source: String,
    tier: String,
    pricing_source: Option<String>,
}

fn resolve_cost(state: &AppState, executor: &str, model: &str, in_tok: i64, out_tok: i64, cached_tok: i64, thought_tok: i64, total_tok: i64, native_cost_usd: f64, at_ms: i64) -> CostResolution {
    let quote = if total_tok > 0 {
        let conn = state.db.lock().unwrap();
        price_for_run(&conn, executor, model, in_tok, out_tok, cached_tok, thought_tok, at_ms)
    } else { None };
    match quote {
        Some(q) => {
            let (cost_usd, cost_cny) = if q.currency == "CNY" { (0.0, q.amount) } else { (q.amount, 0.0) };
            CostResolution { cost_usd, cost_cny, currency: q.currency.clone(), source: "estimated".into(), tier: q.tier.clone(), pricing_source: Some(q.source) }
        }
        None => {
            let native = native_cost_usd.max(0.0);
            CostResolution { cost_usd: native, cost_cny: 0.0, currency: "USD".into(), source: if native > 0.0 { "native".into() } else { String::new() }, tier: String::new(), pricing_source: None }
        }
    }
}

// ---------------------------------------------------------------------------
// run_agent
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, Default)]
pub struct RunOutcome {
    pub ok: bool,
    pub cancelled: bool,
    pub run_id: String,
    pub output: String,
    pub thought: String,
    pub tools: Vec<acp::ToolInfo>,
    pub error: String,
}

pub async fn run_agent(state: &AppState, task: &Value, role: &str, prompt: String, input_kind: &str) -> Result<RunOutcome, String> {
    let tid = task_id(task);
    let rt = { let conn = state.db.lock().unwrap(); role_runtime(&conn, task, role) };
    let prep = prepare_task_runtime(state, task).await?;
    // Persist the run environment with the run so scheduled-task execution details and the
    // trace drawer can show who executed it (role), CLI, model, thinking effort, MCP servers
    // and skills even while the run is still in flight.
    let mcp_names: Vec<String> = {
        let conn = state.db.lock().unwrap();
        crate::resources::acp_mcp_servers(&conn, &rt.gid).into_iter()
            .filter_map(|s| s.get("name").and_then(|v| v.as_str()).map(|n| n.to_string()))
            .collect()
    };
    let skill_names = prep.skill_names.clone();
    let initial_meta = json!({
        "executor": rt.executor.clone(), "model": rt.model.clone(),
        "reasoning": rt.reasoning.clone(),
        "mcpServers": mcp_names.clone(), "skills": skill_names.clone(),
    });
    let (mut session, mut final_prompt, handoff_prefix) = {
        let conn = state.db.lock().unwrap();
        let sess = get_or_create_session(&conn, task, role, &rt);
        let (next, prefix) = maybe_handoff(&conn, &state.cfg, task, &sess, role);
        let fp = if prefix.is_empty() { prompt.clone() } else { format!("{}{}", prefix, prompt) };
        (next, fp, !prefix.is_empty())
    };
    // Role instructions are injected exactly ONCE per Agent Session: on its first turn (new session
    // or after handoff). Reused/resumed sessions already have them in their history, so follow-up
    // turns only send the incremental task/feedback prompt.
    let inject_role_instructions = session.get("external_session_id").and_then(|v| v.as_str()).unwrap_or("").is_empty();
    if inject_role_instructions && !rt.instructions.trim().is_empty() {
        final_prompt = format!("{}\n\n{}", rt.instructions, final_prompt);
    }
    let _ = &mut session;
    let run_id = new_id("run");
    let started_at = now_ms();
    let ext_before = session.get("external_session_id").and_then(|v| v.as_str()).map(|x| x.to_string());
    {
        let conn = state.db.lock().unwrap();
        let _ = conn.execute("INSERT INTO runs(id, task_id, session_id, role, status, prompt, started_at, input_kind, external_session_id, executor, model, meta) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![run_id, tid, s(&session, "id"), role, "running", final_prompt, started_at, input_kind, ext_before, rt.executor.clone(), rt.model.clone(), initial_meta.to_string()]);
        add_event(&conn, &tid, "run_started", &format!("{} 开始运行（{}{}）", role, input_kind, if rt.executor != "dsh-acp" { format!(" · {}", rt.executor) } else { String::new() }), Some(json!({"runId": run_id, "role": role, "sessionId": s(&session, "id"), "inputKind": input_kind, "executor": rt.executor})));
        touch_task(&conn, &tid);
    }
    let (tx, collector) = spawn_trace_collector(state.db.clone(), run_id.clone(), tid.clone());
    let (cancel_tx, cancel_rx) = watch::channel(false);
    state.cancels.lock().unwrap().insert(tid.clone(), cancel_tx);

    let exec_result: Result<AgentResult, String> = async {
        // Platform/runtime separation: the platform keeps DB/routing/pipeline/trace persistence;
        // the actual CLI execution is delegated to the Runtime service (PUCK_RUNTIME_URL) via
        // NDJSON streaming. PUCK_RUNTIME_URL=local embeds execution for single-process dev.
        let mcp = { let conn = state.db.lock().unwrap(); acp_mcp_servers(&conn, &rt.gid) };
        let exec_req = crate::runtime::ExecRequest {
            run_id: run_id.clone(), task_code: s(task, "code"), role: role.to_string(), executor: rt.executor.clone(),
            cwd: s(task, "workspace"), prompt: final_prompt.clone(), session_id: ext_before.clone(), model: rt.model.clone(), reasoning: rt.reasoning.clone(),
            mcp_servers: mcp, dsh_agents_home: prep.agents_home.clone(), dsh_bin: state.cfg.dsh_bin.clone(), dsh_args: state.cfg.dsh_args.clone(),
            pi_session_dir: state.cfg.data_dir.join("pi-sessions").to_string_lossy().to_string(), timeout_ms: state.cfg.run_timeout_ms,
        };
        let resp = crate::runtime::execute(&exec_req, &state.cfg.runtime_url, Some(tx.clone()), cancel_rx.clone()).await?;
        // Persist the external session id and resume-failure signal returned by the runtime.
        { let conn = state.db.lock().unwrap();
          if let Some(new_sid) = resp.result.external_session_id.as_deref() {
              if Some(new_sid) != ext_before.as_deref() {
                  let _ = conn.execute("UPDATE sessions SET external_session_id=?, last_active_at=? WHERE id=?", rusqlite::params![new_sid, now_ms(), s(&session, "id")]);
                  let _ = conn.execute("UPDATE runs SET external_session_id=? WHERE id=?", rusqlite::params![new_sid, run_id]);
              }
              if !resp.resumed && ext_before.is_some() {
                  add_event(&conn, &tid, "session_resume_failed", &format!("{} 会话恢复失败，已自动新建会话并继续（交接摘要已带入）", role), Some(json!({"role": role, "old": ext_before, "new": new_sid})));
              }
          }
        }
        Ok(resp.result)
    }.await;
    drop(tx);
    let _ = collector.await;
    state.cancels.lock().unwrap().remove(&tid);

    match exec_result {
        Ok(result) => {
            let nowts = now_ms();
            let used = result.usage_used; let size = result.usage_size;
            let prev_pct = session.get("context_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let pct = if size > 0 { ((used as f64 / size as f64) * 10000.0).round() / 100.0 } else { prev_pct };
            let task_now = { let conn = state.db.lock().unwrap(); get_task(&conn, &tid) };
            let cancelled = result.cancelled || result.stop_reason == "cancelled" || task_now.as_ref().map(|t| s(t, "status") == "cancelled").unwrap_or(false);
            let run_status = if cancelled { "cancelled" } else { "succeeded" };
            let (mut in_tok, mut out_tok, mut cached_tok, mut thought_tok, mut total_tok) = (result.input_tokens, result.output_tokens, result.cached_tokens, result.thought_tokens, result.total_tokens);
            let mut effective_model = String::new(); let mut effective_provider = String::new();
            if rt.executor == "dsh-acp" {
                if let Some(sid) = result.external_session_id.as_deref() {
                    let info = dsh_session_info(&s(task, "workspace"), sid, started_at, 0);
                    in_tok = info.input; out_tok = info.output; cached_tok = info.cached; thought_tok = 0; total_tok = info.total;
                    effective_model = info.model; effective_provider = info.provider;
                }
            }
            if effective_model.is_empty() && rt.executor == "opencode-acp" {
                if let Some(sid) = result.external_session_id.as_deref() { if let Some(m) = crate::runtime::opencode_session_model(sid) { effective_model = m; } }
            }
            if total_tok == 0 && (in_tok + out_tok + cached_tok) > 0 { total_tok = in_tok + out_tok + cached_tok + thought_tok; }
            let model_label = if !effective_model.is_empty() { effective_model.clone() } else { rt.model.clone().unwrap_or_else(|| if rt.executor == "dsh-acp" { "dsh-default".into() } else if rt.executor == "codex-cli" { "codex-default".into() } else { rt.executor.clone() }) };
            // Cost: configured model unit prices are authoritative (three buckets, peak/off-peak,
            // USD or CNY); executor-native USD cost is only a fallback when no price row matches.
            let cost = resolve_cost(state, &rt.executor, &model_label, in_tok, out_tok, cached_tok, thought_tok, total_tok, result.cost_usd, started_at);
            let tool_meta: Vec<Value> = result.tools.iter().map(|t| json!({"id": t.id, "title": t.title, "kind": t.kind, "status": t.status, "durationMs": t.duration_ms, "input": trunc_chars(&t.input, 300), "output": trunc_chars(&t.output, 500)})).collect();
            {
                let conn = state.db.lock().unwrap();
                let meta = json!({
                    "tools": tool_meta, "durationMs": result.duration_ms,
                    "model": &model_label,
                    "modelProvider": if effective_provider.is_empty() { Value::Null } else { json!(effective_provider) },
                    "executor": rt.executor, "approval": if rt.executor == "dsh-acp" { "auto-allow (trusted local workspace)" } else if rt.executor == "codex-cli" { "bypass (dangerously-bypass-approvals-and-sandbox)" } else { "executor-default" },
                    "handoffPrefix": handoff_prefix, "toolCalls": result.tools.len(), "thoughtChars": chars_len(&result.thought),
                    "reasoning": rt.reasoning.clone(), "mcpServers": mcp_names.clone(), "skills": skill_names.clone(),
                    "tokens": {"input": in_tok, "output": out_tok, "cached": cached_tok, "thought": thought_tok, "total": total_tok, "costUsd": cost.cost_usd, "costCny": cost.cost_cny, "costCurrency": &cost.currency},
                    "pricingSource": &cost.pricing_source, "pricingTier": &cost.tier, "pricingCurrency": &cost.currency,
                });
                let _ = conn.execute("UPDATE runs SET status=?, output=?, stop_reason=?, context_used=?, context_window=?, context_pct=?, ended_at=?, meta=?, input_tokens=?, output_tokens=?, cached_tokens=?, thought_tokens=?, total_tokens=?, cost_usd=?, cost_cny=?, cost_currency=?, cost_source=?, cost_tier=?, executor=?, model=? WHERE id=?",
                    rusqlite::params![run_status, result.text, result.stop_reason, used, size, pct, nowts, meta.to_string(), in_tok, out_tok, cached_tok, thought_tok, total_tok, cost.cost_usd, cost.cost_cny, cost.currency, cost.source, cost.tier, rt.executor, model_label, run_id]);
                let _ = conn.execute("UPDATE sessions SET context_used=?, context_window=?, context_pct=?, context_source=?, last_active_at=? WHERE id=?",
                    rusqlite::params![used, size, pct, if size > 0 { "native" } else { "estimated" }, nowts, s(&session, "id")]);
                let mut msg = format!("{} 运行{}：上下文 {}，工具调用 {} 次", role, if cancelled { "已取消" } else { "完成" }, if used > 0 { format!("{:.0}%", pct) } else { "未知".into() }, result.tools.len());
                if !result.thought.is_empty() { msg.push_str(&format!("，思考 {} 字", chars_len(&result.thought))); }
                add_event(&conn, &tid, "run_completed", &msg, Some(json!({"runId": run_id, "role": role, "status": run_status, "pct": pct, "executor": rt.executor})));
                touch_task(&conn, &tid);
            }
            let latest_session = { let conn = state.db.lock().unwrap(); session_by_id(&conn, &s(&session, "id")).unwrap_or(session.clone()) };
            Ok(RunOutcome { ok: !cancelled, cancelled, run_id, output: result.text.clone(), thought: result.thought.clone(), tools: result.tools.clone(), error: String::new() })
                .map(|o| { let _ = &latest_session; o })
        }
        Err(e) => {
            let err = e.to_string();
            let cancelled = { let conn = state.db.lock().unwrap(); get_task(&conn, &tid).map(|t| s(&t, "status") == "cancelled").unwrap_or(false) };
            {
                let conn = state.db.lock().unwrap();
                let _ = conn.execute("UPDATE runs SET status=?, error=?, ended_at=?, meta=? WHERE id=?", rusqlite::params![if cancelled { "cancelled" } else { "failed" }, trunc_chars(&err, 1000), now_ms(), json!({"model": rt.model, "executor": rt.executor, "reasoning": rt.reasoning.clone(), "mcpServers": mcp_names.clone(), "skills": skill_names.clone()}).to_string(), run_id]);
                add_event(&conn, &tid, "run_failed", &format!("{} 运行{}：{}", role, if cancelled { "已取消" } else { "失败" }, trunc_chars(&err, 300)), Some(json!({"runId": run_id, "role": role, "executor": rt.executor})));
                touch_task(&conn, &tid);
            }
            if cancelled { Ok(RunOutcome { ok: false, cancelled: true, run_id, error: err, ..Default::default() }) } else { Err(err) }
        }
    }
}

// ---------------------------------------------------------------------------
// Mid-run steering (interrupt_resume)
//
// DSH ACP has no native steer (one prompt in flight per session). When a user
// interjection (task_inputs.kind='steer') arrives while a run is active, the
// watcher below claims the pending steer row(s) for that run (`delivered`),
// then soft-cancels the current prompt through the existing cancel watch
// (runtime POST /v1/runs/{run_id}/cancel → session/cancel; the session stays
// resumable). The stage engine then calls `take_steer_deliveries` to turn the
// delivered rows into `applied` and starts the next attempt of the SAME stage
// on the SAME session with the steer text as feedback.
//
//   pending --(watcher + cancel sent)--> delivered --(take_steer_deliveries)--> applied
//   pending --(cancel unavailable)--> reverted to pending (stage-boundary fallback)
//
// Only `kind='steer'` rows are touched here; answer / retry / signoff_fix keep
// their existing stage-boundary semantics.
// ---------------------------------------------------------------------------
const STEER_POLL_MS: u64 = 120;
const STEER_CANCEL_GRACE_MS: u64 = 250;
const STEER_TEXT_MAX: usize = 200;

fn running_run_id(conn: &rusqlite::Connection, task_id: &str) -> Option<String> {
    // rowid breaks started_at ties deterministically in favour of the newest inserted run.
    // Only the stage-role run is steerable: subagent runs share task_id but have no cancel
    // channel in `state.cancels`; claiming a steer for a subagent run would cancel the main
    // stage run while `take_steer_deliveries(main_run_id)` returns nothing → task cancelled.
    q1(conn, "SELECT id FROM runs WHERE task_id=? AND status='running' AND role IN ('builder','reviewer','tester') ORDER BY started_at DESC, rowid DESC LIMIT 1", &[&task_id])
        .map(|r| s(&r, "id"))
        .filter(|id| !id.is_empty())
}

fn pending_steer_rows(conn: &rusqlite::Connection, task_id: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM task_inputs WHERE task_id=? AND status='pending' AND kind='steer' ORDER BY created_at, rowid", &[&task_id])
}

/// Claim all pending `kind='steer'` inputs for the task's currently running run.
/// Returns `(run_id, claimed_rows)`, or `None` when there is no running run or no
/// pending steer input. Claimed rows become `delivered` / `interrupt_resume` with the
/// target run id and delivery timestamp. Caller must hold the DB lock.
fn mark_steer_deliveries(conn: &rusqlite::Connection, task_id: &str, delivered_at: i64) -> Option<(String, Vec<Value>)> {
    let run_id = running_run_id(conn, task_id)?;
    let rows = pending_steer_rows(conn, task_id);
    if rows.is_empty() { return None; }
    let mut claimed = Vec::with_capacity(rows.len());
    for r in rows {
        let id = s(&r, "id");
        if id.is_empty() { continue; }
        let n = conn.execute(
            "UPDATE task_inputs SET status='delivered', mode='interrupt_resume', run_id=?, delivered_at=? WHERE id=? AND task_id=? AND status='pending' AND kind='steer'",
            rusqlite::params![run_id, delivered_at, id, task_id],
        ).unwrap_or(0);
        if n > 0 { claimed.push(r); }
    }
    if claimed.is_empty() { None } else { Some((run_id, claimed)) }
}

/// Undo `mark_steer_deliveries` when no cancel channel can be notified, so the input is
/// picked up at the next stage boundary exactly as before. Returns rows reverted.
fn revert_steer_deliveries(conn: &rusqlite::Connection, task_id: &str, ids: &[String]) -> usize {
    let mut n = 0;
    for id in ids {
        n += conn.execute(
            "UPDATE task_inputs SET status='pending', mode='', run_id=NULL, delivered_at=NULL WHERE id=? AND task_id=? AND status='delivered' AND mode='interrupt_resume'",
            rusqlite::params![id, task_id],
        ).unwrap_or(0);
    }
    n
}

/// Release every still-delivered `interrupt_resume` row for the task back to `pending`.
/// Used when a run ends in error: the stage engine's `take_steer_deliveries` path is not
/// reached on `Err`, so the input must fall back to the next stage boundary instead of
/// being stranded against a failed run id. Returns the reverted rows.
fn release_delivered_steers(conn: &rusqlite::Connection, task_id: &str) -> Vec<Value> {
    let rows = q(conn, "SELECT * FROM task_inputs WHERE task_id=? AND status='delivered' AND mode='interrupt_resume' ORDER BY created_at, rowid", &[&task_id]);
    if rows.is_empty() { return rows; }
    let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
    revert_steer_deliveries(conn, task_id, &ids);
    rows
}

/// Take inputs that were delivered to `run_id`: mark them `applied` (+ `applied_at`)
/// and return the rows ordered by arrival so the caller can build the next attempt's
/// prompt. `mode` / `run_id` / `delivered_at` stay on the row as audit evidence.
fn take_steer_deliveries_conn(conn: &rusqlite::Connection, task_id: &str, run_id: &str, applied_at: i64) -> Vec<Value> {
    let rows = q(conn, "SELECT * FROM task_inputs WHERE task_id=? AND run_id=? AND status='delivered' ORDER BY created_at, rowid", &[&task_id, &run_id]);
    for r in &rows {
        let _ = conn.execute("UPDATE task_inputs SET status='applied', applied_at=? WHERE id=? AND status='delivered'", rusqlite::params![applied_at, s(r, "id")]);
    }
    rows
}

pub(crate) fn take_steer_deliveries(state: &AppState, task_id: &str, run_id: &str) -> Vec<Value> {
    let conn = state.db.lock().unwrap();
    take_steer_deliveries_conn(&conn, task_id, run_id, now_ms())
}

/// Poll for pending `kind='steer'` inputs while a run is active. One interrupt per run:
/// exits after the first successful claim + cancel broadcast, or after reverting when no
/// cancel sender is available.
async fn steer_watcher(state: &AppState, tid: &str, stop: &AtomicBool) {
    loop {
        if stop.load(Ordering::Relaxed) { return; }
        let claimed = {
            let conn = state.db.lock().unwrap();
            mark_steer_deliveries(&conn, tid, now_ms())
        };
        if let Some((run_id, rows)) = claimed {
            let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
            let text = rows.iter().map(|r| s(r, "text")).filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n");
            // `run_agent` inserts the run row a few statements before registering the cancel
            // sender. Give the sender a brief grace period so that insertion race is not
            // misread as "no cancel channel". If the run is already finishing, run_agent_steerable
            // aborts this watcher at its sleep; the delivered rows are then recovered by
            // take_steer_deliveries at the stage boundary (no input lost).
            let mut sent = false;
            let mut waited = 0u64;
            loop {
                let sent_now = {
                    let guard = state.cancels.lock().unwrap();
                    guard.get(tid).map(|tx| tx.send(true).is_ok()).unwrap_or(false)
                };
                if sent_now { sent = true; break; }
                if waited >= STEER_CANCEL_GRACE_MS || stop.load(Ordering::Relaxed) { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
                waited += 25;
            }
            if !sent {
                let conn = state.db.lock().unwrap();
                revert_steer_deliveries(&conn, tid, &ids);
                add_event(&conn, tid, "steer_deferred",
                    &format!("用户插话暂未送达当前运行（取消通道不可用），将在阶段边界继续处理：{}", trunc_chars(&text, STEER_TEXT_MAX)),
                    Some(json!({"mode": "queue_next", "runId": run_id, "inputIds": ids})));
                return;
            }
            ev(state, tid, "steer_delivered",
                &format!("用户插话已送达当前运行（interrupt_resume）：{}", trunc_chars(&text, STEER_TEXT_MAX)),
                Some(json!({"mode": "interrupt_resume", "runId": run_id, "inputIds": ids})));
            return;
        }
        tokio::time::sleep(Duration::from_millis(STEER_POLL_MS)).await;
    }
}

/// `run_agent` + mid-run steer watcher (`interrupt_resume`). The return value is
/// identical to `run_agent`; the only extra side effects are task_inputs transitions
/// (`pending → delivered → applied`), task events (`steer_delivered` / `steer_deferred`),
/// and the cancel broadcast that soft-cancels the active ACP prompt.
pub async fn run_agent_steerable(state: &AppState, task: &Value, role: &str, prompt: String, input_kind: &str) -> Result<RunOutcome, String> {
    let tid = task_id(task);
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let st = state.clone();
        let tid = tid.clone();
        let stop = stop.clone();
        tokio::spawn(async move { steer_watcher(&st, &tid, &stop).await; })
    };
    let result = run_agent(state, task, role, prompt, input_kind).await;
    // Stop the watcher before returning so it cannot mutate task_inputs after the
    // caller has taken deliveries for this run. Awaiting makes shutdown deterministic.
    stop.store(true, Ordering::SeqCst);
    watcher.abort();
    let _ = watcher.await;
    if result.is_err() {
        // run_agent's Err branch returns before the stage engine can call
        // take_steer_deliveries. Revert any steer rows the watcher already claimed for
        // this failed run so they stay pending for the next stage boundary (never lost).
        let conn = state.db.lock().unwrap();
        let rows = release_delivered_steers(&conn, &tid);
        if !rows.is_empty() {
            let text = rows.iter().map(|r| s(r, "text")).filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n");
            let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
            let run_id = rows.first().map(|r| s(r, "run_id")).unwrap_or_default();
            add_event(&conn, &tid, "steer_deferred",
                &format!("运行失败，用户插话回退到阶段边界继续处理：{}", trunc_chars(&text, STEER_TEXT_MAX)),
                Some(json!({"mode": "queue_next", "runId": run_id, "inputIds": ids})));
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Pipeline
// ---------------------------------------------------------------------------
pub(crate) fn take_pending_inputs(state: &AppState, task_id: &str) -> Vec<Value> {
    let conn = state.db.lock().unwrap();
    let rows = q(&conn, "SELECT * FROM task_inputs WHERE task_id=? AND status='pending' ORDER BY created_at", &[&task_id]);
    for r in &rows { let _ = conn.execute("UPDATE task_inputs SET status='applied', applied_at=? WHERE id=?", rusqlite::params![now_ms(), s(r, "id")]); }
    rows
}
fn has_pending(conn: &rusqlite::Connection, task_id: &str) -> bool { q1(conn, "SELECT id FROM task_inputs WHERE task_id=? AND status='pending' LIMIT 1", &[&task_id]).is_some() }

pub(crate) fn set_status(state: &AppState, task_id: &str, status: &str, stage: &str) {
    let conn = state.db.lock().unwrap();
    let _ = conn.execute("UPDATE tasks SET status=?, stage=?, error=CASE WHEN ?='failed' THEN error ELSE NULL END, updated_at=? WHERE id=? AND status!='archived'", rusqlite::params![status, stage, status, now_ms(), task_id]);
    touch_task(&conn, task_id);
}

pub(crate) fn parse_verdict(text: &str) -> (bool, bool) {
    // Prefer the *last* explicit `VERDICT: PASS|FAIL` line (the contract says "单独一行").
    // Scanning the prose for the first occurrence mis-read table cells like
    // `… VERDICT fail closed …` as a FAIL verdict (T-2021 real run). A missing
    // verdict stays `explicit=false`; the stage engine fails closed on that, while
    // the legacy pipeline keeps its old heuristic for backwards compatibility.
    let mut found: Option<bool> = None;
    if let Ok(re) = regex::RegexBuilder::new(r"(?im)^\s*(?:[-*]\s*)?(?:\*\*)?VERDICT(?:\*\*)?\s*[:：]\s*(PASS|FAIL)\b").build() {
        for c in re.captures_iter(text) { found = Some(c.get(1).map(|m| m.as_str().eq_ignore_ascii_case("PASS")).unwrap_or(false)); }
    }
    if found.is_none() {
        if let Ok(re) = regex::RegexBuilder::new(r"VERDICT\s*[:：]\s*(PASS|FAIL)\b").case_insensitive(true).build() {
            for c in re.captures_iter(text) { found = Some(c.get(1).map(|m| m.as_str().eq_ignore_ascii_case("PASS")).unwrap_or(false)); }
        }
    }
    if let Some(p) = found { return (p, true); }
    let pass = !(text.to_uppercase().contains("FAIL") || text.contains("未通过") || text.contains("不通过") || text.contains("阻断"));
    (pass, false)
}

#[cfg(test)]
mod parse_verdict_tests {
    use super::parse_verdict;

    #[test]
    fn verdict_ignores_prose_mentions_and_uses_the_last_explicit_line() {
        let text = "| attempt 记录、显式 `VERDICT`、无 VERDICT fail closed | 满足 |\n\n非阻断建议：…\n\nVERDICT: PASS";
        assert_eq!(parse_verdict(text), (true, true));
    }

    #[test]
    fn verdict_takes_the_last_line_when_prose_has_an_earlier_explicit_one() {
        let text = "上次结论：\nVERDICT: FAIL\n修复后\nVERDICT: PASS\n";
        assert_eq!(parse_verdict(text), (true, true));
    }

    #[test]
    fn missing_verdict_is_not_explicit() {
        let (pass, explicit) = parse_verdict("整体看起来没问题，可以合并。");
        assert!(!explicit);
        assert!(pass); // legacy fallback preserved; stage engine treats !explicit as fail closed
    }
}

pub(crate) fn parse_needs_user(text: &str) -> Option<String> {
    let re = regex::RegexBuilder::new(r"NEEDS_USER\s*[:：]\s*(.+)").case_insensitive(true).build().ok()?;
    re.captures(text).and_then(|c| c.get(1)).map(|m| trunc_chars(m.as_str().trim(), 500))
}

/// Remove opencode-dcp context reminders from agent text. They are internal model instructions
/// ("MAX CONTEXT LIMIT REACHED…") injected by the DCP plugin, not part of the agent's answer.
pub(crate) fn strip_dcp_reminders(text: &str) -> String {
    let mut t = text.to_string();
    if let Ok(re) = regex::Regex::new(r"(?is)<dcp-system-reminder>.*?</dcp-system-reminder>\s*") { t = re.replace_all(&t, "").to_string(); }
    if let Some(i) = t.find("<dcp-system-reminder>") { t.truncate(i); }
    t.trim().to_string()
}

pub(crate) fn compact_text(text: &str, max: usize) -> String {
    let cleaned = strip_dcp_reminders(text);
    let t = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if chars_len(&t) > max { format!("{}…", trunc_chars(&t, max)) } else { t }
}

/// Clean DCP reminders that older versions persisted into stage / task summaries.
fn clean_stored_dcp_summaries(conn: &rusqlite::Connection) -> usize {
    let mut n = 0;
    for (table, col) in [("task_stages", "summary"), ("stage_attempts", "summary"), ("tasks", "builder_summary"), ("tasks", "review_summary"), ("tasks", "test_summary"), ("tasks", "plan_summary")] {
        let rows = q(conn, &format!("SELECT id, {} AS val FROM {} WHERE {} LIKE '%<dcp-system-reminder>%'", col, table, col), &[]);
        for r in rows {
            let clean = strip_dcp_reminders(&s(&r, "val"));
            let _ = conn.execute(&format!("UPDATE {} SET {}=? WHERE id=?", table, col), rusqlite::params![clean, s(&r, "id")]);
            n += 1;
        }
    }
    n
}

/// Keep `review-report.md` as the full review deliverable. The Reviewer now writes the full
/// report itself and returns only a concise delivery summary; if it did not write a fresh
/// report this run (older prompt / model without write access), fall back to saving the raw
/// final reply so the deliverable is never lost.
pub(crate) fn ensure_review_report(workspace: &str, code: &str, title: &str, output: &str, started_at: i64) -> bool {
    let path = Path::new(workspace).join("review-report.md");
    let meta = std::fs::metadata(&path).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
    // Keep the agent-written report only when it is fresh AND non-empty.
    if meta.as_ref().map(|m| m.len() > 0).unwrap_or(false) && mtime + 500 >= started_at { return true; }
    let report = format!("# Review 报告 · {}\n\n任务：{}\n\n{}\n", code, title, output);
    let _ = std::fs::write(&path, report);
    false
}

pub fn start_pipeline(state: AppState, task_id: String) {
    let mut active = state.active_tasks.lock().unwrap();
    if active.contains(&task_id) { return; }
    active.insert(task_id.clone());
    drop(active);
    let st = state.clone();
    let tid = task_id.clone();
    tokio::spawn(async move {
        let res = process_task_inner(&st, &tid).await;
        if let Err(e) = res {
            let fresh = { let conn = st.db.lock().unwrap(); get_task(&conn, &tid) };
            if let Some(f) = fresh {
                if s(&f, "status") == "cancelled" { finish_cancelled(&st, &tid).await; }
                else { eprintln!("[pipeline error] {} {}", tid, e); finish_failed(&st, &f, &e).await; }
            }
        }
        st.active_tasks.lock().unwrap().remove(&tid);
    });
}

/// Apply the resolved auto workflow (semantic → project default → keyword fallback) to a
/// task whose `workflow_source` is still `auto`: pins the workflow snapshot, updates the
/// source/reason/confidence columns and appends the audit event. Returns the applied choice
/// when the task row was updated (another writer may have switched the source meanwhile).
pub(crate) fn apply_auto_workflow_decision(
    conn: &rusqlite::Connection,
    cfg: &Config,
    gid: &str,
    task_id: &str,
    keyword_wf: &str,
    project: &Value,
    semantic: Result<(&str, f64, &str), &str>,
) -> Option<crate::routing::AutoWorkflowChoice> {
    let project_default = s(project, "defaultWorkflow");
    let project_name = s(project, "name");
    let choice = crate::routing::resolve_auto_workflow(semantic, &project_default, &project_name, keyword_wf);
    let snapshot = crate::workflows::snapshot_for_new_task(conn, cfg, gid, &choice.workflow);
    let n = conn.execute(
        "UPDATE tasks SET workflow=?, workflow_config=?, workflow_source=?, workflow_reason=?, workflow_confidence=?, updated_at=? WHERE id=? AND workflow_source='auto'",
        rusqlite::params![choice.workflow, snapshot, choice.source, choice.reason, choice.confidence, now_ms(), task_id],
    ).unwrap_or(0);
    if n == 0 { return None; }
    let text = match choice.source {
        "semantic" => format!("主 Agent 语义识别工作流 → {}（{}）", choice.workflow, choice.reason),
        "project-default" => format!("按项目默认工作流 → {}（{}）", choice.workflow, if project_name.is_empty() { "项目" } else { project_name.as_str() }),
        _ => format!("自动识别兜底：语义分类不可用 → {}（关键词规则）", choice.workflow),
    };
    add_event(conn, task_id, "workflow_classified", &text, Some(json!({
        "workflow": choice.workflow, "source": choice.source, "reason": choice.reason,
        "confidence": choice.confidence, "keywordWorkflow": keyword_wf,
        "projectDefaultWorkflow": project_default,
    })));
    Some(choice)
}

async fn process_task_inner(state: &AppState, task_id: &str) -> Result<(), String> {
    let mut task = get_task(&state.db.lock().unwrap(), task_id).ok_or("任务不存在")?;
    if s(&task, "status") == "archived" { return Ok(()); }
    // Project classification for tasks not resolved by explicit choice/repo/keyword at creation
    // (panel-created tasks). Runs before workflow selection so a project's
    // e2e mode / default repos are in place before the first stage. The project's default
    // workflow is NOT pinned here: workflow selection below applies it only as a fallback.
    if s(&task, "project_source") == "pending" {
        let gid = { let conn = state.db.lock().unwrap(); task_gid(&task, &conn, &state.cfg) };
        let prompt = s(&task, "prompt");
        let decision = crate::projects::classify_project_semantic(state, &gid, &prompt).await;
        let conn = state.db.lock().unwrap();
        match decision {
            Ok(d) => {
                let pid = s(&d, "projectId");
                let conf = d.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if !pid.is_empty() && conf >= 0.5 {
                    if let Some(p) = crate::projects::get_project(&conn, &gid, &pid) {
                        if crate::projects::apply_project_to_task(&conn, task_id, &p, "semantic").is_ok() {
                            add_event(&conn, task_id, "project_classified", &format!("任务归属项目：{}（主 Agent 语义识别）", s(&p, "name")), Some(json!({"projectId": pid, "project": s(&p, "name"), "source": "semantic", "confidence": conf, "reason": s(&d, "reason"), "e2eMode": s(&p, "e2eMode")})));
                        }
                    }
                } else {
                    let _ = conn.execute("UPDATE tasks SET project_source='unassigned', updated_at=? WHERE id=? AND project_source='pending'", rusqlite::params![now_ms(), task_id]);
                    let reason = s(&d, "reason");
                    add_event(&conn, task_id, "project_classified", &format!("未识别到所属项目（{}）；可在任务详情手动指定", if reason.is_empty() { "无明确匹配" } else { reason.as_str() }), Some(json!({"projectId": "", "source": "unassigned", "confidence": conf, "reason": reason})));
                }
            }
            Err(e) => {
                let _ = conn.execute("UPDATE tasks SET project_source='unassigned', updated_at=? WHERE id=? AND project_source='pending'", rusqlite::params![now_ms(), task_id]);
                add_event(&conn, task_id, "project_classified", &format!("项目自动识别不可用：{}；可在任务详情手动指定项目", trunc_chars(&e, 160)), Some(json!({"projectId": "", "source": "unassigned"})));
            }
        }
        drop(conn);
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
    }
    // Auto workflow selection is semantic-first. `create_task` already pinned the keyword
    // fallback snapshot so a task is always executable; here (all creation paths converge)
    // the group's Main Agent re-reads the prompt semantically and may switch the workflow
    // (e.g. "找一下这个指标上报的代码位置" → answer, not standard).
    //
    // A project's default workflow is a fallback, never an override: if semantic returns a
    // specific type (answer / review / doc / dev) it wins; if semantic returns `standard`
    // (generic / uncertain) or the classifier fails, the project default applies; keyword
    // rules stay the last resort when classifier failed and no project default exists.
    // Explicit user choices are untouched.
    if s(&task, "workflow_source") == "auto" {
        let gid = { let conn = state.db.lock().unwrap(); task_gid(&task, &conn, &state.cfg) };
        let prompt = s(&task, "prompt");
        let keyword_wf = s(&task, "workflow");
        let project = crate::projects::snapshot_of_task(&task);
        let semantic = match crate::routing::classify_workflow_semantic(state, &gid, &prompt).await {
            Ok(d) => Ok((s(&d, "workflow"), d.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.75), s(&d, "reason"))),
            Err(e) => Err(e),
        };
        let conn = state.db.lock().unwrap();
        let _ = apply_auto_workflow_decision(
            &conn, &state.cfg, &gid, task_id, &keyword_wf, &project,
            semantic.as_ref().map(|(w, c, r)| (w.as_str(), *c, r.as_str())).map_err(|e| e.as_str()),
        );
        drop(conn);
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
    }
    // reconcile its requirement type with the now-final workflow (best effort, async).
    // Stage engine v1 (new tasks): execute the task's pinned workflow canvas as a
    // stage plan. Tasks created before the engine marker keep the legacy pipeline.
    let wf_early = { let conn = state.db.lock().unwrap(); crate::workflows::workflow_for_task(&conn, &state.cfg, &task) };
    if crate::stage_engine::is_stage_engine(&wf_early) {
        return crate::stage_engine::process(state, task_id).await;
    }
    {
        let conn = state.db.lock().unwrap();
        if ["done", "awaiting_signoff", "archived"].contains(&s(&task, "status").as_str()) && !has_pending(&conn, task_id) { return Ok(()); }
    }
    // Effective gates come from the task's creation-time workflow snapshot (legacy
    // tasks without a snapshot resolve the group's current workflow config).
    let wf_spec = { let conn = state.db.lock().unwrap(); crate::workflows::workflow_for_task(&conn, &state.cfg, &task) };
    let wf_gates = wf_spec.get("gates").cloned().unwrap_or(Value::Null);
    let reviewer_on = wf_gates.get("reviewer").and_then(|v| v.as_bool()).unwrap_or(true);
    let tester_on = wf_gates.get("tester").and_then(|v| v.as_bool()).unwrap_or(true);
    let max_review_rounds = wf_gates.get("maxReviewRounds").and_then(|v| v.as_i64()).unwrap_or(2);
    let max_test_rounds = wf_gates.get("maxTestRounds").and_then(|v| v.as_i64()).unwrap_or(1);
    let mut wf = { let w = s(&task, "workflow"); if w.is_empty() { "standard".to_string() } else { w } };
    let pending0 = take_pending_inputs(state, task_id);

    // ---- Workflow: review-only (Reviewer writes review-report.md; no Builder/Tester) ----
    if wf == "review" {
        set_status(state, task_id, "reviewing", "reviewer");
        let fb = pending0.iter().filter(|i| !s(i, "text").trim().is_empty()).map(|i| s(i, "text")).collect::<Vec<_>>().join("\n");
        let prompt = { let conn = state.db.lock().unwrap(); let (_ins, ctx) = role_prompt_args(&conn, &task, "reviewer");
            if fb.trim().is_empty() { reviewer_only_prompt(&task, &ctx) } else { reviewer_only_rework_prompt(&task, &fb, &ctx) } };
        let rv = run_agent(state, &task, "reviewer", prompt, "review_only").await?;
        if rv.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        let review_summary = compact_text(&rv.output, 1600);
        let summary = format_delivery_summary(&rv.output, 900);
        let started_at = { let conn = state.db.lock().unwrap(); q1(&conn, "SELECT started_at FROM runs WHERE id=?", &[&rv.run_id]).and_then(|r| r.get("started_at").and_then(|v| v.as_i64())).unwrap_or(0) };
        let report_kept = ensure_review_report(&s(&task, "workspace"), &s(&task, "code"), &s(&task, "title"), &rv.output, started_at);
        { let conn = state.db.lock().unwrap();
          let _ = conn.execute("UPDATE tasks SET review_summary=?, review_round=1, builder_summary=? WHERE id=?", rusqlite::params![review_summary, summary, task_id]);
          add_event(&conn, task_id, "review_result", "Reviewer 评审完成（仅 Reviewer 工作流，输出 review-report.md）", Some(json!({"runId": rv.run_id, "round": 0, "workflow": "review"}))); }
        if !report_kept { let conn = state.db.lock().unwrap(); add_event(&conn, task_id, "review_report_fallback", "Reviewer 未写出新的 review-report.md，已用最终回复落盘（降级）", Some(json!({"runId": rv.run_id}))); }
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        sync_artifacts(state, task_id);
        finish_delivered(state, &task).await;
        return Ok(());
    }

    // ---- Workflow: dev = 方案(Builder) → 方案审核(Reviewer, FAIL→方案返工) → 开发(Builder) → Code Review/验收（继续走下方标准循环）----
    if wf == "dev" && s(&task, "status") == "queued" && reviewer_on {
        let mut plan_round = task.get("plan_round").and_then(|v| v.as_i64()).unwrap_or(0);
        let mut plan_prev = String::new();
        let mut passed = false;
        while plan_round < 2 {
            set_status(state, task_id, "building", "plan");
            let prompt = { let conn = state.db.lock().unwrap(); let (_ins, ctx) = role_prompt_args(&conn, &task, "builder");
                if plan_round == 0 { builder_plan_prompt(&task, &ctx) } else { builder_plan_fix_prompt(&task, &plan_prev, &ctx) } };
            let pr = run_agent(state, &task, "builder", prompt, if plan_round == 0 { "plan" } else { "plan_fix" }).await?;
            if pr.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
            sync_artifacts(state, task_id);
            set_status(state, task_id, "reviewing", "plan_review");
            let prompt = { let conn = state.db.lock().unwrap(); let (_ins, ctx) = role_prompt_args(&conn, &task, "reviewer");
                reviewer_plan_prompt(&task, plan_round, if plan_round > 0 { Some(plan_prev.as_str()) } else { None }, &ctx) };
            let rv = run_agent(state, &task, "reviewer", prompt, "plan_review").await?;
            if rv.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
            let (pass, _explicit) = parse_verdict(&rv.output);
            let summary = compact_text(&rv.output, 1200);
            plan_round += 1;
            { let conn = state.db.lock().unwrap();
              let _ = conn.execute("UPDATE tasks SET plan_round=?, plan_summary=? WHERE id=?", rusqlite::params![plan_round, summary, task_id]);
              add_event(&conn, task_id, "plan_result", &format!("方案审核 {}（第 {} 轮）", if pass { "PASS" } else { "FAIL" }, plan_round), Some(json!({"runId": rv.run_id, "pass": pass, "round": plan_round - 1, "workflow": "dev"}))); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
            if pass { passed = true; break; }
            plan_prev = summary;
            if plan_round >= 2 { finish_failed(state, &task, &format!("开发方案连续 {} 轮未通过审核：{}", plan_round, trunc_chars(&plan_prev, 300))).await; return Ok(()); }
        }
        if !passed { finish_failed(state, &task, "开发方案未通过审核").await; return Ok(()); }
        // Implementation after the plan is approved.
        set_status(state, task_id, "building", "develop");
        let prompt = { let conn = state.db.lock().unwrap(); let (_ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_implement_prompt(&task, &ctx) };
        let im = run_agent(state, &task, "builder", prompt, "develop").await?;
        if im.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        let bs_raw = last_builder_output(&state.db.lock().unwrap(), task_id);
        let bs = format_delivery_summary(&bs_raw, 900);
        { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![bs, task_id]); }
        task["builder_summary"] = json!(bs);
        sync_artifacts(state, task_id);
        set_status(state, task_id, "building", "building");
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        if let Some(needs) = parse_needs_user(&bs_raw) {
            finish_needs_input(state, &task, &needs).await;
            return Ok(());
        }
        // fall through to Reviewer code-review → Tester loop below (Phase 0 skipped: status is building)
    }

    // Phase 0: initial build or Builder follow-up.
    if ["queued", "failed", "needs_input", "awaiting_signoff"].contains(&s(&task, "status").as_str()) {
        let status = s(&task, "status");
        if status == "queued" {
            set_status(state, task_id, "building", "builder");
            let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_initial(&task, &ins, &ctx) };
            let r = run_agent(state, &task, "builder", prompt, "initial").await?;
            if r.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            if !r.ok { return Err("Builder 运行未成功".into()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        } else if !pending0.is_empty() || status == "failed" || status == "needs_input" {
            set_status(state, task_id, "building", "builder");
            let text = if pending0.is_empty() { "请继续处理该任务。".to_string() } else {
                pending0.iter().map(|i| { let kind = s(i, "kind"); let label = if kind == "signoff_fix" { "用户修改要求" } else if kind == "retry" { "重试" } else { "用户补充" }; format!("【{}】{}", label, s(i, "text")) }).collect::<Vec<_>>().join("\n")
            };
            let ik = pending0.first().map(|i| s(i, "kind")).unwrap_or_else(|| "retry".into());
            let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_followup(&task, &ik, &text, &ins, &ctx) };
            let r = run_agent(state, &task, "builder", prompt, &ik).await?;
            if r.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        } else { return Ok(()); }
    } else if !pending0.is_empty() {
        set_status(state, task_id, "building", "builder");
        let text = pending0.iter().map(|i| format!("【用户补充】{}", s(i, "text"))).collect::<Vec<_>>().join("\n");
        let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_followup(&task, "steer", &text, &ins, &ctx) };
        let r = run_agent(state, &task, "builder", prompt, "steer").await?;
        if r.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
    }

    task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
    let bsum_raw = last_builder_output(&state.db.lock().unwrap(), task_id);
    let bsum = format_delivery_summary(&bsum_raw, 900);
    { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![bsum, task_id]); }
    task["builder_summary"] = json!(bsum);
    sync_artifacts(state, task_id);
    if let Some(needs) = parse_needs_user(&bsum_raw) {
        finish_needs_input(state, &task, &needs).await;
        return Ok(());
    }
    if wf == "answer" && !reviewer_on && !tester_on {
        finish_delivered(state, &task).await;
        return Ok(());
    }
    if !["cancelled", "done", "archived"].contains(&s(&task, "status").as_str()) { set_status(state, task_id, "building", "builder"); }

    let mut rounds = 0;
    while rounds < 10 {
        rounds += 1;
        task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
        let status = s(&task, "status");
        if ["cancelled", "done", "failed", "archived"].contains(&status.as_str()) { return Ok(()); }

        // Late inputs during review/test → Builder follow-up.
        let late = take_pending_inputs(state, task_id);
        if !late.is_empty() {
            set_status(state, task_id, "building", "builder");
            let text = late.iter().map(|i| { let k = s(i, "kind"); format!("【{}】{}", if k == "signoff_fix" { "用户修改要求" } else { "用户补充" }, s(i, "text")) }).collect::<Vec<_>>().join("\n");
            let ik = s(&late[0], "kind");
            let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_followup(&task, &ik, &text, &ins, &ctx) };
            let r = run_agent(state, &task, "builder", prompt, &ik).await?;
            if r.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
            let bs = format_delivery_summary(&last_builder_output(&state.db.lock().unwrap(), task_id), 900);
            { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![bs, task_id]); }
            task["builder_summary"] = json!(bs);
            sync_artifacts(state, task_id);
            continue;
        }

        // Reviewer
        if reviewer_on {
            set_status(state, task_id, "reviewing", "reviewer");
            let round = task.get("review_round").and_then(|v| v.as_i64()).unwrap_or(0);
            let files = deliverable_paths(state, task_id);
            let prev = { let rs = s(&task, "review_summary"); if round > 0 && !rs.is_empty() { Some(rs) } else { None } };
            let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "reviewer"); reviewer_prompt(&task, round, &files, prev.as_deref(), &ins, &ctx) };
            let rv = run_agent(state, &task, "reviewer", prompt, if round > 0 { "recheck" } else { "review" }).await?;
            if rv.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
            let (pass, explicit) = parse_verdict(&rv.output);
            let summary = compact_text(&rv.output, 1200);
            { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET review_summary=?, review_round=? WHERE id=?", rusqlite::params![summary, round + 1, task_id]);
              add_event(&conn, task_id, "review_result", &format!("Reviewer {}{}", if pass { "PASS" } else { "FAIL" }, if explicit { "" } else { "（未显式给出 VERDICT，按无阻断处理）" }), Some(json!({"runId": rv.run_id, "pass": pass, "round": round}))); }
            task["review_summary"] = json!(summary); task["review_round"] = json!(round + 1);
            if !pass {
                let maxr = max_review_rounds;
                if round + 1 > maxr { finish_failed(state, &task, &format!("Reviewer 连续 {} 轮未通过：{}", round + 1, trunc_chars(&summary, 300))).await; return Ok(()); }
                set_status(state, task_id, "building", "builder");
                let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_followup(&task, "review_fix", &summary, &ins, &ctx) };
                let r = run_agent(state, &task, "builder", prompt, "review_fix").await?;
                if r.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
                task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
                let bs = format_delivery_summary(&last_builder_output(&state.db.lock().unwrap(), task_id), 900);
                { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![bs, task_id]); }
                task["builder_summary"] = json!(bs);
                sync_artifacts(state, task_id);
                continue;
            }
        }

        // Tester — 由工作流门禁决定（standard/dev 默认开启，doc/answer 默认关闭）
        if tester_on {
            let late2 = take_pending_inputs(state, task_id);
            if !late2.is_empty() { continue; }
            set_status(state, task_id, "testing", "tester");
            let round = task.get("test_round").and_then(|v| v.as_i64()).unwrap_or(0);
            let files = deliverable_paths(state, task_id);
            let prev = { let ts = s(&task, "test_summary"); if round > 0 && !ts.is_empty() { Some(ts) } else { None } };
            let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "tester"); tester_prompt(&task, round, &files, prev.as_deref(), &ins, &ctx) };
            let tester_start = now_ms();
            let tv = run_agent(state, &task, "tester", prompt, if round > 0 { "retest" } else { "test" }).await?;
            if tv.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
            task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
            let (text_pass, text_explicit) = parse_verdict(&tv.output);
            // v0.5: structured E2E gate. A report wins over free-text VERDICT; a profile without a
            // report fails; only tasks with neither keep the legacy text heuristic.
            let gate = crate::verify::gate_after_tester(&s(&task, "workspace"), tester_start, text_pass, text_explicit);
            let pass = gate.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
            let gate_source = gate.get("source").and_then(|v| v.as_str()).unwrap_or("verdict-text").to_string();
            let summary = if gate_source == "verdict-text" { compact_text(&tv.output, 1200) } else { crate::verify::gate_feedback(&gate) };
            let event_text = if gate_source == "verdict-text" {
                format!("Tester {}{}", if pass { "PASS" } else { "FAIL" }, if text_explicit { "" } else { "（未显式给出 VERDICT，按无阻断处理）" })
            } else {
                format!("Tester {}（E2E 报告门禁 · {}）", if pass { "PASS" } else { "FAIL" }, gate.get("verdict").and_then(|v| v.as_str()).unwrap_or(""))
            };
            let mut gate_meta = gate.clone();
            if let Some(o) = gate_meta.as_object_mut() { o.remove("report"); }
            { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET test_summary=?, test_round=? WHERE id=?", rusqlite::params![summary, round + 1, task_id]);
              add_event(&conn, task_id, "test_result", &event_text, Some(json!({"runId": tv.run_id, "pass": pass, "round": round, "source": gate_source, "gate": gate_meta}))); }
            task["test_summary"] = json!(summary); task["test_round"] = json!(round + 1);
            if !pass {
                if gate.get("verdict").and_then(|v| v.as_str()) == Some("BLOCKED") {
                    // Environment/external dependency blocked is not a product defect: never send it to Builder for rework.
                    let msg = format!("Tester 端到端验证被环境/外部依赖阻塞（BLOCKED），未交由 Builder 返工。请修复环境后重试。\n{}", trunc_chars(&summary, 700));
                    finish_failed(state, &task, &msg).await;
                    return Ok(());
                }
                let maxt = max_test_rounds;
                if round + 1 > maxt { finish_failed(state, &task, &format!("Tester 连续 {} 轮未通过：{}", round + 1, trunc_chars(&summary, 300))).await; return Ok(()); }
                set_status(state, task_id, "building", "builder");
                let prompt = { let conn = state.db.lock().unwrap(); let (ins, ctx) = role_prompt_args(&conn, &task, "builder"); builder_followup(&task, "test_fix", &summary, &ins, &ctx) };
                let r = run_agent(state, &task, "builder", prompt, "test_fix").await?;
                if r.cancelled { finish_cancelled(state, task_id).await; return Ok(()); }
                task = get_task(&state.db.lock().unwrap(), task_id).unwrap_or(task);
                let bs = format_delivery_summary(&last_builder_output(&state.db.lock().unwrap(), task_id), 900);
                { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![bs, task_id]); }
                task["builder_summary"] = json!(bs);
                sync_artifacts(state, task_id);
                continue;
            }
        }

        let late3 = take_pending_inputs(state, task_id);
        if !late3.is_empty() { continue; }
        finish_delivered(state, &task).await;
        return Ok(());
    }
    finish_failed(state, &task, "超过最大返工循环次数").await;
    Ok(())
}

/// Archive a task: it becomes a read-only historical record. Any in-flight pipeline is
/// cancelled and awaited, active verify environments are stopped, pending inputs are
/// discarded, open questions are closed, active sessions are archived, and any unfinished
/// stage/attempt is marked cancelled. Runs, events, sessions and artifacts are
/// all retained for audit. The operation is idempotent and irreversible (there is no
/// unarchive path by design: an archived task must never execute again).
fn persist_archive_transition(conn: &rusqlite::Connection, tid: &str, ts: i64, from: &str, via: &str) -> Result<Value, String> {
    // Close any open questions so they never surface as todos; keep them in history.
    let _ = conn.execute("UPDATE decision_requests SET status='answered', answer=?, answered_at=? WHERE task_id=? AND status='open'",
        rusqlite::params!["任务已归档，不再继续处理", ts, tid]);
    // Pending/steering inputs will never be applied.
    let _ = conn.execute("UPDATE task_inputs SET status='discarded', applied_at=? WHERE task_id=? AND status IN ('pending','delivered')",
        rusqlite::params![ts, tid]);
    // Unfinished stages/attempts are cancelled, not left looking "running" in the UI.
    let _ = conn.execute("UPDATE task_stages SET status='cancelled', ended_at=COALESCE(ended_at, ?) WHERE task_id=? AND status='running'",
        rusqlite::params![ts, tid]);
    let _ = conn.execute("UPDATE stage_attempts SET status='cancelled', ended_at=COALESCE(ended_at, ?) WHERE task_id=? AND status='running'",
        rusqlite::params![ts, tid]);
    // Defensive: a crash/stale test fixture may leave a run row "running"; an archived task
    // must never appear to have an active run. Completed history stays untouched.
    let _ = conn.execute("UPDATE runs SET status='cancelled', ended_at=COALESCE(ended_at, ?), stop_reason=CASE WHEN COALESCE(stop_reason,'')='' THEN 'task archived' ELSE stop_reason END WHERE task_id=? AND status='running'",
        rusqlite::params![ts, tid]);
    // No session may remain active for an archived task.
    let _ = conn.execute("UPDATE sessions SET status='archived', last_active_at=?, handoff_reason=COALESCE(NULLIF(handoff_reason,''), '任务已归档') WHERE task_id=? AND status='active'",
        rusqlite::params![ts, tid]);
    let changed = conn.execute(
        "UPDATE tasks SET status='archived', archived_at=?, archived_from_status=?, updated_at=? WHERE id=? AND status!='archived'",
        rusqlite::params![ts, from, ts, tid],
    ).map_err(|e| e.to_string())?;
    if changed == 0 { return get_task(conn, tid).ok_or_else(|| "任务不存在".to_string()); }
    let (event_text, event_meta) = if via == "auto" {
        (format!("自动归档（归档前：{}）；已签收 / 已停止超过保留期限，仅保留过程记录与交付物，不可再继续执行", crate::routing::status_label(from)),
         json!({"archivedAt": ts, "fromStatus": from, "via": "auto"}))
    } else {
        (format!("任务已归档（归档前：{}）；仅保留过程记录与交付物，不可再继续执行", crate::routing::status_label(from)),
         json!({"archivedAt": ts, "fromStatus": from, "via": "panel"}))
    };
    add_event(conn, tid, "archived", &event_text, Some(event_meta));
    get_task(conn, tid).ok_or_else(|| "任务不存在".to_string())
}

pub async fn archive_task(state: &AppState, id_or_code: &str) -> Result<Value, String> {
    // Serialize with workflow changes so two lifecycle mutations cannot race on one task.
    let _guard = state.workflow_change_lock.lock().await;
    let task = { let conn = state.db.lock().unwrap(); get_task(&conn, id_or_code).ok_or("任务不存在")? };
    let tid = task_id(&task);
    if s(&task, "status") == "archived" { return Ok(task); }
    let original_status = s(&task, "status");

    // 1) If the task is still running/queued, stop it through the normal cancel path and wait
    //    until the pipeline has actually exited before writing the terminal archive state.
    let active = state.active_tasks.lock().unwrap().contains(&tid)
        || ["queued", "building", "reviewing", "testing"].contains(&original_status.as_str());
    if active {
        {
            let conn = state.db.lock().unwrap();
            let _ = conn.execute("UPDATE tasks SET status='cancelled', stage='cancelled', updated_at=? WHERE id=? AND status!='archived'", rusqlite::params![now_ms(), tid]);
            add_event(&conn, &tid, "archive_cancel", "归档任务：先停止当前运行，再转为只读记录", Some(json!({"fromStatus": original_status})));
        }
        if let Some(tx) = state.cancels.lock().unwrap().get(&tid) { let _ = tx.send(true); }
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.active_tasks.lock().unwrap().contains(&tid) {
            if Instant::now() >= deadline { return Err("当前运行仍在停止中，请稍后重试归档".into()); }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }

    // 2) Best-effort stop any manual verification environments so nothing keeps executing.
    let env_ids: Vec<String> = {
        let conn = state.db.lock().unwrap();
        q(&conn, "SELECT id FROM verify_envs WHERE task_id=? AND status IN ('starting','ready','degraded')", &[&tid])
            .iter().map(|r| s(r, "id")).collect()
    };
    for eid in env_ids { let _ = crate::verify::stop_env(state, &tid, &eid).await; }

    // 3) Capture whatever deliverables the workspace already contains so the archive keeps
    //    its process record even when it was archived mid-flight.
    capture_artifacts_for_archive(state, &tid);

    let ts = now_ms();
    let fresh = {
        let conn = state.db.lock().unwrap();
        let current = get_task(&conn, &tid).ok_or("任务不存在")?;
        if s(&current, "status") == "archived" { return Ok(current); }
        let cur_status = s(&current, "status");
        let from = if cur_status == "cancelled" && active { original_status.clone() } else { cur_status.clone() };
        persist_archive_transition(&conn, &tid, ts, &from, "panel")?
    };
    Ok(fresh)
}

/// Default retention period for terminal tasks (per-workspace override in
/// `groups.auto_archive_days`, configurable in 工作空间设置): done/cancelled older than
/// 7 days are automatically moved to the archived (read-only) state.
pub const AUTO_ARCHIVE_DAYS_DEFAULT: i64 = 7;
const AUTO_ARCHIVE_DAY_MS: i64 = 24 * 60 * 60 * 1000;
const AUTO_ARCHIVE_INTERVAL_MS: u64 = 60 * 60 * 1000;

/// Optional test/ops override for the retention window. When unset, each workspace's
/// `auto_archive_days` setting decides its own retention period.
fn auto_archive_after_override_ms() -> Option<i64> {
    std::env::var("PUCK_AUTO_ARCHIVE_AFTER_MS").ok().and_then(|v| v.trim().parse::<i64>().ok()).filter(|v| *v > 0)
}

fn auto_archive_interval_ms() -> u64 {
    std::env::var("PUCK_AUTO_ARCHIVE_INTERVAL_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(AUTO_ARCHIVE_INTERVAL_MS)
}

/// Candidate terminal tasks whose time in the done/cancelled state is strictly older than
/// `after_ms`: done uses signed_at (fallback updated_at); cancelled uses updated_at.
fn auto_archive_candidates(conn: &rusqlite::Connection, now: i64, after_ms: i64) -> Vec<Value> {
    let cutoff = now.saturating_sub(after_ms.max(0));
    q(conn, "SELECT id, code, status FROM tasks WHERE status IN ('done','cancelled') AND (CASE status WHEN 'done' THEN COALESCE(signed_at, updated_at) ELSE updated_at END) < ? ORDER BY updated_at ASC, id ASC", &[&cutoff])
}

/// Same candidate rule, scoped to one workspace with that workspace's retention window.
fn auto_archive_candidates_in_group(conn: &rusqlite::Connection, now: i64, after_ms: i64, gid: &str) -> Vec<Value> {
    let cutoff = now.saturating_sub(after_ms.max(0));
    q(conn, "SELECT id, code, status FROM tasks WHERE group_id=? AND status IN ('done','cancelled') AND (CASE status WHEN 'done' THEN COALESCE(signed_at, updated_at) ELSE updated_at END) < ? ORDER BY updated_at ASC, id ASC", &[&gid, &cutoff])
}

/// Archive all eligible done/cancelled tasks in one DB transaction-like sweep. Used by the
/// periodic background job (fixed-window test helper) and directly testable in memory.
pub(crate) fn auto_archive_stale_conn(conn: &rusqlite::Connection, now: i64, after_ms: i64) -> Vec<String> {
    let mut archived = vec![];
    let rows = auto_archive_candidates(conn, now, after_ms);
    archive_candidate_rows(conn, rows, now, &mut archived);
    archived
}

fn archive_candidate_rows(conn: &rusqlite::Connection, rows: Vec<Value>, now: i64, archived: &mut Vec<String>) {
    for r in rows {
        let tid = s(&r, "id");
        let from = s(&r, "status");
        if persist_archive_transition(conn, &tid, now, &from, "auto").is_ok() {
            archived.push(s(&r, "code"));
        }
    }
}

/// Per-workspace sweep: each group uses its configured `auto_archive_days` (1–365,
/// default 7) unless an explicit override is provided (tests / ops).
pub(crate) fn auto_archive_grouped_conn(conn: &rusqlite::Connection, now: i64, override_ms: Option<i64>) -> Vec<String> {
    let mut archived = vec![];
    for g in q(conn, "SELECT id, auto_archive_days FROM groups ORDER BY created_at, id", &[]) {
        let gid = s(&g, "id");
        let days = g.get("auto_archive_days").and_then(|v| v.as_i64()).filter(|d| (1..=365).contains(d)).unwrap_or(AUTO_ARCHIVE_DAYS_DEFAULT);
        let after_ms = override_ms.unwrap_or(days * AUTO_ARCHIVE_DAY_MS);
        let rows = auto_archive_candidates_in_group(conn, now, after_ms, &gid);
        archive_candidate_rows(conn, rows, now, &mut archived);
    }
    archived
}

/// Periodic auto-archive sweep: runs immediately at startup, then every hour by default.
/// `PUCK_AUTO_ARCHIVE_AFTER_MS` (optional fixed-window override) and
/// `PUCK_AUTO_ARCHIVE_INTERVAL_MS` allow tests to shorten the sweep interval; production
/// retention comes from each workspace's 自动归档周期 setting.
pub fn auto_archive_stale(state: &AppState, now: i64, override_ms: Option<i64>) -> Vec<String> {
    let conn = state.db.lock().unwrap();
    match override_ms {
        Some(ms) => auto_archive_stale_conn(&conn, now, ms),
        None => auto_archive_grouped_conn(&conn, now, None),
    }
}

pub fn init_auto_archiver(state: &AppState) {
    let st = state.clone();
    let override_ms = auto_archive_after_override_ms();
    let interval_ms = auto_archive_interval_ms();
    tokio::spawn(async move {
        loop {
            let archived = auto_archive_stale(&st, now_ms(), override_ms);
            if !archived.is_empty() {
                if let Some(ms) = override_ms {
                    eprintln!("[auto-archive] archived {} task(s) older than {}ms: {}", archived.len(), ms, archived.join(", "));
                } else {
                    eprintln!("[auto-archive] archived {} task(s) per workspace retention: {}", archived.len(), archived.join(", "));
                }
            }
            tokio::time::sleep(Duration::from_millis(interval_ms.max(50))).await;
        }
    });
}

/// Change a task's workflow type at the user's request.
///
/// If a run/pipeline is active for the task, it is cancelled first (status → cancelled +
/// cancel watch → wait until the pipeline has actually exited). Then the task is reset for
/// the new workflow: open decisions are closed, the old stage plan / attempts / deliverable
/// requirements are dropped (run and event history is kept), active Agent sessions are
/// archived so the restarted pipeline must create **new sessions**, and a fresh pipeline is
/// started → **new runs** under the new workflow snapshot.
pub(crate) fn workflow_type_label(id: &str) -> String {
    match id {
        "standard" => "标准交付",
        "dev" => "开发",
        "review" => "评审 / 巡检",
        "doc" => "文档 / 方案 / 操作",
        "answer" => "快速问答 / 调研",
        "diagnose" => "定位 / 排查",
        other => other,
    }.to_string()
}

pub async fn change_task_workflow(state: &AppState, id_or_code: &str, new_workflow: &str) -> Result<Value, String> {
    let new_wf = new_workflow.trim().to_lowercase();
    if !crate::workflows::is_editable(&new_wf) { return Err(format!("未知任务类型：{}", new_workflow)); }
    let _guard = state.workflow_change_lock.lock().await;
    let task = { let conn = state.db.lock().unwrap(); get_task(&conn, id_or_code).ok_or("任务不存在")? };
    let tid = task_id(&task);
    if s(&task, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不可修改任务类型或继续执行".into()); }
    let old_wf = { let w = s(&task, "workflow"); if w.is_empty() { "standard".to_string() } else { w } };
    if old_wf == new_wf { return Err("当前已是该任务类型".into()); }
    let gid = { let conn = state.db.lock().unwrap(); task_gid(&task, &conn, &state.cfg) };
    let old_label = workflow_type_label(&old_wf);
    let new_label = workflow_type_label(&new_wf);

    // 1) Cancel the in-flight pipeline (if any) and wait for it to really exit, so it cannot
    //    race the reset / restart below.
    let active = state.active_tasks.lock().unwrap().contains(&tid);
    if active {
        {
            let conn = state.db.lock().unwrap();
            let _ = conn.execute("UPDATE tasks SET status='cancelled', stage='cancelled', updated_at=? WHERE id=?", rusqlite::params![now_ms(), tid]);
            add_event(&conn, &tid, "workflow_change_cancel", &format!("修改任务类型：{} → {}；先取消当前运行", old_label, new_label), Some(json!({"from": old_wf, "to": new_wf, "via": "panel"})));
        }
        if let Some(tx) = state.cancels.lock().unwrap().get(&tid) { let _ = tx.send(true); }
        let deadline = Instant::now() + Duration::from_secs(30);
        while state.active_tasks.lock().unwrap().contains(&tid) {
            if Instant::now() >= deadline { return Err("当前运行仍在取消中，请稍后重试".into()); }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }

    // 2) Reset task state for the new workflow and archive old active Agent sessions.
    let fresh = {
        let conn = state.db.lock().unwrap();
        let Some(snapshot) = crate::workflows::snapshot_for_new_task(&conn, &state.cfg, &gid, &new_wf) else {
            return Err(format!("工作流不可用：{}", new_wf));
        };
        let now = now_ms();
        // Close stale decisions so they disappear from 待办/行动条 (old stage ids are dropped).
        let _ = conn.execute("UPDATE decision_requests SET status='answered', answer=?, answered_at=? WHERE task_id=? AND status='open'", rusqlite::params!["任务类型修改，原确认已失效", now, tid]);
        // Drop the old stage plan + its attempts and deliverable requirements; keep runs/events/artifacts.
        let _ = conn.execute("DELETE FROM stage_attempts WHERE task_id=?", &[&tid]);
        let _ = conn.execute("DELETE FROM task_stages WHERE task_id=?", &[&tid]);
        let _ = conn.execute("DELETE FROM task_deliverables WHERE task_id=?", &[&tid]);
        // Pending inputs from the previous attempt must not leak into the new run.
        let _ = conn.execute("UPDATE task_inputs SET status='discarded', applied_at=? WHERE task_id=? AND status='pending'", rusqlite::params![now, tid]);
        // Archive active Agent sessions → get_or_create_session() must create NEW sessions + runs.
        let _ = conn.execute("UPDATE sessions SET status='archived', last_active_at=?, handoff_reason=? WHERE task_id=? AND kind='agent' AND status='active'",
            rusqlite::params![now, format!("任务类型修改：{} → {}，重新开始", old_label, new_label), tid]);
        let reason = format!("用户手动修改任务类型：{} → {}", old_label, new_label);
        conn.execute(
            "UPDATE tasks SET workflow=?, workflow_config=?, workflow_source='manual', workflow_reason=?, workflow_confidence=1.0, \
             status='queued', stage='queued', error=NULL, review_round=0, test_round=0, plan_round=0, plan_summary=NULL, \
             builder_summary=NULL, review_summary=NULL, test_summary=NULL, delivered_at=NULL, signed_at=NULL, e2e_deploy=NULL, \
             e2e_waived=0, e2e_waiver_reason=NULL, e2e_waived_at=NULL, updated_at=? WHERE id=?",
            rusqlite::params![new_wf, snapshot, reason, now, tid],
        ).map_err(|e| e.to_string())?;
        add_event(&conn, &tid, "workflow_changed",
            &format!("任务类型已修改：{} → {}（{}）；已取消原运行并归档旧会话，将创建新 Session 并重新开始", old_label, new_label, new_wf),
            Some(json!({"from": old_wf, "to": new_wf, "source": "manual", "restart": true})));
        get_task(&conn, &tid).ok_or("任务不存在")?
    };
    // 3) Start a fresh pipeline → new Session + new Run under the new workflow snapshot.
    start_pipeline(state.clone(), tid.clone());

    Ok(fresh)
}

pub(crate) async fn finish_cancelled(state: &AppState, task_id: &str) {
    let task = { let conn = state.db.lock().unwrap(); get_task(&conn, task_id) };
    if let Some(t) = task {
        if s(&t, "status") == "archived" { return; }
        if s(&t, "status") != "cancelled" { set_status(state, task_id, "cancelled", "cancelled"); let conn = state.db.lock().unwrap(); add_event(&conn, task_id, "cancelled", "任务已停止，后续消息不再送入 Agent", None); }
    }
}

pub(crate) async fn finish_needs_input(state: &AppState, task: &Value, question: &str) {
    let fresh = { let conn = state.db.lock().unwrap(); get_task(&conn, &task_id(task)) };
    if fresh.as_ref().map(|t| s(t, "status") == "archived").unwrap_or(false) { return; }
    let ts = now_ms();
    { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET status='needs_input', stage='needs_input', error=NULL, updated_at=? WHERE id=?", rusqlite::params![ts, task_id(task)]); let q = compact_text(question, 200); add_event(&conn, &task_id(task), "needs_input", &format!("等待用户确认：{}", q), None); }
}

async fn finish_failed(state: &AppState, task: &Value, error: &str) {
    let fresh = { let conn = state.db.lock().unwrap(); get_task(&conn, &task_id(task)) };
    let Some(fresh) = fresh else { return; };
    if ["cancelled", "archived"].contains(&s(&fresh, "status").as_str()) { return; }
    let err = trunc_chars(error, 1000);
    { let conn = state.db.lock().unwrap(); let _ = conn.execute("UPDATE tasks SET status='failed', stage='failed', error=?, updated_at=? WHERE id=?", rusqlite::params![err, now_ms(), task_id(&fresh)]); add_event(&conn, &task_id(&fresh), "failed", &format!("任务失败：{}", trunc_chars(error, 400)), None); }
}

// ---------------------------------------------------------------------------
// Delivery with attachments
// ---------------------------------------------------------------------------

fn known_summary_labels() -> Vec<&'static str> {
    vec![
        "关键假设与残余风险", "风险 / 待确认", "风险与待确认", "关键假设", "风险与假设", "关键发现",
        "重要发现", "主要发现", "交付摘要", "交付结论", "验收结论", "核验结果", "残余风险", "下一步",
        "结论", "要点", "风险", "说明", "注意",
    ]
}

fn canonical_summary_label(label: &str) -> String {
    match label.trim() {
        "结论" | "交付结论" | "交付摘要" => "结论".to_string(),
        "关键发现" | "重要发现" | "主要发现" | "要点" => "要点".to_string(),
        "关键假设与残余风险" | "关键假设" | "风险与假设" | "风险 / 待确认" | "风险与待确认" | "残余风险" | "风险" => "风险 / 待确认".to_string(),
        "核验结果" | "验收结论" => "核验结果".to_string(),
        other => other.to_string(),
    }
}

fn label_regex() -> regex::Regex {
    let mut labels = known_summary_labels();
    labels.sort_by_key(|l| std::cmp::Reverse(chars_len(l)));
    regex::Regex::new(&format!(r"\*{{0,2}}({})\*{{0,2}}\s*[:：]\s*\*{{0,2}}", labels.join("|"))).unwrap()
}

fn standalone_summary_label(line: &str) -> Option<String> {
    let t = line.trim();
    let t = t.trim_start_matches('#').trim();
    let t = t.trim_end_matches(|c| c == ':' || c == '：').trim();
    let inner = if let Some(x) = t.strip_prefix("**") { x.strip_suffix("**").unwrap_or(x).trim() } else { t };
    if known_summary_labels().iter().any(|l| *l == inner) { Some(canonical_summary_label(inner)) } else { None }
}

/// Drop machine-only parts of an agent's final reply before it becomes user-facing text:
/// `puck-deliverables` / JSON evidence blocks and `VERDICT:` / `NEEDS_USER:` contract lines.
/// Ordinary fenced code (```python …) is user content and is preserved.
fn strip_agent_markup(raw: &str) -> String {
    let mut t = raw.replace("\r\n", "\n").replace('\r', "\n");
    if let Ok(re) = regex::Regex::new(r"(?is)```[ \t]*(?:puck-deliverables|json)[^\n]*\n.*?```[ \t]*(?:\n|$)") { t = re.replace_all(&t, "").to_string(); }
    // An unclosed puck-deliverables fence runs to the end of the reply — drop the payload.
    if let Some(i) = t.find("```puck-deliverables") { if !t[i + 3..].contains("```") { t.truncate(i); } }
    if let Ok(re) = regex::Regex::new(r"(?im)^[ \t]*VERDICT\s*[:：].*$") { t = re.replace_all(&t, "").to_string(); }
    if let Ok(re) = regex::Regex::new(r"(?im)^[ \t]*NEEDS_USER\s*[:：].*$") { t = re.replace_all(&t, "").to_string(); }
    // Harness-injected context reminders (e.g. MAX CONTEXT LIMIT reached) are not delivery
    // content; strip them so they never leak into the user-facing summary.
    if let Ok(re) = regex::Regex::new(r"(?is)<dcp-system-reminder>.*?</dcp-system-reminder>") { t = re.replace_all(&t, "").to_string(); }
    if let Some(i) = t.find("<dcp-system-reminder>") { t.truncate(i); }
    t
}

/// Remove "交付文件：`x.md`" / "更新文件：a.md、b.md" clauses — the attachment cards already
/// list every file with its size and preview link.
fn strip_file_list_clauses(text: &str) -> String {
    if text.trim().is_empty() { return String::new(); }
    let exts = "md|xlsx|pptx|html|csv|tsv|json|pdf|png|jpg|jpeg|zip|py|txt|docx";
    let pat = format!(r"(^|[。；;！？\s])\*{{0,2}}(?:交付文件|交付物|更新文件|修改文件|产出文件|变更文件)\*{{0,2}}\s*[:：]\s*(?:`[^`\n]+`|[^\s。；;，,]+\.(?:{exts}))(?:[、,，和及\s]*(?:`[^`\n]+`|[^\s。；;，,]+\.(?:{exts})))*[。；;]?");
    match regex::Regex::new(&pat) {
        Ok(re) => re.replace_all(text, "$1").to_string(),
        Err(_) => text.to_string(),
    }
}

const FILE_EXTS: [&str; 15] = [".md", ".xlsx", ".pptx", ".html", ".csv", ".tsv", ".json", ".pdf", ".png", ".jpg", ".jpeg", ".zip", ".py", ".txt", ".docx"];

/// True when a line/bullet is nothing but file names (e.g. `` `answer.md`、`status.md` ``).
fn is_pure_file_list(item: &str) -> bool {
    let t = item.trim().trim_start_matches(|c| c == '-' || c == '*' || c == '•' || c == ' ').trim();
    if t.is_empty() { return false; }
    let t = t.trim_matches('`').trim();
    let low = t.to_lowercase();
    if !FILE_EXTS.iter().any(|e| low.contains(e)) { return false; }
    let stripped = regex::Regex::new(r"\[([^\]]+)\]\([^)]*\)").map(|re| re.replace_all(t, "$1").to_string()).unwrap_or_else(|_| t.to_string());
    stripped.split(|c| c == '、' || c == ',' || c == '，' || c == ' ' || c == '和' || c == '及')
        .all(|tok| { let x = tok.trim().trim_matches('`').trim_matches('*').trim(); x.is_empty() || FILE_EXTS.iter().any(|e| x.to_lowercase().ends_with(e)) })
}

fn is_file_list_paragraph(p: &str) -> bool {
    let t = p.trim();
    if t.is_empty() || t.contains('\n') { return false; }
    let l = t.trim_start_matches(|c| c == '-' || c == '*' || c == '•' || c == ' ').trim();
    let l = l.trim_start_matches("**").trim();
    if let Some(rest) = ["交付文件", "交付物", "更新文件", "修改文件", "产出文件", "交付文件清单", "变更文件"].iter().find_map(|label| l.strip_prefix(label)) {
        let rest = rest.trim_start_matches('*').trim();
        let rest = rest.trim_start_matches(|c| c == ':' || c == '：').trim();
        return rest.is_empty() || is_pure_file_list(rest);
    }
    false
}

#[derive(Debug, Clone, PartialEq)]
enum SummaryBlock { Para(String), Bullets(Vec<String>), Heading(String) }

fn bullet_text(line: &str) -> Option<String> {
    let t = line.trim();
    for p in ["- ", "* ", "• "] {
        if let Some(rest) = t.strip_prefix(p) {
            let rest = rest.trim();
            if !rest.is_empty() { return Some(rest.to_string()); }
        }
    }
    if let Ok(re) = regex::Regex::new(r"^\d{1,2}(?:\.\s+|[、）)]\s*)(.+)$") {
        if let Some(c) = re.captures(t) {
            let v = c.get(1).map(|x| x.as_str().trim().to_string()).unwrap_or_default();
            if !v.is_empty() { return Some(v); }
        }
    }
    None
}

fn append_soft(dst: &mut String, src: &str) {
    let src = src.trim();
    if src.is_empty() { return; }
    let a = dst.chars().next_back().unwrap_or(' ');
    let b = src.chars().next().unwrap_or(' ');
    if !dst.is_empty() && a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric() { dst.push(' '); }
    dst.push_str(src);
}

fn flush_para(para: &mut String, blocks: &mut Vec<SummaryBlock>) {
    let p = para.trim().to_string();
    if !p.is_empty() { blocks.push(SummaryBlock::Para(p)); }
    para.clear();
}

fn flush_bullets(bullets: &mut Vec<String>, blocks: &mut Vec<SummaryBlock>) {
    if !bullets.is_empty() { blocks.push(SummaryBlock::Bullets(std::mem::take(bullets))); }
}

/// Line-oriented Markdown block parser: headings, bullets, paragraphs (soft-wrapped lines
/// stay in the same paragraph; bullet continuation lines stay in the same bullet).
fn parse_summary_blocks(text: &str) -> Vec<SummaryBlock> {
    let mut blocks: Vec<SummaryBlock> = vec![];
    let mut para = String::new();
    let mut bullets: Vec<String> = vec![];
    let mut fence: Option<Vec<String>> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(buf) = fence.as_mut() {
            buf.push(raw_line.to_string());
            if line.starts_with("```") {
                let block = buf.join("\n");
                fence = None;
                flush_para(&mut para, &mut blocks);
                flush_bullets(&mut bullets, &mut blocks);
                blocks.push(SummaryBlock::Para(block));
            }
            continue;
        }
        if line.starts_with("```") {
            flush_para(&mut para, &mut blocks);
            flush_bullets(&mut bullets, &mut blocks);
            fence = Some(vec![raw_line.to_string()]);
            continue;
        }
        if line.is_empty() {
            flush_para(&mut para, &mut blocks);
            flush_bullets(&mut bullets, &mut blocks);
            continue;
        }
        if let Some(h) = standalone_summary_label(line) {
            flush_para(&mut para, &mut blocks);
            flush_bullets(&mut bullets, &mut blocks);
            blocks.push(SummaryBlock::Heading(h));
            continue;
        }
        if line.starts_with('#') {
            flush_para(&mut para, &mut blocks);
            flush_bullets(&mut bullets, &mut blocks);
            blocks.push(SummaryBlock::Heading(line.trim_start_matches('#').trim().to_string()));
            continue;
        }
        if let Some(b) = bullet_text(line) {
            flush_para(&mut para, &mut blocks);
            bullets.push(b);
            continue;
        }
        if !bullets.is_empty() {
            if let Some(last) = bullets.last_mut() { append_soft(last, line); }
        } else if para.is_empty() {
            para.push_str(line);
        } else {
            append_soft(&mut para, line);
        }
    }
    if let Some(buf) = fence {
        flush_para(&mut para, &mut blocks);
        flush_bullets(&mut bullets, &mut blocks);
        blocks.push(SummaryBlock::Para(buf.join("\n")));
    }
    flush_para(&mut para, &mut blocks);
    flush_bullets(&mut bullets, &mut blocks);
    blocks
}

fn split_items(body: &str) -> Vec<String> {
    body.split(|c| c == '；' || c == ';').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

fn render_section(label: &str, body: &str) -> String {
    let canon = canonical_summary_label(label);
    let cleaned = strip_file_list_clauses(body);
    let body = cleaned.trim();
    if body.is_empty() { return format!("**{}**：无", canon); }
    if canon == "结论" { return format!("**结论**：{}", body); }
    let items = split_items(body);
    if items.len() >= 2 {
        let mut s = format!("**{}**", canon);
        for it in items {
            let it = it.trim().trim_end_matches(|c| c == '。' || c == '；' || c == ';');
            if !it.is_empty() { s.push_str(&format!("\n- {}", it)); }
        }
        s
    } else {
        format!("**{}**：{}", canon, body.trim_end_matches(|c| c == '；' || c == ';'))
    }
}

/// Split a single paragraph that embeds labelled sections (`… 关键发现：A；B。 风险：C。`)
/// into an intro plus `(label, body)` pairs. Only labels at a sentence/line boundary match.
fn split_inline_sections(p: &str) -> (String, Vec<(String, String)>) {
    let re = label_regex();
    let mut intro_end = p.len();
    let mut matched = false;
    let mut out: Vec<(String, String)> = vec![];
    let mut current: Option<(String, usize)> = None;
    for caps in re.captures_iter(p) {
        let Some(m) = caps.get(0) else { continue; };
        let start = m.start();
        let ok = start == 0 || {
            let prev = p[..start].chars().next_back().unwrap_or(' ');
            prev.is_whitespace() || matches!(prev, '。' | '；' | ';' | '！' | '？' | '，' | ',' | '：' | ':')
        };
        if !ok { continue; }
        let label = caps.get(1).map(|x| x.as_str().to_string()).unwrap_or_default();
        let body_start = m.end();
        if !matched { intro_end = start; matched = true; }
        if let Some((lbl, bs)) = current.take() {
            out.push((lbl, p[bs..start].trim().to_string()));
        }
        current = Some((label, body_start));
    }
    if let Some((lbl, bs)) = current { out.push((lbl, p[bs..].trim().to_string())); }
    if !matched { return (p.to_string(), vec![]); }
    let intro = p[..intro_end].trim().to_string();
    (intro, out)
}

fn render_summary_blocks(blocks: Vec<SummaryBlock>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut pending: Option<String> = None;
    for b in blocks {
        match b {
            SummaryBlock::Heading(h) => {
                if let Some(prev) = pending.take() { out.push(format!("**{}**：无", prev)); }
                pending = Some(h);
            }
            SummaryBlock::Bullets(items) => {
                let kept: Vec<String> = items.into_iter()
                    .map(|x| strip_file_list_clauses(&x).trim().to_string())
                    .filter(|x| !x.is_empty() && !is_pure_file_list(x))
                    .collect();
                if kept.is_empty() { continue; }
                let body = kept.iter().map(|x| format!("- {}", x)).collect::<Vec<_>>().join("\n");
                if let Some(h) = pending.take() { out.push(format!("**{}**\n{}", h, body)); } else { out.push(body); }
            }
            SummaryBlock::Para(p) => {
                // A fenced code block is emitted verbatim (no label/file-list rewriting).
                if p.starts_with("```") { out.push(p); continue; }
                if let Some(h) = pending.take() {
                    let cleaned = strip_file_list_clauses(&p);
                    let body = cleaned.trim();
                    if body.is_empty() { continue; }
                    if h == "结论" { out.push(format!("**结论**：{}", body)); } else { out.push(format!("**{}**：{}", h, body)); }
                    continue;
                }
                if is_file_list_paragraph(&p) { continue; }
                let (intro, sections) = split_inline_sections(&p);
                if sections.is_empty() {
                    let cleaned = strip_file_list_clauses(&intro);
                    let cleaned = cleaned.trim().to_string();
                    if !cleaned.is_empty() { out.push(cleaned); }
                } else {
                    let cleaned_intro = strip_file_list_clauses(&intro);
                    let intro_text = cleaned_intro.trim().trim_end_matches(|c| c == '：' || c == ':').trim();
                    if !intro_text.is_empty() {
                        if chars_len(intro_text) <= 160 { out.push(format!("**结论**：{}", intro_text)); }
                        else { out.push(intro_text.to_string()); }
                    }
                    for (label, body) in sections { out.push(render_section(&label, &body)); }
                }
            }
        }
    }
    if let Some(prev) = pending.take() { out.push(format!("**{}**：无", prev)); }
    out.into_iter().filter(|x| !x.trim().is_empty()).collect()
}

fn split_flat_sentences(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    for ch in text.chars() {
        cur.push(ch);
        if matches!(ch, '。' | '！' | '？' | '；' | ';' | '!' | '?') {
            let t = cur.trim().to_string();
            if !t.is_empty() { out.push(t); }
            cur.clear();
        }
    }
    let t = cur.trim().to_string();
    if !t.is_empty() { out.push(t); }
    out
}

/// Last-resort structure for a single long paragraph with no labels: first sentence becomes
/// `结论`, the rest become `要点` bullets so the chat message never renders as a wall of text.
fn structure_flat_text(text: &str) -> String {
    let kept: Vec<String> = split_flat_sentences(text).into_iter()
        .map(|x| strip_file_list_clauses(&x).trim().to_string())
        .filter(|x| !x.is_empty() && !is_file_list_paragraph(x))
        .collect();
    if kept.len() < 3 { return kept.join(""); }
    let mut s = format!("**结论**：{}", kept[0]);
    s.push_str("\n\n**要点**");
    for it in &kept[1..] {
        let it = it.trim().trim_end_matches(|c| c == '。' || c == '；' || c == ';');
        if !it.is_empty() { s.push_str(&format!("\n- {}", it)); }
    }
    s
}

fn truncate_summary_text(text: &str, max: usize) -> String {
    if max == 0 { return String::new(); }
    if chars_len(text) <= max { return text.to_string(); }
    let chars: Vec<char> = text.chars().collect();
    let end_limit = max.saturating_sub(1).min(chars.len());
    let min_end = end_limit / 2;
    let mut end = end_limit;
    for i in (min_end..=end_limit).rev() {
        if i == 0 { break; }
        if matches!(chars[i - 1], '\n' | '。' | '！' | '？' | '；' | ';') { end = i; break; }
    }
    let mut out: String = chars[..end].iter().collect();
    out = out.trim_end().to_string();
    // Drop a dangling `**标题**` left without content after cutting.
    if let Some(pos) = out.rfind('\n') {
        let last = out[pos + 1..].trim();
        if last.starts_with("**") && last.ends_with("**") && last.matches("**").count() == 2 { out = out[..pos].trim_end().to_string(); }
    } else if out.starts_with("**") && out.ends_with("**") && out.matches("**").count() == 2 {
        out.clear();
    }
    if !out.ends_with('…') { out.push('…'); }
    if chars_len(&out) > max { out = format!("{}…", trunc_chars(&out, max.saturating_sub(1))); }
    out
}

/// Normalize an agent's final reply into a concise, structured Markdown summary used in
/// task detail. Idempotent; preserves headings/lists,
/// removes machine-only blocks and file-list repetition, and restructures flat paragraphs.
pub(crate) fn format_delivery_summary(raw: &str, max: usize) -> String {
    let cleaned = strip_agent_markup(raw);
    if cleaned.trim().is_empty() { return String::new(); }
    let blocks = parse_summary_blocks(&cleaned);
    let mut out = render_summary_blocks(blocks);
    // Models sometimes narrate before their structured summary ("接下来我会把报告写入…").
    // If a proper **结论** section exists later, drop the leading plain narration instead of
    // turning it into a second, conflicting 结论 block.
    while out.len() >= 2 && !out[0].starts_with("**") && !out[0].starts_with("- ") && !out[0].starts_with('#') && !out[0].starts_with("```") {
        let has_explicit_conclusion = out.iter().skip(1).any(|b| b.starts_with("**结论**") || b.starts_with("**结论：**"));
        if !has_explicit_conclusion { break; }
        out.remove(0);
    }
    // A leading plain intro paragraph in front of labelled sections is the conclusion.
    if out.len() >= 2 && !out[0].starts_with("**") && !out[0].starts_with("- ") && !out[0].starts_with('#') && chars_len(&out[0]) <= 160 {
        let first = out[0].trim().trim_end_matches(|c| c == '：' || c == ':').trim().to_string();
        if !first.is_empty() { out[0] = format!("**结论**：{}", first); }
    }
    if out.len() == 1 && !out[0].starts_with("**") && !out[0].starts_with("- ") && !out[0].starts_with("```") && chars_len(&out[0]) > 80 {
        out[0] = structure_flat_text(&out[0]);
    }
    truncate_summary_text(out.join("\n\n").trim(), max)
}

pub(crate) async fn finish_delivered(state: &AppState, task: &Value) {
    let tid = task_id(task);
    if { let conn = state.db.lock().unwrap(); get_task(&conn, &tid).map(|t| s(&t, "status") == "archived").unwrap_or(false) } { return; }
    let scheduled = crate::schedules::schedule_for_task(&state.db.lock().unwrap(), task).is_some();
    let _ = crate::titles::refresh_task_title(state, &tid, "delivery", false).await;
    sync_artifacts(state, &tid);
    let artifacts = list_artifacts(&state.db.lock().unwrap(), &tid);
    let deliverables = artifacts.iter().filter(|a| s(a, "category") == "deliverable").count();
    let verifications = artifacts.iter().filter(|a| s(a, "category") == "verification").count();
    let ts = now_ms();
    let conn = state.db.lock().unwrap();
    let _ = conn.execute("UPDATE tasks SET status='awaiting_signoff', stage='awaiting_signoff', delivered_at=?, error=NULL, updated_at=? WHERE id=? AND status!='archived'", rusqlite::params![ts, ts, tid]);
    let ev = if scheduled {
        format!("定时任务执行完成：{} 个交付文件、{} 份验收记录", deliverables, verifications)
    } else {
        format!("交付待签收：{} 个交付文件、{} 份验收记录", deliverables, verifications)
    };
    add_event(&conn, &tid, "delivered", &ev, Some(json!({"filesTotal": deliverables, "verifications": verifications})));
}

/// Send the diagnosis conclusion + numbered options as a human-gate message. Attaches the
/// fresh `diagnosis.md` / `diagnosis.json` deliverables so the user reads the conclusion
/// before choosing a branch. Uses the same upload + sent-fingerprint bookkeeping as normal
/// delivery: a later fix delivery only sends files that are new or changed.

/// Close a diagnose task directly after the user chooses "无需跟进，验收结束": the gate
/// answer *is* the acceptance, so the task goes to `done` (signed) instead of waiting for a
/// second signoff. The diagnosis report was sent with the gate message; this sends the
/// short closure receipt and records the outcome ("已定位 · 无需修复" / "未定位 · 已结案").
pub(crate) async fn close_diagnosis_no_fix(state: &AppState, task: &Value, diagnosis_status: &str, outcome: &str, _summary: &str) -> Result<Value, String> {
    let tid = task_id(task);
    let fresh = { let conn = state.db.lock().unwrap(); get_task(&conn, &tid) }.ok_or("任务不存在")?;
    if s(&fresh, "status") == "archived" { return Err("任务已归档，不能结案".into()); }
    sync_artifacts(state, &tid);
    let ts = now_ms();
    let status_label = crate::diagnosis::status_label(diagnosis_status);
    let closed = {
        let conn = state.db.lock().unwrap();
        let _ = conn.execute(
            "UPDATE tasks SET status='done', stage='done', delivered_at=COALESCE(delivered_at, ?), signed_at=COALESCE(signed_at, ?), \
             diagnosis_choice='no_fix', diagnosis_status=?, outcome=?, error=NULL, updated_at=? WHERE id=? AND status!='archived'",
            rusqlite::params![ts, ts, diagnosis_status, outcome, ts, tid],
        );
        add_event(&conn, &tid, "diagnosis_closed",
            &format!("按人工决策无需跟进修复，任务直接验收结案（{}）", status_label),
            Some(json!({"diagnosisStatus": diagnosis_status, "outcome": outcome, "choice": "no_fix"})));
        add_event(&conn, &tid, "signed", "人工选择「无需跟进，验收结束」，视为验收通过并结案", Some(json!({"via": "diagnosis_gate"})));
        get_task(&conn, &tid).unwrap_or(fresh.clone())
    };
    Ok(closed)
}

/// Manual resend of deliverables (attachments + preview links) for an already delivered task.

// ---------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------
pub fn init_orchestrator(state: &AppState) {
    state.cfg.ensure_dirs();
    let gids: Vec<String> = {
        let conn = state.db.lock().unwrap();
        ensure_resources(&conn, &state.cfg);
        let dcp_cleaned = clean_stored_dcp_summaries(&conn);
        if dcp_cleaned > 0 { eprintln!("[context] cleaned DCP reminder text from {} stored summary row(s)", dcp_cleaned); }
        let _ = conn.execute("UPDATE sessions SET group_id = COALESCE((SELECT group_id FROM tasks WHERE tasks.id=sessions.task_id),'default') WHERE group_id IS NULL OR group_id=''", []);
        let _ = conn.execute("UPDATE handoffs SET group_id = COALESCE((SELECT group_id FROM tasks WHERE tasks.id=handoffs.task_id),'default') WHERE group_id IS NULL OR group_id=''", []);
        let gs: Vec<String> = q(&conn, "SELECT id FROM groups", &[]).iter().map(|g| s(g, "id")).collect();
        for g in &gs { ensure_main_session(&conn, &state.cfg, g); }
        let stale_runs = q(&conn, "SELECT id FROM runs WHERE status='running'", &[]);
        if !stale_runs.is_empty() { let _ = conn.execute("UPDATE runs SET status='failed', error=COALESCE(error,'服务重启中断'), ended_at=? WHERE status='running'", rusqlite::params![now_ms()]); }
        // Steering rows claimed for a run that never returned (crash/restart) must not stay
        // `delivered` forever: put them back in the pending queue for the next attempt.
        let _ = conn.execute("UPDATE task_inputs SET status='pending', mode='', run_id=NULL, delivered_at=NULL WHERE status='delivered' AND mode='interrupt_resume'", []);
        // A Platform-only restart leaves the Runtime (and its agent CLI children) alive. Tell
        // it to cancel those stale runs so an orphaned agent cannot keep working / overwrite
        // workspace files after we've marked its run failed (PUCK-3 15:01 report overwrite).
        let stale_ids: Vec<String> = stale_runs.iter().map(|r| s(r, "id")).collect();
        if !stale_ids.is_empty() {
            let base = state.cfg.runtime_url.trim().trim_end_matches('/').to_string();
            if !base.is_empty() && base != "local" && base != "embedded" {
                tokio::spawn(async move {
                    let client = reqwest::Client::builder().timeout(Duration::from_secs(2)).build().unwrap_or_else(|_| reqwest::Client::new());
                    for rid in stale_ids {
                        match client.post(format!("{}/v1/runs/{}/cancel", base, rid)).send().await {
                            Ok(r) => eprintln!("[recover] cancel stale run {} -> HTTP {}", rid, r.status()),
                            Err(e) => eprintln!("[recover] cancel stale run {} failed: {}", rid, e),
                        }
                    }
                });
            }
        }
        for t in q(&conn, "SELECT id, code FROM tasks WHERE status IN ('queued','building','reviewing','testing')", &[]) {
            let tid = s(&t, "id"); let code = s(&t, "code");
            let _ = conn.execute("UPDATE tasks SET status='failed', stage='failed', error=?, updated_at=? WHERE id=?", rusqlite::params![format!("服务重启中断，回复「重试 {}」继续", code), now_ms(), tid]);
            add_event(&conn, &tid, "interrupted", "服务重启：任务被中断，可重试", None);
        }
        gs
    };
    for g in &gids { let _ = crate::routing::refresh_main_context(state, g); }
}

#[cfg(test)]
mod delivery_format_tests {
    use super::*;

    fn tmp_report_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        std::env::temp_dir().join(format!("puck-review-report-test-{}-{}-{}", tag, std::process::id(), nanos))
    }

    #[test]
    fn structured_summary_is_preserved_and_idempotent() {
        let structured = "**结论**：已完成 demo-api Code Review，单测通过，报告见附件。\n\n**要点**\n- P0：`config/tag.sh` 指向临时特性分支，可能导致启动失败\n- P1：连接池默认超时变短（60s→2s / 300s→60s），需确认\n- P2：空 agent 列表删除集群静默 no-op\n\n**风险 / 待确认**\n- 存量 NULL 配置行数未连库核实，上线前需人工排查";
        let once = format_delivery_summary(structured, 600);
        assert_eq!(once, structured);
        assert_eq!(format_delivery_summary(&once, 600), once);
    }

    #[test]
    fn flat_summary_becomes_scannable_sections_without_file_list() {
        let raw = "我已完成对 `demo-api` 分支 `origin/fix/demo-branch`（对比 `origin/master`，共 21 个提交、28 个文件）的 Code Review，相关单测已执行并通过，报告已写入工作区。\n\n交付文件：`CR-review-demo-api-fix-demo-branch.md`\n\n关键发现：P0 为 `config/tag.sh` 把 `RELEASE_TAG` 指向临时特性分支 `feat/feat/temp`，且 `FEATURE_FLAG` 变为必填配置后可能导致服务启动失败；P1 为连接池默认值把 TCP `connectTimeout` 从 60s 改为 2s、HTTP `idleTimeout` 从 300s 改为 60s，需要产品确认并排查存量 NULL 配置；P2 包括删除集群且 agent 列表为空时静默 no-op、回滚测试夹具 key 重复导致断言被覆盖、回滚路径无条件解析集群和无条件等待屏障等问题。\n\n关键假设与残余风险：我假设生产配置通过 `RELEASE_TAG` 合并构建，且 `FEATURE_FLAG` 配置尚未同步到正式 release tag；存量 `settings_table` 中 NULL/缺字段行数量未直接连库核实，需上线前人工排查；已清理临时审查用的 worktree，未修改仓库代码。";
        let out = format_delivery_summary(raw, 600);
        assert!(out.starts_with("**结论**：我已完成对 `demo-api` 分支"), "got: {}", out);
        assert!(out.contains("**要点**\n- P0 为 `config/tag.sh`"), "got: {}", out);
        assert!(out.contains("\n- P1 为连接池默认值"), "got: {}", out);
        assert!(out.contains("\n- P2 包括删除集群"), "got: {}", out);
        assert!(out.contains("**风险 / 待确认**\n- 我假设生产配置"), "got: {}", out);
        assert!(out.contains("\n- 存量 `settings_table`"), "got: {}", out);
        assert!(!out.contains("CR-review-demo-api-fix-demo-branch"), "file name should live on the attachment card only: {}", out);
        assert!(!out.contains("交付文件"), "got: {}", out);
        assert!(out.chars().count() <= 600);
    }

    #[test]
    fn already_flattened_summary_also_gets_structured() {
        // tasks.builder_summary from older runs was compacted to a single line; make sure it
        // still renders as sections (not one wall of text).
        let flat = "我已完成对 `demo-api` 分支 `origin/fix/demo-branch` 的 Code Review，相关单测已执行并通过，报告已写入工作区。 交付文件：`CR-review-demo-api-fix-demo-branch.md` 关键发现：P0 为 `config/tag.sh` 把 `RELEASE_TAG` 指向临时特性分支；P1 为连接池默认值改变需要产品确认；P2 包括静默 no-op 等问题。 关键假设与残余风险：我假设生产配置通过 `RELEASE_TAG` 合并构建；存量配置行数未连库核实；已清理临时 worktree。";
        let out = format_delivery_summary(flat, 600);
        assert!(out.starts_with("**结论**：我已完成对"), "got: {}", out);
        assert!(out.contains("**要点**\n- P0 为"), "got: {}", out);
        assert!(out.contains("\n- P1 为连接池默认值"), "got: {}", out);
        assert!(out.contains("**风险 / 待确认**\n- 我假设生产配置"), "got: {}", out);
        assert!(!out.contains("CR-review"), "got: {}", out);
    }

    #[test]
    fn machine_markup_is_stripped_from_user_facing_summary() {
        let raw = "已完成。\n\n```puck-deliverables\n{\"git_branch\":{\"branch\":\"feature/x\"}}\n```\n\nVERDICT: PASS\nNEEDS_USER: 要哪个分支？\n";
        assert_eq!(format_delivery_summary(raw, 600), "已完成。");
        assert_eq!(format_delivery_summary("```puck-deliverables\n{}\n```", 600), "");
        assert_eq!(format_delivery_summary("1+1 等于 2。", 600), "1+1 等于 2。");
    }

    #[test]
    fn leading_narration_is_dropped_when_a_structured_conclusion_follows() {
        let raw = "已验证工作区没有其他文件。接下来我会把完整评审报告写入工作区根目录。\n\n**结论**：需修改。\n\n**要点**\n- 问题一\n- 问题二\n\n**风险 / 待确认**\n- 无";
        let out = format_delivery_summary(raw, 600);
        assert!(out.starts_with("**结论**：需修改。"), "got: {}", out);
        assert_eq!(out.matches("**结论**").count(), 1, "got: {}", out);
        assert!(!out.contains("接下来我会"), "got: {}", out);
    }

    #[test]
    fn long_flat_summary_is_structured_and_truncated_under_limit() {
        let raw = "我已经完成了这项任务并且做了很多验证。".to_string() + &"这是补充说明，包含一些细节。".repeat(40);
        let out = format_delivery_summary(&raw, 600);
        assert!(out.chars().count() <= 600, "len={}", out.chars().count());
        assert!(out.starts_with("**结论**："), "got: {}", out);
        assert!(out.contains("**要点**"), "got: {}", out);
        assert!(out.ends_with('…'), "got: {}", out);
    }

    #[test]
    fn truncation_never_leaves_a_dangling_section_heading() {
        let text = "**结论**：完成。\n\n**要点**\n".to_string() + &"- 一条很长的要点说明，用来把内容撑到上限之外\n".repeat(40);
        let out = truncate_summary_text(&text, 200);
        assert!(out.chars().count() <= 200);
        assert!(!out.trim_end_matches('…').ends_with("**要点**"));
    }

    #[test]
    fn review_report_written_by_agent_is_not_overwritten() {
        let dir = tmp_report_dir("written");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("review-report.md");
        std::fs::write(&p, "agent's full report").unwrap();
        assert!(ensure_review_report(dir.to_str().unwrap(), "T-1", "评审", "short summary", 0));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "agent's full report");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_report_falls_back_to_output_when_agent_did_not_write() {
        let dir = tmp_report_dir("fallback");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!ensure_review_report(dir.to_str().unwrap(), "T-1", "评审", "raw full report", now_ms()));
        let got = std::fs::read_to_string(dir.join("review-report.md")).unwrap();
        assert!(got.contains("raw full report") && got.contains("Review 报告 · T-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_report_empty_file_is_treated_as_missing() {
        let dir = tmp_report_dir("empty");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("review-report.md");
        std::fs::write(&p, "").unwrap();
        // Empty even though fresh → fallback must write the raw reply.
        assert!(!ensure_review_report(dir.to_str().unwrap(), "T-1", "评审", "raw full report", 0));
        let got = std::fs::read_to_string(&p).unwrap();
        assert!(got.contains("raw full report"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn needs_user_must_be_parsed_from_raw_output_before_summary_formatting() {
        // Regression: format_delivery_summary strips NEEDS_USER, so callers must parse the raw
        // run output; otherwise legacy workflows silently drop the Builder's question.
        let raw = "**结论**：确认目标后再继续。\n\n**要点**\n- 暂无产出\n\n**风险 / 待确认**\n- 需要确认目标读者\n\nNEEDS_USER: 目标读者是中文还是英文？";
        let clean = format_delivery_summary(raw, 900);
        assert!(!clean.contains("NEEDS_USER"), "got: {}", clean);
        assert_eq!(parse_needs_user(raw).as_deref(), Some("目标读者是中文还是英文？"));
        assert!(parse_needs_user(&clean).is_none());
    }

    #[test]
    fn ordinary_code_fences_are_preserved_in_summary() {
        let raw = "**结论**：给出示例代码。\n\n**要点**\n- 见下：\n\n```python\nprint('hi')\n```\n\n**风险 / 待确认**\n- 无";
        let out = format_delivery_summary(raw, 600);
        assert!(out.contains("```python\nprint('hi')\n```"), "code fence lost: {}", out);
        assert!(out.starts_with("**结论**：给出示例代码。"));
    }

    #[test]
    fn unclosed_deliverables_and_json_fences_are_dropped() {
        let raw = "**结论**：完成。\n\n```puck-deliverables\n{\"git_branch\":{\"branch\":\"feature/x\"}}\n";
        let out = format_delivery_summary(raw, 600);
        assert_eq!(out, "**结论**：完成。");
        let raw2 = "**结论**：完成。\n\n```json\n{\"a\":1}\n```\n\n**要点**\n- ok";
        let out2 = format_delivery_summary(raw2, 600);
        assert!(!out2.contains("{\"a\":1}"), "got: {}", out2);
        assert!(out2.contains("**要点**\n- ok"));
    }
}

#[cfg(test)]
mod artifact_kind_tests {
    use super::*;

    #[test]
    fn common_office_tabular_and_web_formats_are_recognized() {
        assert_eq!(artifact_kind("report.docx"), "docx");
        assert_eq!(artifact_kind("budget.xlsx"), "xlsx");
        assert_eq!(artifact_kind("deck.pptx"), "pptx");
        assert_eq!(artifact_kind("manual.pdf"), "pdf");
        assert_eq!(artifact_kind("plan.csv"), "csv");
        assert_eq!(artifact_kind("checks.tsv"), "tsv");
        assert_eq!(artifact_kind("page.html"), "html");
        assert!(TEXT_EXT.contains(&".tsv"));
        assert!(is_pure_file_list("`checks.tsv`"));
    }
}

#[cfg(test)]
mod steer_delivery_tests {
    use super::*;

    fn mem_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("
          CREATE TABLE runs (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'builder', status TEXT NOT NULL DEFAULT 'running', started_at INTEGER NOT NULL);
          CREATE TABLE task_inputs (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, message_id TEXT, text TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'steer', status TEXT NOT NULL DEFAULT 'pending', created_at INTEGER NOT NULL, applied_at INTEGER, run_id TEXT, mode TEXT DEFAULT '', delivered_at INTEGER);
          CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT NOT NULL, text TEXT, meta TEXT, created_at INTEGER NOT NULL);
        ").unwrap();
        conn
    }

    fn input(conn: &rusqlite::Connection, id: &str, task: &str, kind: &str, status: &str, created: i64, text: &str) {
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at) VALUES(?,?,?,?,?,?)",
            rusqlite::params![id, task, text, kind, status, created]).unwrap();
    }

    fn row(conn: &rusqlite::Connection, id: &str) -> Value {
        q1(conn, "SELECT * FROM task_inputs WHERE id=?", &[&id]).unwrap()
    }

    #[test]
    fn mark_steer_deliveries_claims_only_pending_steer_for_newest_running_run() {
        let conn = mem_conn();
        conn.execute("INSERT INTO runs(id,task_id,status,started_at) VALUES('run_old','t1','running',100)", []).unwrap();
        conn.execute("INSERT INTO runs(id,task_id,status,started_at) VALUES('run_new','t1','running',200)", []).unwrap();
        // A newer finished run must never be chosen as the target.
        conn.execute("INSERT INTO runs(id,task_id,status,started_at) VALUES('run_done','t1','succeeded',300)", []).unwrap();
        // A newer subagent run shares the task but has no stage cancel channel → must be ignored.
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('run_sub','t1','subagent','running',400)", []).unwrap();
        input(&conn, "s1", "t1", "steer", "pending", 10, "先看监控");
        input(&conn, "s2", "t1", "steer", "pending", 20, "再用 observe-cn");
        // Non-steer inputs keep their existing stage-boundary semantics.
        input(&conn, "a1", "t1", "answer", "pending", 15, "选 A 方案");
        input(&conn, "r1", "t1", "retry", "pending", 16, "重试");
        input(&conn, "f1", "t1", "signoff_fix", "pending", 17, "退回修改");
        input(&conn, "s0", "t1", "steer", "applied", 5, "历史插话");

        let (run_id, rows) = mark_steer_deliveries(&conn, "t1", 999).expect("must claim pending steer");
        assert_eq!(run_id, "run_new");
        let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
        assert_eq!(ids, vec!["s1", "s2"], "rows come back in arrival order");

        for id in ["s1", "s2"] {
            let r = row(&conn, id);
            assert_eq!(s(&r, "status"), "delivered", "{id}");
            assert_eq!(s(&r, "mode"), "interrupt_resume", "{id}");
            assert_eq!(s(&r, "run_id"), "run_new", "{id}");
            assert_eq!(r.get("delivered_at").and_then(|v| v.as_i64()), Some(999), "{id}");
            assert!(r.get("applied_at").map(|v| v.is_null()).unwrap_or(true), "{id} not applied yet");
            assert_eq!(s(&r, "kind"), "steer", "{id}");
        }
        for id in ["a1", "r1", "f1"] {
            let r = row(&conn, id);
            assert_eq!(s(&r, "status"), "pending", "{id} must stay pending");
            assert_eq!(s(&r, "mode"), "", "{id} must not be marked interrupt_resume");
            assert!(r.get("run_id").map(|v| v.is_null()).unwrap_or(true), "{id} run_id must stay NULL");
            assert!(r.get("delivered_at").map(|v| v.is_null()).unwrap_or(true), "{id} delivered_at must stay NULL");
        }
        assert_eq!(s(&row(&conn, "s0"), "status"), "applied", "already-applied row is untouched");
        assert!(mark_steer_deliveries(&conn, "t1", 1000).is_none(), "one interrupt per pending batch");

        // Pending steer without a running run stays pending (no target to deliver to).
        input(&conn, "s9", "t2", "steer", "pending", 30, "无运行");
        assert!(mark_steer_deliveries(&conn, "t2", 1001).is_none());
        assert_eq!(s(&row(&conn, "s9"), "status"), "pending");
        // Only a subagent running → not a steerable stage run; nothing is claimed.
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('run_sub_only','t3','subagent','running',500)", []).unwrap();
        input(&conn, "s10", "t3", "steer", "pending", 40, "只跑着子 Agent");
        assert!(mark_steer_deliveries(&conn, "t3", 1002).is_none());
        assert_eq!(s(&row(&conn, "s10"), "status"), "pending");
    }

    #[test]
    fn revert_steer_deliveries_restores_pending_state_for_retry() {
        let conn = mem_conn();
        conn.execute("INSERT INTO runs(id,task_id,status,started_at) VALUES('run1','t1','running',100)", []).unwrap();
        input(&conn, "s1", "t1", "steer", "pending", 10, "插话一");
        input(&conn, "s2", "t1", "steer", "pending", 20, "插话二");
        let (_, rows) = mark_steer_deliveries(&conn, "t1", 999).unwrap();
        let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
        assert_eq!(revert_steer_deliveries(&conn, "t1", &ids), 2);
        for id in ["s1", "s2"] {
            let r = row(&conn, id);
            assert_eq!(s(&r, "status"), "pending", "{id}");
            assert_eq!(s(&r, "mode"), "", "{id}");
            assert!(r.get("run_id").map(|v| v.is_null()).unwrap_or(true), "{id}");
            assert!(r.get("delivered_at").map(|v| v.is_null()).unwrap_or(true), "{id}");
            assert!(r.get("applied_at").map(|v| v.is_null()).unwrap_or(true), "{id}");
        }
        // Reverting is idempotent and the inputs can be claimed again.
        assert_eq!(revert_steer_deliveries(&conn, "t1", &ids), 0);
        assert!(mark_steer_deliveries(&conn, "t1", 1001).is_some());
    }

    #[test]
    fn take_steer_deliveries_marks_applied_for_that_run_only_in_arrival_order() {
        let conn = mem_conn();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at,run_id,mode,delivered_at) VALUES('d1','t1','后到','steer','delivered',20,'run1','interrupt_resume',900)", []).unwrap();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at,run_id,mode,delivered_at) VALUES('d2','t1','先到','steer','delivered',10,'run1','interrupt_resume',901)", []).unwrap();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at,run_id,mode,delivered_at) VALUES('d3','t1','另一轮','steer','delivered',5,'run2','interrupt_resume',902)", []).unwrap();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at,run_id) VALUES('d4','t2','别的任务','steer','delivered',1,'run1')", []).unwrap();
        input(&conn, "p1", "t1", "steer", "pending", 1, "未送达");

        let rows = take_steer_deliveries_conn(&conn, "t1", "run1", 555);
        let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
        assert_eq!(ids, vec!["d2", "d1"], "only this task+run, ordered by created_at");
        for id in ["d1", "d2"] {
            let r = row(&conn, id);
            assert_eq!(s(&r, "status"), "applied", "{id}");
            assert_eq!(r.get("applied_at").and_then(|v| v.as_i64()), Some(555), "{id}");
            // Audit columns stay on the row.
            assert_eq!(s(&r, "mode"), "interrupt_resume", "{id}");
            assert_eq!(s(&r, "run_id"), "run1", "{id}");
            assert!(r.get("delivered_at").and_then(|v| v.as_i64()).is_some(), "{id}");
        }
        assert_eq!(s(&row(&conn, "d3"), "status"), "delivered", "other run untouched");
        assert_eq!(s(&row(&conn, "d4"), "status"), "delivered", "other task untouched");
        assert_eq!(s(&row(&conn, "p1"), "status"), "pending", "pending row untouched");
        assert!(take_steer_deliveries_conn(&conn, "t1", "run1", 556).is_empty(), "second take is empty");
        assert_eq!(s(&row(&conn, "d1"), "status"), "applied", "already taken row stays applied");
        let r2: Vec<String> = take_steer_deliveries_conn(&conn, "t1", "run2", 777).iter().map(|r| s(r, "id")).collect();
        assert_eq!(r2, vec!["d3"]);
    }

    #[test]
    fn release_delivered_steers_falls_back_to_pending_after_run_error() {
        let conn = mem_conn();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at,run_id,mode,delivered_at) VALUES('d1','t1','已认领未消费','steer','delivered',10,'run_err','interrupt_resume',900)", []).unwrap();
        input(&conn, "p1", "t1", "steer", "pending", 20, "本来就在排队");
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at,run_id,mode,delivered_at,applied_at) VALUES('a1','t1','已应用','steer','applied',5,'run_ok','interrupt_resume',800,801)", []).unwrap();

        let rows = release_delivered_steers(&conn, "t1");
        let ids: Vec<String> = rows.iter().map(|r| s(r, "id")).collect();
        assert_eq!(ids, vec!["d1"], "only still-delivered interrupt_resume rows are released");
        let d = row(&conn, "d1");
        assert_eq!(s(&d, "status"), "pending");
        assert_eq!(s(&d, "mode"), "");
        assert!(d.get("run_id").map(|v| v.is_null()).unwrap_or(true));
        assert!(d.get("delivered_at").map(|v| v.is_null()).unwrap_or(true));
        assert!(d.get("applied_at").map(|v| v.is_null()).unwrap_or(true));
        assert_eq!(s(&row(&conn, "p1"), "status"), "pending");
        assert_eq!(s(&row(&conn, "a1"), "status"), "applied");
        assert!(release_delivered_steers(&conn, "t1").is_empty(), "idempotent");
    }
}

#[cfg(test)]
mod auto_workflow_decision_tests {
    use super::*;

    fn conn_with_auto_task(task_id: &str, workflow: &str, project: &Value) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init_schema(&conn);
        let cfg = Config::load();
        let snapshot = crate::workflows::snapshot_for_new_task(&conn, &cfg, "grp_test", workflow).unwrap_or_default();
        let ts = now_ms();
        conn.execute(
            "INSERT INTO tasks(id,code,title,prompt,status,stage,group_id,workflow,workflow_config,workflow_source,project_source,project_snapshot,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![task_id, format!("TEST-{}", task_id), "测试任务", "测试 prompt", "queued", "queued", "grp_test", workflow, snapshot, "auto", "semantic", project.to_string(), ts, ts],
        ).unwrap();
        conn
    }

    fn task_row(conn: &rusqlite::Connection, id: &str) -> Value {
        q1(conn, "SELECT * FROM tasks WHERE id=?", &[&id]).unwrap()
    }

    #[test]
    fn qa_semantic_answer_wins_over_project_default_dev_and_pins_answer_snapshot() {
        let project = json!({"id": "proj_demo", "name": "示例项目", "defaultWorkflow": "dev"});
        let conn = conn_with_auto_task("t1", "doc", &project);
        let cfg = Config::load();
        let choice = apply_auto_workflow_decision(&conn, &cfg, "grp_test", "t1", "doc", &project, Ok(("answer", 0.93, "概念/方案性答疑"))).expect("updated");
        assert_eq!(choice.workflow, "answer");
        assert_eq!(choice.source, "semantic");

        let t = task_row(&conn, "t1");
        assert_eq!(s(&t, "workflow"), "answer");
        assert_eq!(s(&t, "workflow_source"), "semantic");
        assert_eq!(s(&t, "workflow_reason"), "概念/方案性答疑");
        assert!((t.get("workflow_confidence").and_then(|v| v.as_f64()).unwrap_or(0.0) - 0.93).abs() < 1e-9);
        let wf: Value = serde_json::from_str(&s(&t, "workflow_config")).unwrap();
        assert_eq!(wf.get("id").and_then(|v| v.as_str()), Some("answer"), "snapshot must be rebuilt for answer");
        let ev = q1(&conn, "SELECT text FROM events WHERE task_id='t1' AND type='workflow_classified' ORDER BY id DESC LIMIT 1", &[]).unwrap();
        assert!(s(&ev, "text").contains("主 Agent 语义识别工作流 → answer"), "got: {}", s(&ev, "text"));
    }

    #[test]
    fn project_default_applies_when_semantic_is_standard_or_unavailable() {
        let project = json!({"id": "proj_demo", "name": "示例项目", "defaultWorkflow": "dev"});
        let cases: [Result<(&str, f64, &str), &str>; 2] = [
            Ok(("standard", 0.5, "不确定")),
            Err("classifier timeout"),
        ];
        for (i, semantic) in cases.into_iter().enumerate() {
            let tid = format!("t{}", i + 2);
            let conn = conn_with_auto_task(&tid, "doc", &project);
            let cfg = Config::load();
            let choice = apply_auto_workflow_decision(&conn, &cfg, "grp_test", &tid, "doc", &project, semantic).expect("updated");
            assert_eq!((choice.workflow.as_str(), choice.source), ("dev", "project-default"));
            let t = task_row(&conn, &tid);
            assert_eq!(s(&t, "workflow"), "dev");
            assert_eq!(s(&t, "workflow_source"), "project-default");
            let wf: Value = serde_json::from_str(&s(&t, "workflow_config")).unwrap();
            assert_eq!(wf.get("id").and_then(|v| v.as_str()), Some("dev"));
            let ev = q1(&conn, "SELECT text FROM events WHERE task_id=? AND type='workflow_classified'", &[&tid]).unwrap();
            assert!(s(&ev, "text").contains("按项目默认工作流 → dev（示例项目）"), "got: {}", s(&ev, "text"));
        }
    }

    #[test]
    fn no_project_default_keeps_keyword_fallback_and_source_guard_blocks_overwrite() {
        let project = json!({"id": "proj_plain", "name": "普通项目", "defaultWorkflow": ""});
        let conn = conn_with_auto_task("t9", "doc", &project);
        let cfg = Config::load();
        let choice = apply_auto_workflow_decision(&conn, &cfg, "grp_test", "t9", "doc", &project, Err("timeout")).expect("updated");
        assert_eq!((choice.workflow.as_str(), choice.source), ("doc", "keyword-fallback"));
        assert_eq!(s(&task_row(&conn, "t9"), "workflow_source"), "keyword-fallback");
        // workflow_source is no longer `auto` → another decision must not overwrite it.
        assert!(apply_auto_workflow_decision(&conn, &cfg, "grp_test", "t9", "doc", &project, Ok(("answer", 0.9, "x"))).is_none());
        assert_eq!(s(&task_row(&conn, "t9"), "workflow"), "doc");
    }
}



#[cfg(test)]
mod dcp_reminder_tests {
    use super::*;

    #[test]
    fn strip_dcp_reminders_removes_plugin_banner_but_keeps_agent_answer() {
        let raw = "<dcp-system-reminder>\nCRITICAL WARNING: MAX CONTEXT LIMIT REACHED\nYou MUST use the `compress` tool now.\n</dcp-system-reminder>**结论**：可行，但需要扩展 filter。\n\n**要点**\n- 方案一";
        let cleaned = strip_dcp_reminders(raw);
        assert!(!cleaned.contains("CRITICAL WARNING") && !cleaned.contains("dcp-system-reminder"), "{}", cleaned);
        assert!(cleaned.starts_with("**结论**：可行"), "{}", cleaned);
        assert!(cleaned.contains("方案一"));
        // compact_text (stage summaries) must never persist the reminder either.
        let stored = compact_text(raw, 1400);
        assert!(!stored.contains("MAX CONTEXT"), "{}", stored);
        assert!(stored.contains("可行"));
    }
}

#[cfg(test)]
mod archive_lifecycle_tests {
    use super::*;

    fn memory_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init_schema(&conn);
        conn
    }

    #[test]
    fn archive_transition_preserves_records_and_makes_task_readonly() {
        let conn = memory_db();
        // Seed a rich in-flight task: history + in-flight stage/attempt + active sessions +
        // open question + pending/delivered inputs + a completed input and passed stage.
        conn.execute("INSERT INTO tasks(id,code,title,prompt,status,stage,created_at,updated_at) VALUES('t1','PUCK-1','归档测试','做一个东西','building','builder',1,1)", []).unwrap();
        conn.execute("INSERT INTO events(task_id,type,text,created_at) VALUES('t1','task_created','创建',1)", []).unwrap();
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('run1','t1','builder','running',1)", []).unwrap();
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at,ended_at) VALUES('run0','t1','builder','succeeded',1,2)", []).unwrap();
        conn.execute("INSERT INTO artifacts(id,task_id,name,path,category,created_at) VALUES('a1','t1','answer.md','answer.md','deliverable',1)", []).unwrap();
        conn.execute("INSERT INTO sessions(id,kind,task_id,role,status,created_at) VALUES('s-task','task','t1','puck','active',1)", []).unwrap();
        conn.execute("INSERT INTO sessions(id,kind,task_id,role,status,created_at) VALUES('s-agent','agent','t1','builder','active',1)", []).unwrap();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at) VALUES('i-pending','t1','补充','steer','pending',1)", []).unwrap();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at) VALUES('i-delivered','t1','插话','steer','delivered',2)", []).unwrap();
        conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at) VALUES('i-applied','t1','旧补充','steer','applied',3)", []).unwrap();
        conn.execute("INSERT INTO decision_requests(id,task_id,kind,question,status,created_at) VALUES('d1','t1','question','要继续吗','open',1)", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status,verdict) VALUES('st0','t1',1,'plan','方案','builder','passed','PASS')", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status) VALUES('st1','t1',2,'impl','开发','builder','running')", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status) VALUES('st2','t1',3,'review','评审','reviewer','pending')", []).unwrap();
        conn.execute("INSERT INTO stage_attempts(id,task_id,stage_id,attempt_no,role,status,started_at) VALUES('at1','t1','st1',1,'builder','running',1)", []).unwrap();

        let out = persist_archive_transition(&conn, "t1", 9999, "building", "panel").unwrap();
        assert_eq!(s(&out, "status"), "archived");
        assert_eq!(out.get("archived_at").and_then(|v| v.as_i64()), Some(9999));
        assert_eq!(s(&out, "archived_from_status"), "building");
        assert_eq!(out.get("updated_at").and_then(|v| v.as_i64()), Some(9999));
        assert_eq!(s(&get_task(&conn, "t1").unwrap(), "status"), "archived");
        assert_eq!(get_task(&conn, "t1").unwrap().get("archived_at").and_then(|v| v.as_i64()), Some(9999));

        // All process records and deliverables survive (nothing deleted).
        assert_eq!(q(&conn, "SELECT * FROM runs", &[]).len(), 2);
        assert_eq!(s(&q1(&conn, "SELECT * FROM runs WHERE id='run1'", &[]).unwrap(), "status"), "cancelled");
        assert_eq!(s(&q1(&conn, "SELECT * FROM runs WHERE id='run0'", &[]).unwrap(), "status"), "succeeded", "completed history stays intact");
        assert_eq!(q(&conn, "SELECT * FROM artifacts", &[]).len(), 1);
        assert!(q(&conn, "SELECT * FROM events WHERE task_id='t1' AND type='archived'", &[]).len() == 1);

        // Nothing remains executable / queued.
        assert!(q(&conn, "SELECT * FROM sessions WHERE task_id='t1' AND status='active'", &[]).is_empty());
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_inputs WHERE id='i-pending'", &[]).unwrap(), "status"), "discarded");
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_inputs WHERE id='i-delivered'", &[]).unwrap(), "status"), "discarded");
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_inputs WHERE id='i-applied'", &[]).unwrap(), "status"), "applied", "historical input stays applied");
        assert_eq!(q(&conn, "SELECT * FROM decision_requests WHERE task_id='t1' AND status='open'", &[]).len(), 0);
        assert_eq!(s(&q1(&conn, "SELECT * FROM decision_requests WHERE id='d1'", &[]).unwrap(), "status"), "answered");
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_stages WHERE id='st0'", &[]).unwrap(), "status"), "passed");
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_stages WHERE id='st1'", &[]).unwrap(), "status"), "cancelled");
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_stages WHERE id='st2'", &[]).unwrap(), "status"), "pending");
        assert_eq!(s(&q1(&conn, "SELECT * FROM stage_attempts WHERE id='at1'", &[]).unwrap(), "status"), "cancelled");

        // Transition is idempotent and never duplicates the archive event.
        let again = persist_archive_transition(&conn, "t1", 10001, "building", "panel").unwrap();
        assert_eq!(s(&again, "status"), "archived");
        assert_eq!(again.get("archived_at").and_then(|v| v.as_i64()), Some(9999), "original archive time preserved");
        assert_eq!(q(&conn, "SELECT * FROM events WHERE task_id='t1' AND type='archived'", &[]).len(), 1);
    }

    #[test]
    fn auto_archive_sweep_archives_only_done_or_cancelled_tasks_older_than_retention() {
        let conn = memory_db();
        let now = 1_800_000_000_000i64;
        let day = 24 * 60 * 60 * 1000i64;
        let old = now - 8 * day;
        let recent = now - 6 * day;
        let boundary = now - 7 * day;
        let insert = |id: &str, code: &str, status: &str, signed: Option<i64>, updated: i64| {
            conn.execute("INSERT INTO tasks(id,code,title,prompt,status,stage,created_at,updated_at,signed_at) VALUES(?,?,?,?,?,?,?,?,?)",
                rusqlite::params![id, code, format!("任务 {code}"), "测试自动归档", status, status, updated, updated, signed]).unwrap();
        };
        insert("t-done-old", "A-1", "done", Some(old), now - 1000); // signed long ago, updated recently → still old
        insert("t-done-recent", "A-2", "done", Some(recent), recent);
        insert("t-done-boundary", "A-3", "done", Some(boundary), boundary); // exactly 7 days → not "older than"
        insert("t-done-legacy", "A-4", "done", None, old); // legacy row without signed_at → updated_at fallback
        insert("t-cancelled-old", "A-5", "cancelled", None, old);
        insert("t-cancelled-recent", "A-6", "cancelled", None, recent);
        insert("t-awaiting-old", "A-7", "awaiting_signoff", None, old);
        insert("t-failed-old", "A-8", "failed", None, old);
        insert("t-archived-old", "A-9", "archived", None, old);
        // rich history on one auto-archived task must be preserved
        conn.execute("INSERT INTO events(task_id,type,text,created_at) VALUES('t-done-old','delivered','交付',1)", []).unwrap();
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('run-a','t-done-old','builder','succeeded',1)", []).unwrap();
        conn.execute("INSERT INTO artifacts(id,task_id,name,path,category,created_at) VALUES('art-a','t-done-old','answer.md','answer.md','deliverable',1)", []).unwrap();
        conn.execute("INSERT INTO sessions(id,kind,task_id,status,created_at) VALUES('sess-a','task','t-done-old','active',1)", []).unwrap();

        let archived = auto_archive_stale_conn(&conn, now, 7 * day);
        let mut got = archived.clone();
        got.sort();
        assert_eq!(got, vec!["A-1", "A-4", "A-5"], "only strictly older done/cancelled tasks are auto-archived: {:?}", archived);

        for (id, from) in [("t-done-old", "done"), ("t-done-legacy", "done"), ("t-cancelled-old", "cancelled")] {
            let t = get_task(&conn, id).unwrap();
            assert_eq!(s(&t, "status"), "archived", "{id}");
            assert_eq!(t.get("archived_at").and_then(|v| v.as_i64()), Some(now), "{id}");
            assert_eq!(s(&t, "archived_from_status"), from, "{id}");
            let ev = q1(&conn, "SELECT meta, text FROM events WHERE task_id=? AND type='archived' ORDER BY id DESC LIMIT 1", &[&id]).unwrap();
            let meta: Value = serde_json::from_str(s(&ev, "meta").as_str()).unwrap();
            assert_eq!(s(&meta, "via"), "auto", "{id}");
            assert_eq!(s(&meta, "fromStatus"), from, "{id}");
            assert!(s(&ev, "text").contains("自动归档"), "{id}: {}", s(&ev, "text"));
        }
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='t-done-recent'", &[]).unwrap(), "status"), "done");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='t-done-boundary'", &[]).unwrap(), "status"), "done", "exactly 7 days is not older than 7 days");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='t-cancelled-recent'", &[]).unwrap(), "status"), "cancelled");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='t-awaiting-old'", &[]).unwrap(), "status"), "awaiting_signoff");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='t-failed-old'", &[]).unwrap(), "status"), "failed");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='t-archived-old'", &[]).unwrap(), "status"), "archived");
        // History + deliverable preserved for auto-archived tasks; session no longer active.
        assert_eq!(q(&conn, "SELECT * FROM runs WHERE task_id='t-done-old'", &[]).len(), 1);
        assert_eq!(q(&conn, "SELECT * FROM artifacts WHERE task_id='t-done-old'", &[]).len(), 1);
        assert_eq!(q(&conn, "SELECT * FROM events WHERE task_id='t-done-old' AND type='delivered'", &[]).len(), 1);
        assert_eq!(s(&q1(&conn, "SELECT * FROM sessions WHERE id='sess-a'", &[]).unwrap(), "status"), "archived");
        // Idempotent: a second sweep yields nothing.
        assert!(auto_archive_stale_conn(&conn, now, 7 * day).is_empty());
    }

    #[test]
    fn auto_archive_uses_each_workspaces_configured_retention_days() {
        let conn = memory_db();
        let now = 1_800_000_000_000i64;
        let day = 24 * 60 * 60 * 1000i64;
        conn.execute("INSERT INTO groups(id,name,description,created_at,updated_at,auto_archive_days) VALUES('g3','三天空间','',1,1,3)", []).unwrap();
        conn.execute("INSERT INTO groups(id,name,description,created_at,updated_at,auto_archive_days) VALUES('g10','十天空间','',1,1,10)", []).unwrap();
        conn.execute("INSERT INTO groups(id,name,description,created_at,updated_at) VALUES('gdef','默认空间','',1,1)", []).unwrap();
        let insert = |id: &str, code: &str, gid: &str, status: &str, age_days: i64| {
            let ts = now - age_days * day;
            conn.execute("INSERT INTO tasks(id,code,title,prompt,status,stage,group_id,created_at,updated_at,signed_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params![id, code, format!("任务 {code}"), "测试", status, status, gid, ts, ts, if status == "done" { Some(ts) } else { None }]).unwrap();
        };
        insert("a3-old", "G3-1", "g3", "done", 4);       // > 3d → archive
        insert("a3-new", "G3-2", "g3", "done", 2);       // < 3d → keep
        insert("a10-old", "G10-1", "g10", "done", 4);    // < 10d → keep (would archive under default 7)
        insert("a10-recent", "G10-2", "g10", "cancelled", 2);
        insert("adef-old", "GD-1", "gdef", "done", 8);   // default 7d → archive
        insert("adef-new", "GD-2", "gdef", "cancelled", 6); // default 7d → keep
        insert("a10-old-cancel", "G10-3", "g10", "cancelled", 11); // > 10d → archive

        let mut got = auto_archive_grouped_conn(&conn, now, None);
        got.sort();
        assert_eq!(got, vec!["G10-3", "G3-1", "GD-1"], "each workspace uses its own days: {:?}", got);
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='a10-old'", &[]).unwrap(), "status"), "done", "10d workspace keeps 4d-old task");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='a3-new'", &[]).unwrap(), "status"), "done");
        assert_eq!(s(&q1(&conn, "SELECT * FROM tasks WHERE id='adef-new'", &[]).unwrap(), "status"), "cancelled");

        // Changing the workspace setting takes effect on the next sweep without restart.
        conn.execute("UPDATE groups SET auto_archive_days=3 WHERE id='g10'", []).unwrap();
        let mut got2 = auto_archive_grouped_conn(&conn, now, None);
        got2.sort();
        assert_eq!(got2, vec!["G10-1"], "g10 now 3 days → its 4d-old done task archives");
        assert!(auto_archive_grouped_conn(&conn, now, None).is_empty());

        // Explicit override (ops/tests) applies one fixed window to every workspace.
        insert("a-override", "GOV-1", "g10", "done", 1);
        let mut got3 = auto_archive_grouped_conn(&conn, now, Some(day / 2));
        got3.sort();
        assert_eq!(got3, vec!["G10-2", "G3-2", "GD-2", "GOV-1"], "override 0.5d archives every remaining terminal task older than 12h");
    }
}

#[cfg(test)]
mod subagent_mechanism_tests {
    use super::*;

    fn mem_runs_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE runs (id TEXT PRIMARY KEY, task_id TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'builder', status TEXT NOT NULL DEFAULT 'running', started_at INTEGER NOT NULL);").unwrap();
        conn
    }

    #[test]
    fn subagent_role_inherits_caller_and_explicit_override_is_allowed() {
        // PUCK-28 regression: a Reviewer's subagent used to be recorded as Builder because the
        // default role was hard-coded. It must inherit the caller role.
        assert_eq!(resolve_subagent_roles("", Some("reviewer"), Some("builder")).unwrap(), ("reviewer".into(), "reviewer".into()));
        assert_eq!(resolve_subagent_roles("", None, Some("reviewer")).unwrap(), ("reviewer".into(), "reviewer".into()));
        // Explicit --role keeps the parent label but runs with the requested role config.
        assert_eq!(resolve_subagent_roles("builder", Some("reviewer"), Some("reviewer")).unwrap(), ("reviewer".into(), "builder".into()));
        // No hint and no running stage → last-resort builder.
        assert_eq!(resolve_subagent_roles("", None, None).unwrap(), ("builder".into(), "builder".into()));
        // Invalid roles and garbage hints are rejected / ignored.
        assert!(resolve_subagent_roles("admin", Some("reviewer"), None).is_err());
        assert_eq!(resolve_subagent_roles("", Some("bogus"), Some("tester")).unwrap(), ("tester".into(), "tester".into()));
    }

    #[test]
    fn running_stage_role_ignores_subagent_and_finished_runs() {
        let conn = mem_runs_conn();
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('r1','t1','builder','succeeded',100)", []).unwrap();
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('r2','t1','reviewer','running',200)", []).unwrap();
        // A newer subagent run shares the task but is not a stage run.
        conn.execute("INSERT INTO runs(id,task_id,role,status,started_at) VALUES('r3','t1','subagent','running',300)", []).unwrap();
        assert_eq!(running_stage_role(&conn, "t1").as_deref(), Some("reviewer"));
        conn.execute("UPDATE runs SET status='succeeded' WHERE id='r2'", []).unwrap();
        assert_eq!(running_stage_role(&conn, "t1"), None);
        assert_eq!(running_stage_role(&conn, "other-task"), None);
    }

    fn sh_ok(cmd: &str) -> bool {
        std::process::Command::new("bash").arg("-c").arg(cmd).status().map(|s| s.success()).unwrap_or(false)
    }

    /// Run the generated `./puck-subagent` script against a fake `curl` and assert the PUCK-28
    /// regressions stay fixed: `--help` prints usage and never dispatches; unknown flags do not
    /// become prompts; the caller role is inherited; nested spawns are refused.
    #[test]
    fn subagent_cli_help_never_dispatches_and_forwards_role_depth_context() {
        if !sh_ok("command -v python3 >/dev/null 2>&1 && command -v bash >/dev/null 2>&1") {
            eprintln!("skip: bash/python3 unavailable for puck-subagent CLI test");
            return;
        }
        let dir = std::env::temp_dir().join(format!("puck-subagent-cli-test-{}-{}", now_ms(), std::process::id()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script_path = dir.join("puck-subagent");
        let script = SUBAGENT_CLI_TEMPLATE.replace("__CODE__", "PUCK-TEST").replace("__GROUP__", "grp_test").replace("__BASE__", "http://127.0.0.1:9");
        std::fs::write(&script_path, &script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fake_curl = format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > \"{d}/curl.args\"\nprev=\"\"\nfor a in \"$@\"; do\n  if [[ \"$prev\" == \"-d\" ]]; then printf '%s' \"$a\" > \"{d}/curl.body\"; fi\n  prev=\"$a\"\ndone\nprintf '{{\"ok\":true,\"output\":\"stub output\"}}'\n",
            d = dir.display()
        );
        let curl_path = bin.join("curl");
        std::fs::write(&curl_path, fake_curl).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&curl_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_env = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
        let body_file = dir.join("curl.body");
        let run = |args: &[&str], envs: &[(&str, &str)]| -> std::process::Output {
            let mut c = std::process::Command::new("bash");
            c.arg(&script_path).args(args).env("PATH", &path_env);
            c.env_remove("PUCK_AGENT_ROLE").env_remove("PUCK_SUBAGENT_DEPTH");
            for (k, v) in envs { c.env(k, v); }
            c.output().unwrap()
        };

        // `--help` / `-h`: usage on stdout, exit 0, and crucially NO subagent dispatched.
        for flag in ["--help", "-h"] {
            let o = run(&[flag], &[]);
            assert!(o.status.success(), "{flag} must exit 0: {:?}", o.status.code());
            let out = String::from_utf8_lossy(&o.stdout);
            assert!(out.contains("用法:") && out.contains("--prompt") && out.contains("--role"), "{flag} usage: {out}");
            assert!(!body_file.exists(), "{flag} must not dispatch a subagent");
        }
        // Missing prompt / unknown flag / unknown role fail fast with usage, never a dispatch.
        for args in [vec![], vec!["--bogus"], vec!["--prompt", "x", "--role", "admin"]] {
            let o = run(&args, &[]);
            assert_eq!(o.status.code(), Some(2), "args={args:?} stderr={}", String::from_utf8_lossy(&o.stderr));
            assert!(!body_file.exists(), "args={args:?} must not dispatch");
        }
        // Default role inherits the caller stage role from PUCK_AGENT_ROLE.
        let o = run(&["--prompt", "请独立复核 envoy 改动"], &[("PUCK_AGENT_ROLE", "reviewer"), ("PUCK_SUBAGENT_DEPTH", "0")]);
        assert!(o.status.success(), "stderr={}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "stub output");
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&body_file).unwrap()).unwrap();
        assert_eq!(body["role"], json!("reviewer"));
        assert_eq!(body["parentRole"], json!("reviewer"));
        assert_eq!(body["depth"], json!(0));
        assert_eq!(body["prompt"], json!("请独立复核 envoy 改动"));
        // Explicit --role override keeps parentRole = caller.
        let o = run(&["--prompt", "x", "--role", "builder"], &[("PUCK_AGENT_ROLE", "reviewer")]);
        assert!(o.status.success());
        let body: Value = serde_json::from_str(&std::fs::read_to_string(&body_file).unwrap()).unwrap();
        assert_eq!(body["role"], json!("builder"));
        assert_eq!(body["parentRole"], json!("reviewer"));
        // A subagent (PUCK_SUBAGENT_DEPTH=1) may not spawn more subagents.
        std::fs::remove_file(&body_file).unwrap();
        let o = run(&["--prompt", "x"], &[("PUCK_AGENT_ROLE", "builder"), ("PUCK_SUBAGENT_DEPTH", "1")]);
        assert_eq!(o.status.code(), Some(3));
        assert!(!body_file.exists(), "nested subagent must not dispatch");
        assert!(String::from_utf8_lossy(&o.stderr).contains("禁止嵌套"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod pricing_session_parse_tests {
    use super::*;

    #[test]
    fn dsh_transcript_reads_tokens_and_real_model_within_run_window() {
        let text = [
            r#"{"type":"assistant/message","time":100,"data":{"usage":{"inputTokens":999,"outputTokens":999,"cacheReadTokens":999,"totalTokens":2997}}}"#,
            r#"{"type":"request/header","time":2000,"data":{"header":{"config":{"provider":"deepseek-official","model":"deepseek-v4-flash"}}}}"#,
            r#"{"type":"assistant/message","time":2500,"data":{"usage":{"inputTokens":100,"outputTokens":20,"cacheReadTokens":300,"cacheWriteTokens":4,"totalTokens":424}}}"#,
            r#"{"type":"request/header","time":5000,"data":{"header":{"config":{"provider":"deepseek-official","model":"deepseek-v4-pro"}}}}"#,
        ].join("\n");
        let bounded = parse_dsh_session_text(&text, 2000, 3000);
        assert_eq!(bounded.input, 100);
        assert_eq!(bounded.output, 20);
        assert_eq!(bounded.cached, 304);
        assert_eq!(bounded.total, 424);
        assert_eq!(bounded.model, "deepseek-v4-flash");
        assert_eq!(bounded.provider, "deepseek-official");
        // Live run passes ended_at=0: latest model in the session window wins.
        let live = parse_dsh_session_text(&text, 2000, 0);
        assert_eq!(live.model, "deepseek-v4-pro");
        // No matching events at all -> empty info (callers fall back to old labels).
        let empty = parse_dsh_session_text(&text, 9000, 9500);
        assert_eq!(empty.model, "");
        assert_eq!(empty.total, 0);
    }
}
