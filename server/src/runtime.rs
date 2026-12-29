//! Runtime (execution plane) for Puck.
//!
//! Platform owns DB / routing / pipeline. Runtime owns the actual coding-agent
//! CLI processes (DSH ACP, opencode ACP, pi RPC, Codex CLI), streams trace events and returns results.
//! The same execute code can run inside `puck-runtime` (separate process/service, default)
//! or embedded in the platform when `PUCK_RUNTIME_URL` is empty / `local`.
use axum::{extract::{Path, Query, State as AxState}, http::StatusCode, response::{IntoResponse, Response}, routing::{get, post}, Json, Router};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};

use crate::acp::{self, AcpOptions, AgentResult, TraceEvent};
use crate::cli_probe;
use crate::codex;
use crate::pi::{self, PiOptions};

fn now_ms() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }

/// MCP env arrives from `acp_mcp_servers` as ACP's `[{name, value}]` array, while some
/// executors (pi / opencode) take a plain `{name: value}` map. Accept either shape.
fn mcp_env_map(s: &Value) -> serde_json::Map<String, Value> {
    let mut env = serde_json::Map::new();
    match s.get("env") {
        Some(Value::Object(o)) => { for (k, v) in o { env.insert(k.clone(), v.clone()); } }
        Some(Value::Array(arr)) => {
            for e in arr {
                if let (Some(k), Some(v)) = (e.get("name").and_then(|x| x.as_str()), e.get("value").and_then(|x| x.as_str())) {
                    env.insert(k.to_string(), json!(v));
                }
            }
        }
        _ => {}
    }
    env
}

// ---------------------------------------------------------------------------
// Active agent CLI process registry (for clean shutdown after interruption)
// ---------------------------------------------------------------------------
fn active_acp_pids() -> &'static Mutex<HashSet<u32>> {
    static PIDS: std::sync::OnceLock<Mutex<HashSet<u32>>> = std::sync::OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Unregisters an ACP child pid on every exit path (normal return / error / cancel).
struct AcpChildGuard(Option<u32>);
impl Drop for AcpChildGuard {
    fn drop(&mut self) { if let Some(pid) = self.0 { active_acp_pids().lock().unwrap().remove(&pid); } }
}

/// Kill every still-running agent CLI process group (used on Runtime SIGTERM/SIGINT).
/// ACP children are started with `process_group(0)`, so `-pid` targets the whole group.
pub fn kill_active_acp_children() -> usize {
    let pids: Vec<u32> = active_acp_pids().lock().unwrap().iter().cloned().collect();
    for pid in &pids {
        let _ = std::process::Command::new("kill").args(["-9", &format!("-{}", pid)]).status();
    }
    pids.len() + codex::kill_active_children()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRequest {
    pub run_id: String,
    pub task_code: String,
    pub role: String,
    pub executor: String,
    pub cwd: String,
    pub prompt: String,
    pub session_id: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    #[serde(default)]
    pub dsh_agents_home: String,
    #[serde(default)]
    pub dsh_bin: String,
    #[serde(default)]
    pub dsh_args: Vec<String>,
    #[serde(default)]
    pub pi_session_dir: String,
    #[serde(default)]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResponse {
    pub result: AgentResult,
    #[serde(default)]
    pub resumed: bool,
}



// ---------------------------------------------------------------------------
// opencode token accounting: opencode ACP `usage_update` only reports context used/size + cost.
// Actual token totals live in opencode's SQLite DB (`session_v2.tokens_*`), so read the delta
// for the ACP session id before/after the prompt and fill input/output/cached/reasoning/total.
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, Default)]
struct OcTokens { input: i64, output: i64, cached: i64, thought: i64, cost: f64 }

fn opencode_db_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("OPENCODE_DB_PATH") { let p = std::path::PathBuf::from(p); if p.is_file() { return Some(p); } }
    let home = std::env::var("HOME").ok()?;
    let p = std::path::PathBuf::from(home).join(".local/share/opencode/opencode.db");
    if p.is_file() { Some(p) } else { None }
}

fn opencode_tokens(session_id: &str) -> Option<OcTokens> {
    let path = opencode_db_path()?;
    let conn = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(1200));
    conn.query_row("SELECT COALESCE(tokens_input,0), COALESCE(tokens_output,0), COALESCE(tokens_cache_read,0)+COALESCE(tokens_cache_write,0), COALESCE(tokens_reasoning,0), CAST(COALESCE(cost,0) AS REAL) FROM session_v2 WHERE id=?1", [session_id], |r| Ok(OcTokens { input: r.get(0)?, output: r.get(1)?, cached: r.get(2)?, thought: r.get(3)?, cost: r.get(4)? })).ok()
}

/// The model actually used by an opencode session, normalized to `provider/id`
/// (e.g. `deepseek/deepseek-flash`), from opencode's `session_v2.model` JSON column.
pub fn opencode_session_model(session_id: &str) -> Option<String> {
    let path = opencode_db_path()?;
    let conn = rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(1200));
    let raw: String = conn.query_row("SELECT COALESCE(model,'') FROM session_v2 WHERE id=?1", [session_id], |r| r.get(0)).ok()?;
    parse_opencode_session_model(&raw)
}

/// Normalize opencode `session_v2.model` JSON (`{"id":"deepseek-flash","providerID":"deepseek",...}`)
/// into `provider/id`; returns None for empty/invalid values.
pub fn parse_opencode_session_model(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let id = v.get("id").and_then(|x| x.as_str())?.trim();
    if id.is_empty() { return None; }
    let prov = v.get("providerID").and_then(|x| x.as_str()).unwrap_or("").trim();
    Some(if prov.is_empty() { id.to_string() } else { format!("{}/{}", prov, id) })
}

/// Build the skills index for opencode (AGENTS instructions) from the platform-materialized skills root.
fn build_opencode_skills_index(dsh_agents_home: &str) -> Option<String> {
    let root = std::path::Path::new(dsh_agents_home).join("skills");
    if !root.is_dir() { return None; }
    let mut entries: Vec<(String, String, String)> = vec![];
    if let Ok(rd) = std::fs::read_dir(&root) {
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() { continue; }
            let name = e.file_name().to_string_lossy().to_string();
            let skill_md = p.join("SKILL.md");
            if !skill_md.is_file() { continue; }
            let text = std::fs::read_to_string(&skill_md).unwrap_or_default();
            let mut desc = String::new();
            for line in text.lines().take(30) {
                if let Some(rest) = line.strip_prefix("description:") { desc = rest.trim().trim_matches('"').trim_matches('\'').chars().take(240).collect(); break; }
            }
            entries.push((name, desc, skill_md.to_string_lossy().to_string()));
        }
    }
    if entries.is_empty() { return None; }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut md = String::from("# Puck 平台 Skills（当前工作空间启用）\n\n以下是本任务工作区可用的平台 Skills。需要某个技能时，先阅读对应 `SKILL.md` 全文，再严格按其中的说明执行（例如某个技能用于读取文档或调用外部工具）。\n\n");
    for (name, desc, path) in &entries {
        md.push_str(&format!("- **{}** — {} — `{}`\n", name, if desc.is_empty() { "（见 SKILL.md）" } else { desc }, path));
    }
    let out = root.join("opencode-skills.md");
    std::fs::write(&out, md).ok()?;
    Some(out.to_string_lossy().to_string())
}

/// Prepare an isolated pi agent dir for one run: auth/models-store symlinks + minimal settings + mcp.json.
/// Returns (agent_dir, skills_root). The caller removes agent_dir after the run.
fn prepare_pi_agent(req: &ExecRequest) -> (Option<String>, Option<String>) {
    let skills_root = if req.dsh_agents_home.trim().is_empty() { None } else {
        let p = std::path::Path::new(req.dsh_agents_home.trim_end_matches('/')).join("skills");
        if p.is_dir() { Some(p.to_string_lossy().to_string()) } else { None }
    };
    let parent = std::path::Path::new(&req.pi_session_dir).parent().map(|p| p.to_path_buf()).unwrap_or_else(|| std::env::temp_dir());
    let adir = parent.join(format!("pi-agent-{}", req.run_id));
    let _ = std::fs::create_dir_all(&adir);
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let src = std::path::Path::new(&home).join(".pi").join("agent");
    for f in ["auth.json", "models-store.json"] {
        let from = src.join(f); let to = adir.join(f);
        if from.exists() && !to.exists() {
            #[cfg(unix)]
            { let _ = std::os::unix::fs::symlink(&from, &to); }
            #[cfg(not(unix))]
            { let _ = std::fs::copy(&from, &to); }
        }
    }
    let _ = std::fs::write(adir.join("settings.json"), r#"{"defaultProvider":"deepseek","defaultModel":"deepseek-flash"}"#);
    let mut servers = serde_json::Map::new();
    for s in &req.mcp_servers {
        let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("mcp").to_string();
        let typ = s.get("type").and_then(|v| v.as_str()).unwrap_or("http");
        if typ == "stdio" {
            let env = mcp_env_map(s);
            servers.insert(name, serde_json::json!({"command": s.get("command").cloned().unwrap_or(serde_json::json!("")), "args": s.get("args").cloned().unwrap_or(serde_json::json!([])), "env": env, "exposure": "direct"}));
        } else {
            let mut headers = serde_json::Map::new();
            if let Some(arr) = s.get("headers").and_then(|v| v.as_array()) {
                for h in arr {
                    let k = h.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let v = h.get("value").and_then(|v| v.as_str()).unwrap_or("");
                    if !k.is_empty() { headers.insert(k.to_string(), serde_json::json!(v)); }
                }
            }
            servers.insert(name, serde_json::json!({"url": s.get("url").cloned().unwrap_or(serde_json::json!("")), "headers": headers, "exposure": "direct"}));
        }
    }
    if !servers.is_empty() { let _ = std::fs::write(adir.join("mcp.json"), serde_json::json!({"mcpServers": servers}).to_string()); }
    (Some(adir.to_string_lossy().to_string()), skills_root)
}

/// opencode-dcp's default `compress.maxContextLimit` is an absolute 100000 tokens (README:
/// "if your model has a smaller context window, lower the limits"). That default predates our
/// 1,000,000-token deepseek-flash model, so it injects "MAX CONTEXT LIMIT REACHED" at ~10% of
/// the real window. Write a project-level DCP config (hidden `.opencode/` is excluded from
/// deliverables) using percentages of the model window, aligned with Puck's default 70% soft
/// handoff threshold: min 35% / max 70% (i.e. 350k / 700k tokens on a 1M model).
fn ensure_opencode_dcp_config(cwd: &str) {
    if cwd.trim().is_empty() { return; }
    let dir = std::path::Path::new(cwd).join(".opencode");
    if std::fs::create_dir_all(&dir).is_err() { return; }
    let content = r#"{
  "$schema": "https://raw.githubusercontent.com/Opencode-DCP/opencode-dynamic-context-pruning/master/dcp.schema.json",
  "compress": { "maxContextLimit": "70%", "minContextLimit": "35%" }
}
"#;
    let _ = std::fs::write(dir.join("dcp.jsonc"), content);
}

/// Build the XDG config dir used for Puck's opencode runs: mirror every entry from the
/// operator's real config dir (go/env → internal GOPROXY, gh/pip/uv/mcporter …) except
/// `opencode` itself, so child shell commands keep their normal tool configuration while
/// opencode starts from an empty global config (Puck injects its own via
/// OPENCODE_CONFIG_CONTENT). Existing real dirs created by earlier runs (e.g. `go/telemetry`)
/// are merged entry-by-entry instead of replaced.
fn mirror_xdg_config_except_opencode(base_cfg: &std::path::Path, iso_cfg: &std::path::Path) {
    if let Ok(rd) = std::fs::read_dir(base_cfg) {
        for e in rd.flatten() {
            let name = e.file_name();
            if name == "opencode" { continue; }
            let dst = iso_cfg.join(&name);
            let dst_meta = dst.symlink_metadata().ok();
            if dst_meta.is_none() {
                #[cfg(unix)]
                let _ = std::os::unix::fs::symlink(e.path(), &dst);
            } else if dst_meta.map(|m| m.is_dir()).unwrap_or(false) {
                if let Ok(sub) = std::fs::read_dir(e.path()) {
                    for s in sub.flatten() {
                        let target = dst.join(s.file_name());
                        if target.symlink_metadata().is_err() {
                            #[cfg(unix)]
                            let _ = std::os::unix::fs::symlink(s.path(), &target);
                        }
                    }
                }
            }
        }
    }
    let _ = std::fs::create_dir_all(iso_cfg.join("opencode"));
}

/// Environment for every `opencode acp` child — both real runs and the model-catalog probe.
/// The operator's `~/.config/opencode` can load dozens of plugins; with opencode 2.6.x those
/// plugins leave the ACP server with no primary agents (`No primary agents are available` /
/// `CatalogNotReady` on `session/new`). Puck injects its own config through
/// `OPENCODE_CONFIG_CONTENT` and never needs the operator's opencode config, so point
/// `XDG_CONFIG_HOME` at an isolated dir that mirrors the other XDG entries (go/env → internal
/// GOPROXY, gh/pip/uv/mcporter …) but not `opencode` itself.
fn opencode_isolated_env_for(base_cfg: &std::path::Path, iso_cfg: &std::path::Path) -> Vec<(String, String)> {
    let _ = std::fs::create_dir_all(iso_cfg);
    if base_cfg != iso_cfg { mirror_xdg_config_except_opencode(base_cfg, iso_cfg); }
    vec![("XDG_CONFIG_HOME".to_string(), iso_cfg.to_string_lossy().to_string())]
}

fn opencode_isolated_env() -> Vec<(String, String)> {
    let iso_cfg = std::env::temp_dir().join("puck-opencode-config");
    let base_cfg = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    opencode_isolated_env_for(&base_cfg, &iso_cfg)
}

/// Execute one agent turn locally (in this process). Runtime service calls this directly;
/// platform calls it for embedded/local mode.
pub async fn execute_local(req: &ExecRequest, trace_tx: Option<mpsc::UnboundedSender<TraceEvent>>, cancel: watch::Receiver<bool>) -> Result<ExecResponse, String> {
    // Role/depth context for the per-task `./puck-subagent` helper CLI:
    // - PUCK_AGENT_ROLE lets a subagent inherit the caller's stage role (default role) and
    //   lets the platform label "who dispatched this subagent" accurately;
    // - PUCK_SUBAGENT_DEPTH=1 forbids a subagent from spawning more subagents (no recursion).
    let mut agent_env: Vec<(String, String)> = vec![("PUCK_SUBAGENT_DEPTH".to_string(), if req.role == "subagent" { "1" } else { "0" }.to_string())];
    if matches!(req.role.as_str(), "builder" | "reviewer" | "tester") {
        agent_env.push(("PUCK_AGENT_ROLE".to_string(), req.role.clone()));
    }
    if req.executor == "pi-rpc" {
        let pi_sid = req.session_id.clone().unwrap_or_else(|| format!("puck-{}-{}", req.task_code.to_lowercase(), req.role));
        let (agent_dir, skill_dir) = prepare_pi_agent(req);
        let pi = pi::run_pi(PiOptions {
            cwd: req.cwd.clone(), session_id: Some(pi_sid), prompt: req.prompt.clone(), model: req.model.clone(),
            trace_tx, cancel, session_dir: req.pi_session_dir.clone(), timeout_ms: req.timeout_ms,
            agent_dir: agent_dir.clone(), skill_dir, thinking_level: req.reasoning.clone(),
            env: agent_env,
        }).await;
        if let Some(ad) = agent_dir.as_deref() { let _ = std::fs::remove_dir_all(ad); }
        let pi = pi?;
        let result = AgentResult {
            text: pi.text, thought: pi.thought, stop_reason: pi.stop_reason, usage_used: pi.usage_used, usage_size: pi.usage_size,
            input_tokens: pi.input_tokens, output_tokens: pi.output_tokens, cached_tokens: pi.cached_tokens,
            thought_tokens: pi.thought_tokens, total_tokens: pi.total_tokens, cost_usd: pi.cost_usd, tools: pi.tools,
            duration_ms: pi.duration_ms, external_session_id: pi.session_id, cancelled: pi.cancelled,
        };
        return Ok(ExecResponse { result, resumed: true });
    }
    if req.executor == "codex-cli" {
        let r = codex::run_codex(codex::CodexOptions {
            run_id: req.run_id.clone(), cwd: req.cwd.clone(), session_id: req.session_id.clone(),
            prompt: req.prompt.clone(), model: req.model.clone(), reasoning: req.reasoning.clone(),
            mcp_servers: req.mcp_servers.clone(), trace_tx, cancel, timeout_ms: req.timeout_ms,
            env: agent_env, codex_bin: codex::default_bin(), codex_home: codex::default_home(),
        }).await?;
        let result = AgentResult {
            text: r.text, thought: r.thought, stop_reason: r.stop_reason, usage_used: r.usage_used, usage_size: r.usage_size,
            input_tokens: r.input_tokens, output_tokens: r.output_tokens, cached_tokens: r.cached_tokens,
            thought_tokens: r.thought_tokens, total_tokens: r.total_tokens, cost_usd: r.cost_usd, tools: r.tools,
            duration_ms: r.duration_ms, external_session_id: r.session_id, cancelled: r.cancelled,
        };
        return Ok(ExecResponse { result, resumed: r.resumed });
    }
    let mut env: Vec<(String, String)> = agent_env;
    let (command, args) = if req.executor == "opencode-acp" {
        // opencode config via OPENCODE_CONFIG_CONTENT: platform MCP servers (remote/local) + a
        // generated platform-skills index in `instructions` (opencode auto-loads instructions as AGENTS context).
        let mut cfg = serde_json::Map::new();
        let mut servers = serde_json::Map::new();
        for s in &req.mcp_servers {
            let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("mcp").to_string();
            let typ = s.get("type").and_then(|v| v.as_str()).unwrap_or("http");
            if typ == "stdio" {
                let mut cmd: Vec<String> = vec![s.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string()];
                if let Some(a) = s.get("args").and_then(|v| v.as_array()) { for x in a { if let Some(x) = x.as_str() { cmd.push(x.to_string()); } } }
                let e = mcp_env_map(s);
                servers.insert(name, serde_json::json!({"type": "local", "command": cmd, "environment": e}));
            } else {
                let mut headers = serde_json::Map::new();
                if let Some(arr) = s.get("headers").and_then(|v| v.as_array()) {
                    for h in arr { let k = h.get("name").and_then(|v| v.as_str()).unwrap_or(""); let v = h.get("value").and_then(|v| v.as_str()).unwrap_or(""); if !k.is_empty() { headers.insert(k.to_string(), serde_json::json!(v)); } }
                }
                servers.insert(name, serde_json::json!({"type": "remote", "url": s.get("url").cloned().unwrap_or(serde_json::json!("")), "headers": headers}));
            }
        }
        if !servers.is_empty() { cfg.insert("mcp".into(), serde_json::json!({"servers": servers})); }
        if let Some(idx) = build_opencode_skills_index(&req.dsh_agents_home) { cfg.insert("instructions".into(), serde_json::json!([idx])); }
        if !cfg.is_empty() { env.push(("OPENCODE_CONFIG_CONTENT".to_string(), serde_json::Value::Object(cfg).to_string())); }
        // Never inherit the operator's personal opencode config for Puck runs. It can carry
        // dozens of unrelated plugins / MCP servers; session/new waits on them (30s+ or
        // forever), and with opencode 2.6.x the plugins also break primary-agent registration
        // ("No primary agents are available"). Puck's opencode runs are fully configured via
        // OPENCODE_CONFIG_CONTENT (platform MCP servers + skills index).
        env.extend(opencode_isolated_env());
        ensure_opencode_dcp_config(&req.cwd);
        ("opencode".to_string(), vec!["acp".to_string()])
    } else {
        env.push(("DSH_AGENTS_HOME".to_string(), req.dsh_agents_home.clone()));
        (if req.dsh_bin.is_empty() { "dsh".to_string() } else { req.dsh_bin.clone() }, req.dsh_args.clone())
    };
    let acp_mcp = if req.executor == "opencode-acp" { vec![] } else { req.mcp_servers.clone() };
    let mut sess = acp::open(AcpOptions {
        cwd: req.cwd.clone(), session_id: req.session_id.clone(), mcp_servers: acp_mcp,
        env, command, args, trace_tx,
    }).await?;
    let child_pid = sess.child_pid();
    eprintln!("[runtime] acp child pid={:?}", child_pid);
    let _child_guard = AcpChildGuard(child_pid.map(|pid| { active_acp_pids().lock().unwrap().insert(pid); pid }));
    let resumed = sess.resumed;
    let new_sid = sess.session_id.clone();
    let is_opencode = req.executor == "opencode-acp";
    let oc_before = if is_opencode { opencode_tokens(&new_sid) } else { None };
    if let Some(m) = req.model.as_deref().map(|x| x.trim()).filter(|x| !x.is_empty()) {
        match find_model_value(&sess.config_options, m) {
            Some(v) => {
                if let Err(e) = sess.set_config_option("model", &v).await {
                    sess.close().await;
                    return Err(format!("设置模型失败（{}）：{}", m, e));
                }
                eprintln!("[runtime] model set executor={} role={} model={} -> {}", req.executor, req.role, m, v);
            }
            None => {
                sess.close().await;
                return Err(format!("执行器 {} 的可用模型列表中没有「{}」，请在能力页重新选择模型", req.executor, m));
            }
        }
    }
    // Thinking / reasoning effort: set AFTER model (changing DSH model resets reasoning to its default).
    if let Some(r) = req.reasoning.as_deref().map(|x| x.trim()).filter(|x| !x.is_empty()) {
        match find_reasoning_option(&sess.config_options, r) {
            Some((cid, val)) => {
                if let Err(e) = sess.set_config_option(&cid, &val).await {
                    sess.close().await;
                    return Err(format!("设置思考强度失败（{}）：{}", r, e));
                }
                eprintln!("[runtime] reasoning set executor={} role={} reasoning={} -> {}={}", req.executor, req.role, r, cid, val);
            }
            None => {
                // Some executors (e.g. opencode) may not have an ACP config option for reasoning; don't fail the run.
                eprintln!("[runtime] reasoning ignored executor={} role={} (option not offered; selected={})", req.executor, req.role, r);
            }
        }
    }
    let r = sess.prompt(&req.prompt, req.timeout_ms, cancel).await;
    sess.close().await;
    if is_opencode { tokio::time::sleep(Duration::from_millis(180)).await; }
    let oc_after = if is_opencode { opencode_tokens(&new_sid) } else { None };
    let mut result = r?;
    if is_opencode {
        if let (Some(a), Some(b)) = (oc_after, oc_before) {
            let di = (a.input - b.input).max(0); let do_ = (a.output - b.output).max(0); let dc = (a.cached - b.cached).max(0); let dt = (a.thought - b.thought).max(0);
            if di + do_ + dc + dt > 0 {
                result.input_tokens = di; result.output_tokens = do_; result.cached_tokens = dc; result.thought_tokens = dt; result.total_tokens = di + do_ + dc + dt;
                let dcost = a.cost - b.cost;
                if dcost > 0.0 { result.cost_usd = dcost; }
            }
        }
    }
    if result.external_session_id.is_none() { result.external_session_id = Some(new_sid); }
    Ok(ExecResponse { result, resumed })
}

/// Execute via configured Runtime service (NDJSON trace stream) or locally when runtime_url is empty/"local".
pub async fn execute(req: &ExecRequest, runtime_url: &str, trace_tx: Option<mpsc::UnboundedSender<TraceEvent>>, cancel: watch::Receiver<bool>) -> Result<ExecResponse, String> {
    let base = runtime_url.trim().trim_end_matches('/');
    if base.is_empty() || base == "local" || base == "embedded" {
        return execute_local(req, trace_tx, cancel).await;
    }
    // No total wall-clock timeout here: the stream is guarded per chunk below by the
    // inactivity watchdog (`req.timeout_ms` of *silence*), so long-running tasks that
    // keep emitting trace events are never cut off.
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build().map_err(|e| e.to_string())?;
    let url = format!("{}/v1/execute", base);
    let resp = tokio::time::timeout(Duration::from_secs(60), client.post(&url).json(req).send()).await
        .map_err(|_| format!("连接 Runtime 超时（60s）：{}", url))?
        .map_err(|e| format!("连接 Runtime 失败（{}）：{}", url, e))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Runtime 执行请求失败 HTTP {}：{}", st, body.chars().take(300).collect::<String>()));
    }
    let cancel_url = format!("{}/v1/runs/{}/cancel", base, req.run_id);
    let cancel_url_task = cancel_url.clone();
    let mut cr = cancel.clone();
    let cancel_task = tokio::spawn(async move {
        if *cr.borrow() { let _ = reqwest::Client::new().post(&cancel_url_task).send().await; return; }
        if cr.changed().await.is_ok() { let _ = reqwest::Client::new().post(&cancel_url_task).send().await; }
    });
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let mut final_res: Option<ExecResponse> = None;
    let mut err: Option<String> = None;
    let idle_ms = req.timeout_ms;
    loop {
        let next = if idle_ms > 0 {
            match tokio::time::timeout(Duration::from_millis(idle_ms), stream.next()).await {
                Ok(x) => x,
                Err(_) => {
                    // Nothing from Runtime for `idle_ms`: ask it to cancel the run so the
                    // agent process does not keep working after we fail the run.
                    let c = reqwest::Client::builder().timeout(Duration::from_secs(3)).build().unwrap_or_else(|_| reqwest::Client::new());
                    let _ = c.post(&cancel_url).send().await;
                    cancel_task.abort();
                    return Err(format!("任务长时间无进展（{}s 内没有任何输出或工具调用），已中止", idle_ms / 1000));
                }
            }
        } else { stream.next().await };
        let Some(chunk) = next else { break; };
        let c = chunk.map_err(|e| format!("Runtime 事件流中断：{}", e))?;
        buf.push_str(&String::from_utf8_lossy(&c));
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim().to_string();
            buf.drain(..=pos);
            if line.is_empty() { continue; }
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("Runtime 事件解析失败：{}", e))?;
            match v.get("type").and_then(|x| x.as_str()) {
                Some("trace") => {
                    if let (Some(tx), Some(ev)) = (&trace_tx, v.get("event")) {
                        if let Ok(te) = serde_json::from_value::<TraceEvent>(ev.clone()) { let _ = tx.send(te); }
                    }
                }
                Some("result") => {
                    let payload = v.get("response").cloned().unwrap_or(Value::Null);
                    final_res = Some(serde_json::from_value::<ExecResponse>(payload).map_err(|e| format!("Runtime 结果解析失败：{}", e))?);
                }
                Some("error") => { err = Some(v.get("error").and_then(|x| x.as_str()).unwrap_or("runtime error").to_string()); }
                _ => {}
            }
        }
    }
    cancel_task.abort();
    if let Some(e) = err { return Err(e); }
    final_res.ok_or_else(|| "Runtime 未返回执行结果".to_string())
}


// ---------------------------------------------------------------------------
// Model catalog for role configuration (executor-specific selectable options)
// ---------------------------------------------------------------------------
/// Find the opaque value for a selected model in ACP configOptions.
fn find_model_value(config_options: &Value, selected: &str) -> Option<String> {
    let arr = config_options.as_array()?;
    let opt = arr.iter().find(|o| o.get("id").and_then(|v| v.as_str()) == Some("model") || o.get("category").and_then(|v| v.as_str()) == Some("model"))?;
    let cur = opt.get("currentValue").and_then(|v| v.as_str()).unwrap_or("");
    if cur == selected { return Some(cur.to_string()); }
    for item in opt.get("options").and_then(|v| v.as_array())? {
        if let Some(v) = item.get("value").and_then(|v| v.as_str()) {
            if v == selected || item.get("name").and_then(|v| v.as_str()) == Some(selected) { return Some(v.to_string()); }
        }
        for sub in item.get("options").and_then(|v| v.as_array()).into_iter().flatten() {
            if let Some(v) = sub.get("value").and_then(|v| v.as_str()) {
                if v == selected || sub.get("name").and_then(|v| v.as_str()) == Some(selected) { return Some(v.to_string()); }
            }
        }
    }
    if cur == selected { Some(cur.to_string()) } else { None }
}

/// Find an ACP config option for reasoning/thinking effort. Returns (configId, selected value).
fn find_reasoning_option(config_options: &Value, selected: &str) -> Option<(String, String)> {
    let arr = config_options.as_array()?;
    let opt = arr.iter().find(|o| {
        let id = o.get("id").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        let cat = o.get("category").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        id.contains("reason") || id.contains("effort") || id.contains("think") || cat == "thought_level"
    })?;
    let id = opt.get("id").and_then(|v| v.as_str())?.to_string();
    let cur = opt.get("currentValue").and_then(|v| v.as_str()).unwrap_or("");
    if cur == selected { return Some((id, cur.to_string())); }
    let mut vals: Vec<(String, String)> = vec![];
    for item in opt.get("options").and_then(|v| v.as_array())? {
        if let Some(v) = item.get("value").and_then(|v| v.as_str()) { vals.push((v.to_string(), item.get("name").and_then(|x| x.as_str()).unwrap_or(v).to_string())); }
        for sub in item.get("options").and_then(|v| v.as_array()).into_iter().flatten() {
            if let Some(v) = sub.get("value").and_then(|v| v.as_str()) { vals.push((v.to_string(), sub.get("name").and_then(|x| x.as_str()).unwrap_or(v).to_string())); }
        }
    }
    for (v, n) in vals { if v == selected || n.eq_ignore_ascii_case(selected) { return Some((id, v)); } }
    None
}

/// Parse reasoning/thinking-effort options from ACP configOptions (grouped or flat).
fn parse_reasoning_options(config_options: &Value) -> (Vec<Value>, Option<String>, Option<String>) {
    let mut out: Vec<Value> = vec![];
    let mut default: Option<String> = None;
    let mut default_label: Option<String> = None;
    let Some(arr) = config_options.as_array() else { return (out, default, default_label); };
    let Some(opt) = arr.iter().find(|o| {
        let id = o.get("id").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        let cat = o.get("category").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        id.contains("reason") || id.contains("effort") || id.contains("think") || cat == "thought_level"
    }) else { return (out, default, default_label); };
    let cur = opt.get("currentValue").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut push = |value: String, name: String| {
        let is_default = !cur.is_empty() && value == cur;
        if is_default { default = Some(value.clone()); default_label = Some(name.clone()); }
        out.push(json!({"value": value, "label": name, "isDefault": is_default}));
    };
    for item in opt.get("options").and_then(|v| v.as_array()).into_iter().flatten() {
        if let Some(v) = item.get("value").and_then(|v| v.as_str()) { push(v.to_string(), item.get("name").and_then(|x| x.as_str()).unwrap_or(v).to_string()); }
        else {
            for sub in item.get("options").and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(v) = sub.get("value").and_then(|v| v.as_str()) { push(v.to_string(), sub.get("name").and_then(|x| x.as_str()).unwrap_or(v).to_string()); }
            }
        }
    }
    if default.is_none() && !cur.is_empty() { default = Some(cur); }
    (out, default, default_label)
}

/// Parse ACP `configOptions` model select (handles grouped and flat shapes).
fn parse_model_options(config_options: &Value) -> (Vec<Value>, Option<String>, Option<String>) {
    let mut models: Vec<Value> = vec![];
    let mut default: Option<String> = None;
    let mut default_label: Option<String> = None;
    let arr = match config_options.as_array() { Some(a) => a, None => return (models, default, default_label) };
    let Some(opt) = arr.iter().find(|o| o.get("id").and_then(|v| v.as_str()) == Some("model") || o.get("category").and_then(|v| v.as_str()) == Some("model")) else { return (models, default, default_label) };
    let cur = opt.get("currentValue").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let parse_provider = |val: &str| -> String { serde_json::from_str::<Vec<String>>(val).ok().and_then(|v| v.first().cloned()).unwrap_or_default() };
    let mut push = |value: String, name: String, group: String, description: String, reasoning: Option<bool>| {
        let provider = if !group.is_empty() { group.clone() } else { parse_provider(&value) };
        let label = if !group.is_empty() { format!("{}（{}）", name, group) } else { name.clone() };
        let is_default = !cur.is_empty() && value == cur;
        if is_default { default = Some(value.clone()); default_label = Some(label.clone()); }
        models.push(json!({"value": value, "label": label, "name": name, "group": group, "provider": provider, "description": description, "reasoning": reasoning, "isDefault": is_default}));
    };
    for item in opt.get("options").and_then(|v| v.as_array()).into_iter().flatten() {
        if let Some(v) = item.get("value").and_then(|v| v.as_str()) {
            push(v.to_string(), item.get("name").and_then(|x| x.as_str()).unwrap_or(v).to_string(), "".into(), item.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string(), item.get("reasoning").and_then(|x| x.as_bool()));
        } else if let Some(subs) = item.get("options").and_then(|v| v.as_array()) {
            let group = item.get("name").and_then(|x| x.as_str()).or_else(|| item.get("group").and_then(|x| x.as_str())).unwrap_or("").to_string();
            for sub in subs {
                if let Some(v) = sub.get("value").and_then(|v| v.as_str()) {
                    push(v.to_string(), sub.get("name").and_then(|x| x.as_str()).unwrap_or(v).to_string(), group.clone(), sub.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string(), sub.get("reasoning").and_then(|x| x.as_bool()));
                }
            }
        }
    }
    if default.is_none() && !cur.is_empty() { default = Some(cur); }
    (models, default, default_label)
}

/// List selectable models for an executor. Uses ACP `configOptions` for DSH/opencode
/// and pi RPC `get_available_models` for pi.
pub async fn list_models(executor: &str, cwd: &str, dsh_bin: &str, dsh_args: &[String]) -> Value {
    if executor == "codex-cli" {
        return codex::list_models().await;
    }
    if executor == "pi-rpc" {
        let tmp = std::env::temp_dir().join("puck-pi-model-probe").to_string_lossy().to_string();
        let levels = pi::available_thinking_levels(&tmp).await.unwrap_or_default();
        let r_opts: Vec<Value> = levels.iter().map(|l| json!({"value": l, "label": match l.as_str() { "minimal" => "Minimal", "low" => "Low", "medium" => "Medium", "high" => "High", "max" => "Max", _ => l.as_str() }, "isDefault": false})).collect();
        let reasoning = json!({"options": r_opts, "default": Value::Null, "defaultLabel": Value::Null, "source": "pi-rpc:get_available_thinking_levels"});
        return match pi::available_models(&tmp).await {
            Ok(models) => json!({"executor": executor, "models": models, "default": Value::Null, "defaultLabel": "deepseek/deepseek-flash", "source": "pi-rpc:get_available_models", "reasoning": reasoning, "error": Value::Null}),
            Err(e) => json!({"executor": executor, "models": [], "default": Value::Null, "defaultLabel": Value::Null, "source": "pi-rpc:get_available_models", "reasoning": reasoning, "error": e}),
        };
    }
    let (command, args) = if executor == "opencode-acp" { ("opencode".to_string(), vec!["acp".to_string()]) } else { (if dsh_bin.is_empty() { "dsh".to_string() } else { dsh_bin.to_string() }, dsh_args.to_vec()) };
    let cwd = if cwd.is_empty() { std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "/tmp".into()) } else { cwd.to_string() };
    // The catalog probe must use the SAME isolated XDG config as real opencode runs. With the
    // operator's config the ACP server fails `session/new` with `No primary agents are
    // available` (opencode 2.6.x + plugins), which surfaced as a model-list error in the UI.
    let acp_env = if executor == "opencode-acp" { opencode_isolated_env() } else { vec![] };
    match acp::open(AcpOptions { cwd, session_id: None, mcp_servers: vec![], env: acp_env, command, args, trace_tx: None }).await {
        Ok(mut sess) => {
            let co = sess.config_options.clone();
            sess.close().await;
            let (models, default, default_label) = parse_model_options(&co);
            let (r_opts, r_def, r_def_label) = parse_reasoning_options(&co);
            let reasoning = json!({"options": r_opts, "default": r_def, "defaultLabel": r_def_label, "source": "acp:configOptions.reasoning"});
            let err = if models.is_empty() { Some("执行器没有返回可选模型（configOptions 中缺少 model 选项）".to_string()) } else { None };
            json!({"executor": executor, "models": models, "default": default, "defaultLabel": default_label, "source": "acp:configOptions.model", "reasoning": reasoning, "error": err})
        }
        Err(e) => json!({"executor": executor, "models": [], "default": Value::Null, "defaultLabel": Value::Null, "source": "acp:configOptions.model", "error": format!("连接执行器获取模型列表失败：{}", e)}),
    }
}

async fn rt_models(AxState(_st): AxState<RuntimeState>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let executor = qp.get("executor").cloned().unwrap_or_else(|| "dsh-acp".into());
    let cwd = qp.get("cwd").cloned().unwrap_or_default();
    let dsh_bin = qp.get("dsh_bin").cloned().unwrap_or_else(|| "dsh".into());
    let dsh_args: Vec<String> = qp.get("dsh_args").map(|s| s.split(',').filter(|x| !x.is_empty()).map(|x| x.to_string()).collect()).unwrap_or_else(|| vec!["--profile".into(), "acp".into()]);
    Json(list_models(&executor, &cwd, &dsh_bin, &dsh_args).await)
}

// ---------------------------------------------------------------------------
// Runtime HTTP service (puck-runtime binary)
// ---------------------------------------------------------------------------
/// Cached CLI availability/version snapshot for this Runtime host.
#[derive(Clone, Default)]
struct CliCache {
    clis: Vec<Value>,
    checked_at: Option<i64>,
}

#[derive(Clone)]
struct RuntimeState {
    id: String,
    name: String,
    endpoint: String,
    platform_url: String,
    started_at: i64,
    cancels: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
    cli_cache: Arc<Mutex<CliCache>>,
}

fn runtime_info(st: &RuntimeState) -> Value {
    let (clis, cli_checked_at) = {
        let cache = st.cli_cache.lock().unwrap();
        (cache.clis.clone(), cache.checked_at)
    };
    json!({
        "id": st.id, "name": st.name, "endpoint": st.endpoint, "version": env!("CARGO_PKG_VERSION"),
        "executors": ["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"], "host": std::env::var("HOSTNAME").ok().unwrap_or_else(|| "localhost".into()),
        "pid": std::process::id(), "startedAt": st.started_at, "uptimeSec": ((now_ms() - st.started_at) / 1000).max(0),
        "clis": clis, "cliCheckedAt": cli_checked_at,
    })
}

async fn rt_health(AxState(st): AxState<RuntimeState>) -> Json<Value> { Json(json!({"ok": true, "role": "runtime", "runtime": runtime_info(&st)})) }
async fn rt_info(AxState(st): AxState<RuntimeState>) -> Json<Value> { Json(runtime_info(&st)) }

fn apply_cli_probe(st: &RuntimeState, all: &cli_probe::CliProbeAll) {
    let clis: Vec<Value> = all.clis.iter().map(|c| serde_json::to_value(c).unwrap_or(Value::Null)).collect();
    let mut cache = st.cli_cache.lock().unwrap();
    cache.clis = clis;
    cache.checked_at = Some(all.checked_at);
}

fn cli_probe_summary(all: &cli_probe::CliProbeAll) -> String {
    all.clis.iter().map(|c| {
        let state = if c.available { c.version.clone().unwrap_or_else(|| "unknown".to_string()) } else { "missing".to_string() };
        format!("{}={}", c.executor, state)
    }).collect::<Vec<_>>().join(", ")
}

/// Probe the CLIs now and replace the cache with the fresh result.
async fn refresh_cli_cache(st: &RuntimeState) -> cli_probe::CliProbeAll {
    let all = cli_probe::probe_all().await;
    apply_cli_probe(st, &all);
    eprintln!("[runtime] cli probe checkedAt={}: {}", all.checked_at, cli_probe_summary(&all));
    all
}

/// `POST /v1/cli/refresh` — re-probe immediately, update the cache and return fresh runtime info.
async fn rt_cli_refresh(AxState(st): AxState<RuntimeState>) -> Json<Value> {
    let _ = refresh_cli_cache(&st).await;
    Json(json!({"ok": true, "runtime": runtime_info(&st)}))
}

async fn rt_cancel(AxState(st): AxState<RuntimeState>, Path(run_id): Path<String>) -> Json<Value> {
    let mut sent = false;
    if let Some(tx) = st.cancels.lock().unwrap().get(&run_id) { sent = tx.send(true).is_ok(); }
    Json(json!({"ok": sent, "runId": run_id}))
}

async fn rt_execute(AxState(st): AxState<RuntimeState>, Json(req): Json<ExecRequest>) -> Response {
    eprintln!("[runtime] execute run={} task={} role={} executor={} cwd={}", req.run_id, req.task_code, req.role, req.executor, req.cwd);
    let (tx, mut rx) = mpsc::unbounded_channel::<TraceEvent>();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    st.cancels.lock().unwrap().insert(req.run_id.clone(), cancel_tx);
    let (out_tx, out_rx) = mpsc::unbounded_channel::<Result<String, std::io::Error>>();
    let st2 = st.clone();
    let run_id = req.run_id.clone();
    tokio::spawn(async move {
        let forward_out = out_tx.clone();
        let forward = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let line = json!({"type": "trace", "event": ev}).to_string() + "\n";
                if forward_out.send(Ok(line)).is_err() { break; }
            }
        });
        let res = execute_local(&req, Some(tx.clone()), cancel_rx).await;
        drop(tx);
        match &res { Ok(r) => eprintln!("[runtime] done run={} task={} role={} status={} tools={} durationMs={}", req.run_id, req.task_code, req.role, r.result.stop_reason, r.result.tools.len(), r.result.duration_ms), Err(e) => eprintln!("[runtime] failed run={} task={} role={}: {}", req.run_id, req.task_code, req.role, e) }
        let line = match res { Ok(r) => json!({"type": "result", "response": r}).to_string(), Err(e) => json!({"type": "error", "error": e}).to_string() } + "\n";
        let _ = out_tx.send(Ok(line));
        drop(out_tx);
        let _ = forward.await;
        st2.cancels.lock().unwrap().remove(&run_id);
    });
    let stream = futures_util::stream::unfold(out_rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) });
    Response::builder().status(StatusCode::OK).header("content-type", "application/x-ndjson; charset=utf-8").body(axum::body::Body::from_stream(stream)).unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "stream error").into_response())
}

fn env_or(k: &str, def: &str) -> String { std::env::var(k).unwrap_or_else(|_| def.to_string()) }

/// Start the runtime service. Called by `puck-runtime` binary.
pub async fn serve() {
    let port: u16 = env_or("PUCK_RUNTIME_PORT", "8011").parse().unwrap_or(8011);
    let host = env_or("PUCK_RUNTIME_HOST", "127.0.0.1");
    let st = RuntimeState {
        id: env_or("PUCK_RUNTIME_ID", "rt-local"),
        name: env_or("PUCK_RUNTIME_NAME", "本机 Runtime"),
        endpoint: env_or("PUCK_RUNTIME_ENDPOINT", &format!("http://127.0.0.1:{}", port)),
        platform_url: env_or("PUCK_PLATFORM_URL", "http://127.0.0.1:8000").trim_end_matches('/').to_string(),
        started_at: now_ms(),
        cancels: Arc::new(Mutex::new(HashMap::new())),
        cli_cache: Arc::new(Mutex::new(CliCache::default())),
    };
    // Probe CLI availability/version on this host and AWAIT it before registering/serving, so the
    // very first heartbeat to the platform already carries `clis` / `cliCheckedAt`.
    refresh_cli_cache(&st).await;
    eprintln!("[runtime] {} ({}) listening on http://{}:{} · platform={}", st.name, st.id, host, port, st.platform_url);
    // Graceful shutdown: when the Runtime is stopped/restarted, kill in-flight agent CLI
    // process groups so an interrupted run cannot keep running and overwrite workspace files
    // after the platform has already marked it failed.
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) {
            tokio::spawn(async move {
                tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
                let n = kill_active_acp_children();
                eprintln!("[runtime] shutdown signal received: killed {} active agent process group(s)", n);
                std::process::exit(0);
            });
        }
    }
    // Heartbeat / registration with platform (control plane). Retries while platform boots.
    let hb_st = st.clone();
    tokio::spawn(async move {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(3)).build().unwrap_or_else(|_| reqwest::Client::new());
        loop {
            let payload = runtime_info(&hb_st);
            match client.post(format!("{}/api/runtimes/register", hb_st.platform_url)).json(&payload).send().await {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => eprintln!("[runtime] register HTTP {}", r.status()),
                Err(e) => eprintln!("[runtime] register failed: {}", e),
            }
            tokio::time::sleep(Duration::from_secs(8)).await;
        }
    });
    // Refresh the CLI cache every 60s in the background; the next heartbeat (<= 8s later) pushes
    // the updated snapshot to the platform registry.
    let cli_st = st.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(60));
        iv.tick().await; // consume the immediate first tick (initial probe already ran)
        loop {
            iv.tick().await;
            let all = cli_probe::probe_all().await;
            apply_cli_probe(&cli_st, &all);
            eprintln!("[runtime] cli probe (scheduled) checkedAt={}: {}", all.checked_at, cli_probe_summary(&all));
        }
    });
    let app = Router::new()
        .route("/healthz", get(rt_health))
        .route("/v1/info", get(rt_info))
        .route("/v1/cli/refresh", post(rt_cli_refresh))
        .route("/v1/models", get(rt_models))
        .route("/v1/execute", post(rt_execute))
        .route("/v1/runs/{run_id}/cancel", post(rt_cancel))
        .with_state(st);
    match tokio::net::TcpListener::bind(format!("{}:{}", host, port)).await {
        Ok(listener) => { if let Err(e) = axum::serve(listener, app).await { eprintln!("[runtime] server error: {}", e); } }
        Err(e) => eprintln!("[runtime] bind {}:{} failed: {}", host, port, e),
    }
}

#[cfg(test)]
mod dcp_config_tests {
    use super::*;

    #[test]
    fn opencode_dcp_limits_are_relative_to_model_context_not_default_100k() {
        let dir = std::env::temp_dir().join(format!("puck-dcp-cfg-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ensure_opencode_dcp_config(dir.to_str().unwrap());
        let cfg = std::fs::read_to_string(dir.join(".opencode/dcp.jsonc")).unwrap();
        assert!(cfg.contains("\"maxContextLimit\": \"70%\""), "{}", cfg);
        assert!(cfg.contains("\"minContextLimit\": \"35%\""), "{}", cfg);
        assert!(cfg.contains("\"compress\""), "{}", cfg);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod cli_info_tests {
    use super::*;

    fn test_state(cli_cache: CliCache) -> RuntimeState {
        RuntimeState {
            id: "rt-test".into(),
            name: "测试 Runtime".into(),
            endpoint: "http://127.0.0.1:8011".into(),
            platform_url: "http://127.0.0.1:8000".into(),
            started_at: now_ms() - 1234,
            cancels: Arc::new(Mutex::new(HashMap::new())),
            cli_cache: Arc::new(Mutex::new(cli_cache)),
        }
    }

    #[test]
    fn runtime_info_exposes_cli_cache_and_keeps_existing_fields() {
        let st = test_state(CliCache {
            clis: vec![json!({"executor": "dsh-acp", "available": true, "version": "0.3.0-rc.4", "checkedAt": 12345})],
            checked_at: Some(12345),
        });
        let v = runtime_info(&st);
        assert_eq!(v["id"], "rt-test");
        assert_eq!(v["name"], "测试 Runtime");
        assert_eq!(v["endpoint"], "http://127.0.0.1:8011");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["executors"], json!(["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"]));
        assert!(v["host"].is_string());
        assert!(v["pid"].as_u64().is_some());
        assert_eq!(v["startedAt"], st.started_at);
        assert!(v["uptimeSec"].as_i64().unwrap() >= 1);
        assert_eq!(v["clis"][0]["executor"], "dsh-acp");
        assert_eq!(v["clis"][0]["checkedAt"], 12345);
        assert_eq!(v["cliCheckedAt"], 12345);
    }

    #[test]
    fn runtime_info_with_empty_cache_reports_empty_clis_and_null_checked_at() {
        let st = test_state(CliCache::default());
        let v = runtime_info(&st);
        assert_eq!(v["clis"], json!([]));
        assert!(v["cliCheckedAt"].is_null());
    }

    #[test]
    fn apply_cli_probe_replaces_cache_with_serialized_items() {
        let st = test_state(CliCache::default());
        let all = cli_probe::CliProbeAll {
            clis: vec![
                cli_probe::CliProbeResult {
                    executor: "dsh-acp".into(), label: "DSH ACP".into(), command: "dsh".into(), args: vec!["--version".into()],
                    available: true, version: Some("0.3.0-rc.4".into()), version_raw: Some("0.3.0-rc.4".into()),
                    path: Some("/usr/local/bin/dsh".into()), error: None, checked_at: 1000, duration_ms: 7,
                },
                cli_probe::CliProbeResult {
                    executor: "opencode-acp".into(), label: "opencode ACP".into(), command: "opencode".into(), args: vec!["--version".into()],
                    available: false, version: None, version_raw: None, path: None,
                    error: Some("未找到可执行文件：opencode（未安装或不在 PATH 中）".into()), checked_at: 1500, duration_ms: 1,
                },
                cli_probe::CliProbeResult {
                    executor: "pi-rpc".into(), label: "pi RPC".into(), command: "pi".into(), args: vec!["--version".into()],
                    available: true, version: Some("1.2.3".into()), version_raw: Some("pi 1.2.3".into()),
                    path: Some("/usr/local/bin/pi".into()), error: None, checked_at: 1200, duration_ms: 5,
                },
                cli_probe::CliProbeResult {
                    executor: "codex-cli".into(), label: "Codex CLI".into(), command: "codex".into(), args: vec!["--version".into()],
                    available: true, version: Some("0.180.0".into()), version_raw: Some("codex-cli 0.180.0".into()),
                    path: Some("/usr/local/bin/codex".into()), error: None, checked_at: 1300, duration_ms: 9,
                },
            ],
            checked_at: 1500,
        };
        apply_cli_probe(&st, &all);
        let v = runtime_info(&st);
        assert_eq!(v["clis"].as_array().unwrap().len(), 4);
        assert_eq!(v["clis"][1]["executor"], "opencode-acp");
        assert_eq!(v["clis"][1]["available"], false);
        assert_eq!(v["clis"][1]["version"], Value::Null);
        assert_eq!(v["clis"][0]["versionRaw"], "0.3.0-rc.4");
        assert_eq!(v["clis"][0]["durationMs"], 7);
        assert_eq!(v["clis"][3]["executor"], "codex-cli");
        assert_eq!(v["clis"][3]["version"], "0.180.0");
        assert_eq!(v["cliCheckedAt"], 1500);
        assert_eq!(cli_probe_summary(&all), "dsh-acp=0.3.0-rc.4, opencode-acp=missing, pi-rpc=1.2.3, codex-cli=0.180.0");
    }
}

#[cfg(test)]
mod opencode_isolation_tests {
    use super::*;

    #[test]
    fn isolated_xdg_config_mirrors_other_entries_but_not_opencode() {
        let root = std::env::temp_dir().join(format!("puck-xdg-mirror-{}-{}", now_ms(), std::process::id()));
        let base = root.join("base");
        let iso = root.join("iso");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(base.join("opencode")).unwrap();
        std::fs::create_dir_all(base.join("go")).unwrap();
        std::fs::create_dir_all(base.join("gh")).unwrap();
        std::fs::write(base.join("opencode/opencode.json"), "{}").unwrap();
        std::fs::write(base.join("go/env"), "GOPROXY=http://proxy.example\n").unwrap();
        std::fs::write(base.join("gh/config.yml"), "x: 1\n").unwrap();
        // First run had created a real dir for go telemetry before the merge existed.
        std::fs::create_dir_all(iso.join("go/telemetry")).unwrap();
        std::fs::write(iso.join("go/telemetry/count"), "1").unwrap();

        mirror_xdg_config_except_opencode(&base, &iso);
        mirror_xdg_config_except_opencode(&base, &iso); // idempotent

        assert!(iso.join("opencode").is_dir(), "isolated opencode dir must be an empty dir");
        assert!(!iso.join("opencode/opencode.json").exists(), "operator opencode.json must NOT be mirrored");
        assert_eq!(std::fs::read_link(iso.join("gh")).unwrap(), base.join("gh"));
        assert_eq!(std::fs::read_to_string(iso.join("go/env")).unwrap(), "GOPROXY=http://proxy.example\n");
        assert_eq!(std::fs::read_to_string(iso.join("go/telemetry/count")).unwrap(), "1");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn isolated_env_for_opencode_model_probe_points_xdg_config_at_isolated_dir() {
        let root = std::env::temp_dir().join(format!("puck-xdg-env-{}-{}", now_ms(), std::process::id()));
        let base = root.join("base");
        let iso = root.join("iso");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(base.join("opencode")).unwrap();
        std::fs::create_dir_all(base.join("go")).unwrap();
        std::fs::write(base.join("opencode/opencode.json"), "{\"plugin\":[\"noisy-plugin\"]}").unwrap();
        std::fs::write(base.join("go/env"), "GOPROXY=http://proxy.example\n").unwrap();

        let env = opencode_isolated_env_for(&base, &iso);
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "XDG_CONFIG_HOME");
        assert_eq!(env[0].1, iso.to_string_lossy().to_string());
        assert!(iso.join("opencode").is_dir(), "isolated opencode dir must exist");
        assert!(!iso.join("opencode/opencode.json").exists(), "operator opencode config (plugins) must not be mirrored");
        assert_eq!(std::fs::read_link(iso.join("go")).unwrap(), base.join("go"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod opencode_model_parse_tests {
    use super::*;

    #[test]
    fn opencode_session_model_normalizes_provider_and_id() {
        assert_eq!(parse_opencode_session_model(r#"{"id":"deepseek-flash","providerID":"deepseek","variant":"high"}"#).as_deref(), Some("deepseek/deepseek-flash"));
        assert_eq!(parse_opencode_session_model(r#"{"id":"m1"}"#).as_deref(), Some("m1"));
        assert_eq!(parse_opencode_session_model(""), None);
        assert_eq!(parse_opencode_session_model("not-json"), None);
        assert_eq!(parse_opencode_session_model(r#"{"id":""}"#), None);
    }
}

#[cfg(test)]
mod mcp_env_tests {
    use super::*;

    #[test]
    fn mcp_env_accepts_acp_array_and_plain_object() {
        let from_acp = mcp_env_map(&json!({"env": [{"name": "DRAWIO_BROWSER", "value": "off"}]}));
        assert_eq!(from_acp.get("DRAWIO_BROWSER").and_then(Value::as_str), Some("off"));
        let from_obj = mcp_env_map(&json!({"env": {"A": "1"}}));
        assert_eq!(from_obj.get("A").and_then(Value::as_str), Some("1"));
        assert!(mcp_env_map(&json!({"env": null})).is_empty());
    }
}
