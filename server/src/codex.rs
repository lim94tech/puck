//! Codex CLI executor adapter (`codex-cli`).
//!
//! Puck drives OpenAI's Codex CLI non-interactively through `codex exec --json`, which prints
//! one JSON event per line on stdout (Thread → Turn → Item). Each Puck run is one Codex turn:
//!
//! * new session: `codex -p <profile> exec ... -`
//! * follow-up:   `codex -p <profile> exec resume <thread_id> ... -`
//!
//! The prompt is written to stdin (`-`) so large role instructions / task context never hit
//! argv limits. The thread id reported by `thread.started` is returned as the external session
//! id, so the platform can resume the same Codex conversation on later turns. If resuming a
//! stale thread fails before the thread starts, the adapter transparently starts a new session
//! (the pipeline records a `session_resume_failed` event and continues with the new thread).
//!
//! Platform MCP servers are injected through a per-run Codex config profile written under
//! `$CODEX_HOME` (`puck-run-<run_id>.config.toml`, mode 0600, removed after the run); the
//! profile also disables Codex's plugin marketplace sync (network) and apps catalog, which are
//! unrelated to Puck runs and otherwise add background git clones / remote catalog fetches.
//! Platform skills need no injection: the platform materializes them into
//! `<workspace>/.agents/skills`, which Codex discovers natively.
//!
//! Model/provider/auth configuration stays in the operator's `$CODEX_HOME/config.toml` (or the
//! deployment's dedicated `CODEX_HOME`), exactly like the other executors reuse the host's CLI
//! login. `CODEX_BIN` overrides the executable (default `codex`).

use crate::acp::{ToolInfo, TraceEvent};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};

pub const EXECUTOR_ID: &str = "codex-cli";
const DEFAULT_REASONING_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Preferred display order for reasoning-effort levels in the role editor.
const LEVEL_ORDER: [&str; 7] = ["low", "medium", "high", "xhigh", "max", "ultra", "persistent"];
/// Grace period between SIGINT and SIGKILL for a cancelled / timed-out run.
const KILL_GRACE: Duration = Duration::from_secs(4);

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() > n { s.chars().take(n).collect::<String>() + "…" } else { s.to_string() }
}

// ---------------------------------------------------------------------------
// Active Codex child process registry (clean shutdown / runtime restart)
// ---------------------------------------------------------------------------
fn active_pids() -> &'static Mutex<HashSet<u32>> {
    static PIDS: std::sync::OnceLock<Mutex<HashSet<u32>>> = std::sync::OnceLock::new();
    PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

struct PidGuard(Option<u32>);
impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0 { active_pids().lock().unwrap().remove(&pid); }
    }
}

/// Kill every still-running Codex process group (called on Runtime SIGTERM/SIGINT).
/// Codex is started with `process_group(0)`, so `-pid` targets the whole group (including any
/// shell / MCP child processes Codex spawned).
pub fn kill_active_children() -> usize {
    let pids: Vec<u32> = active_pids().lock().unwrap().iter().cloned().collect();
    for pid in &pids { signal_group(Some(*pid), "9"); }
    pids.len()
}

fn signal_group(pid: Option<u32>, sig: &str) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let _ = std::process::Command::new("kill")
            .arg(format!("-{}", sig))
            .arg(format!("-{}", pid))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    { let _ = (pid, sig); }
}

// ---------------------------------------------------------------------------
// Configuration helpers
// ---------------------------------------------------------------------------
/// `CODEX_BIN` (non-empty) overrides the default `codex` lookup on the Runtime host PATH.
pub fn default_bin() -> String {
    std::env::var("CODEX_BIN").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).unwrap_or_else(|| "codex".to_string())
}

/// `CODEX_HOME` (standard Codex environment variable) or `$HOME/.codex`.
pub fn default_home() -> PathBuf {
    std::env::var("CODEX_HOME").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| Path::new(&std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())).join(".codex"))
}

fn env_list(name: &str) -> Vec<String> {
    std::env::var(name).ok().map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

/// Optional comma-separated model ids for a custom provider (`PUCK_CODEX_MODELS`).
fn env_models() -> Vec<String> { env_list("PUCK_CODEX_MODELS") }

fn model_label(id: &str) -> String {
    match id.trim().to_ascii_lowercase().as_str() {
        "deepseek-flash" => "DeepSeek Flash".to_string(),
        "deepseek-v4-pro" => "DeepSeek V4 Pro".to_string(),
        _ => id.trim().to_string(),
    }
}

fn level_label(level: &str) -> String {
    match level.to_ascii_lowercase().as_str() {
        "xhigh" => "xHigh".to_string(),
        other => {
            let mut c = other.chars();
            match c.next() { Some(f) => f.to_uppercase().collect::<String>() + c.as_str(), None => String::new() }
        }
    }
}

/// Top-level string keys of `$CODEX_HOME/config.toml` (stops at the first `[table]`; only the
/// handful of string keys this adapter reads are needed, so no TOML parser dependency is added).
fn read_config(home: &Path) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(home.join("config.toml")) else { return out; };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if line.starts_with('[') { break; }
        let Some((k, v)) = line.split_once('=') else { continue; };
        let key = k.trim();
        let mut val = v.trim().to_string();
        if let Some(i) = val.find(" #") { val = val[..i].trim().to_string(); }
        if val.len() >= 2 && ((val.starts_with('"') && val.ends_with('"')) || (val.starts_with('\'') && val.ends_with('\''))) {
            val = val[1..val.len() - 1].to_string();
        }
        out.insert(key.to_string(), val);
    }
    out
}

fn resolve_under_home(home: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { home.join(p) }
}

#[derive(Clone, Debug)]
struct CatalogModel {
    slug: String,
    label: String,
    description: String,
    default_level: Option<String>,
    levels: Vec<String>,
    context_window: Option<i64>,
}

fn parse_catalog(cat: &Value) -> Vec<CatalogModel> {
    let Some(arr) = cat.get("models").and_then(Value::as_array) else { return vec![]; };
    let mut out = vec![];
    for m in arr {
        let slug = m.get("slug").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if slug.is_empty() { continue; }
        // `visibility: "hide"` models are internal / auto-review helpers and must not be offered.
        if m.get("visibility").and_then(Value::as_str) == Some("hide") { continue; }
        let levels: Vec<String> = m.get("supported_reasoning_levels").and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|l| l.get("effort").and_then(Value::as_str).map(|s| s.to_string())).collect()).unwrap_or_default();
        out.push(CatalogModel {
            slug: slug.clone(),
            label: m.get("display_name").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(|s| s.to_string()).unwrap_or_else(|| model_label(&slug)),
            description: m.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
            default_level: m.get("default_reasoning_level").and_then(Value::as_str).map(|s| s.to_string()),
            levels,
            context_window: m.get("context_window").and_then(Value::as_i64).filter(|n| *n > 0),
        });
    }
    out
}

/// Model slugs configured for the active Codex catalog (for pricing seed rows).
/// Environment `PUCK_CODEX_MODELS` wins; otherwise read `model_catalog_json` from `$CODEX_HOME`.
pub fn configured_model_slugs() -> Vec<String> { configured_model_slugs_for(&default_home()) }

fn configured_model_slugs_for(home: &Path) -> Vec<String> {
    let env = env_models();
    if !env.is_empty() { return env; }
    let cfg = read_config(home);
    if let Some(raw) = cfg.get("model_catalog_json") {
        if let Ok(text) = std::fs::read_to_string(resolve_under_home(home, raw)) {
            if let Ok(cat) = serde_json::from_str::<Value>(&text) {
                return parse_catalog(&cat).into_iter().map(|m| m.slug).collect();
            }
        }
    }
    vec![]
}

fn context_window_for(model: Option<&str>, home: &Path) -> i64 {
    if let Ok(v) = std::env::var("PUCK_CODEX_CONTEXT_WINDOW") {
        if let Ok(n) = v.trim().parse::<i64>() { if n > 0 { return n; } }
    }
    let cfg = read_config(home);
    let target = model.map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_string())
        .or_else(|| cfg.get("model").cloned()).unwrap_or_default();
    if let Some(raw) = cfg.get("model_catalog_json") {
        if let Ok(text) = std::fs::read_to_string(resolve_under_home(home, raw)) {
            if let Ok(cat) = serde_json::from_str::<Value>(&text) {
                for m in cat.get("models").and_then(Value::as_array).into_iter().flatten() {
                    if m.get("slug").and_then(Value::as_str) == Some(target.as_str()) {
                        if let Some(cw) = m.get("context_window").and_then(Value::as_i64) { if cw > 0 { return cw; } }
                    }
                }
            }
        }
    }
    if target.to_ascii_lowercase().contains("deepseek") { return 1_000_000; }
    0
}

// ---------------------------------------------------------------------------
// Per-run Codex profile (platform MCP servers + no plugin marketplace sync)
// ---------------------------------------------------------------------------
fn toml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn profile_server_name(raw: &str) -> String {
    let name: String = raw.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(32).collect();
    if name.is_empty() { "mcp".to_string() } else { name }
}

/// Render the per-run Codex config profile. Only MCP servers + run-safety feature switches
/// belong here; model/provider/auth live in the base `$CODEX_HOME/config.toml`.
fn build_profile_toml(mcp_servers: &[Value]) -> String {
    let mut s = String::from("# Auto-generated per-run profile for a Puck Codex CLI run. Safe to delete.\n");
    s.push_str("check_for_update_on_startup = false\n\n[features]\nplugins = false\napps = false\n");
    let mut used: HashSet<String> = HashSet::new();
    for m in mcp_servers {
        let base = profile_server_name(m.get("name").and_then(Value::as_str).unwrap_or("mcp"));
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.clone()) { name = format!("{}-{}", base, n); n += 1; }
        let typ = m.get("type").and_then(Value::as_str).unwrap_or("http");
        let key = toml_escape(&name);
        if typ == "stdio" {
            s.push_str(&format!("\n[mcp_servers.{}]\ncommand = {}\n", key, toml_escape(m.get("command").and_then(Value::as_str).unwrap_or(""))));
            let args: Vec<String> = m.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(toml_escape)).collect()).unwrap_or_default();
            s.push_str(&format!("args = [{}]\n", args.join(", ")));
            let env = m.get("env").and_then(Value::as_array).cloned().unwrap_or_default();
            if !env.is_empty() {
                s.push_str(&format!("[mcp_servers.{}.env]\n", key));
                for e in &env {
                    let k = e.get("name").and_then(Value::as_str).unwrap_or("");
                    let v = e.get("value").and_then(Value::as_str).unwrap_or("");
                    if !k.is_empty() { s.push_str(&format!("{} = {}\n", toml_escape(k), toml_escape(v))); }
                }
            }
        } else {
            s.push_str(&format!("\n[mcp_servers.{}]\nurl = {}\n", key, toml_escape(m.get("url").and_then(Value::as_str).unwrap_or(""))));
            let headers = m.get("headers").and_then(Value::as_array).cloned().unwrap_or_default();
            if !headers.is_empty() {
                s.push_str(&format!("[mcp_servers.{}.http_headers]\n", key));
                for h in &headers {
                    let k = h.get("name").and_then(Value::as_str).unwrap_or("");
                    let v = h.get("value").and_then(Value::as_str).unwrap_or("");
                    if !k.is_empty() { s.push_str(&format!("{} = {}\n", toml_escape(k), toml_escape(v))); }
                }
            }
        }
    }
    s
}

struct ProfileGuard(PathBuf);
impl Drop for ProfileGuard {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}

fn write_profile(run_id: &str, home: &Path, mcp_servers: &[Value]) -> Result<(String, ProfileGuard), String> {
    std::fs::create_dir_all(home).map_err(|e| format!("创建 CODEX_HOME 失败（{}）：{}", home.display(), e))?;
    let clean: String = run_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(48).collect();
    let clean = if clean.is_empty() { "run".to_string() } else { clean };
    let profile = format!("puck-run-{}", clean);
    let path = home.join(format!("{}.config.toml", profile));
    std::fs::write(&path, build_profile_toml(mcp_servers)).map_err(|e| format!("写入 Codex 运行配置失败（{}）：{}", path.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok((profile, ProfileGuard(path)))
}

// ---------------------------------------------------------------------------
// Run options / result
// ---------------------------------------------------------------------------
pub struct CodexOptions {
    pub run_id: String,
    pub cwd: String,
    pub session_id: Option<String>,
    pub prompt: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    pub mcp_servers: Vec<Value>,
    pub trace_tx: Option<mpsc::UnboundedSender<TraceEvent>>,
    pub cancel: watch::Receiver<bool>,
    pub timeout_ms: u64,
    /// Extra environment variables for the Codex child (PUCK_AGENT_ROLE / PUCK_SUBAGENT_DEPTH).
    pub env: Vec<(String, String)>,
    pub codex_bin: String,
    pub codex_home: PathBuf,
}

#[derive(Default)]
pub struct CodexResult {
    pub text: String,
    pub thought: String,
    pub stop_reason: String,
    pub usage_used: i64,
    pub usage_size: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    pub thought_tokens: i64,
    pub total_tokens: i64,
    pub cost_usd: f64,
    pub tools: Vec<ToolInfo>,
    pub duration_ms: i64,
    pub session_id: Option<String>,
    pub cancelled: bool,
    pub resumed: bool,
}

// ---------------------------------------------------------------------------
// Event → trace / result state
// ---------------------------------------------------------------------------
#[derive(Default)]
struct UsageCounts { input: i64, cached: i64, output: i64, reasoning: i64 }

#[derive(Default)]
struct RunState {
    session_id: Option<String>,
    started_thread: bool,
    turn_started: bool,
    turn_completed: bool,
    text_final: Vec<String>,
    text_partial: Vec<String>,
    text_any: Vec<String>,
    thought: String,
    tools: Vec<ToolInfo>,
    tool_index: HashMap<String, usize>,
    tool_started_at: HashMap<String, i64>,
    usage: UsageCounts,
    failed_msg: Option<String>,
    last_error: Option<String>,
    synthetic_seq: u64,
}

struct ToolSpec {
    title: String,
    kind: &'static str,
    input: Value,
    output: String,
    status: String,
}

fn stringify_error(v: &Value) -> String {
    if let Some(s) = v.as_str() { return s.to_string(); }
    if let Some(s) = v.get("message").and_then(Value::as_str) { return s.to_string(); }
    if let Some(s) = v.get("error").and_then(Value::as_str) { return s.to_string(); }
    trunc(&v.to_string(), 600)
}

fn input_to_string(v: &Value) -> String {
    if v.is_null() { String::new() } else if let Some(s) = v.as_str() { trunc(s, 6000) } else { trunc(&v.to_string(), 6000) }
}

fn reasoning_text(item: &Value) -> String {
    if let Some(s) = item.get("text").and_then(Value::as_str) { if !s.trim().is_empty() { return s.to_string(); } }
    for key in ["summary", "content"] {
        if let Some(arr) = item.get(key).and_then(Value::as_array) {
            let parts: Vec<String> = arr.iter().filter_map(|x| {
                x.as_str().map(|s| s.to_string()).or_else(|| x.get("text").and_then(Value::as_str).map(|s| s.to_string()))
            }).filter(|s| !s.trim().is_empty()).collect();
            if !parts.is_empty() { return parts.join("\n"); }
        } else if let Some(s) = item.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() { return s.to_string(); }
        }
    }
    String::new()
}

fn mcp_output(result: &Value, error: &Value, fallback: &Value) -> String {
    if !error.is_null() { let s = stringify_error(error); if !s.is_empty() { return trunc(&s, 12000); } }
    if !result.is_null() {
        if let Some(s) = result.as_str() { return trunc(s, 12000); }
        if let Some(items) = result.get("content").and_then(Value::as_array) {
            let parts: Vec<String> = items.iter().filter_map(|it| {
                it.get("text").and_then(Value::as_str).map(|s| s.to_string())
                    .or_else(|| it.get("content").and_then(Value::as_str).map(|s| s.to_string()))
                    .or_else(|| it.as_str().map(|s| s.to_string()))
            }).filter(|s| !s.is_empty()).collect();
            if !parts.is_empty() { return trunc(&parts.join("\n"), 12000); }
        }
        return trunc(&result.to_string(), 12000);
    }
    if !fallback.is_null() { return trunc(&fallback.to_string(), 12000); }
    String::new()
}

fn item_status(item: &Value, default: &str) -> String {
    match item.get("status").and_then(Value::as_str) {
        Some("in_progress") | Some("running") => "in_progress".to_string(),
        Some("failed") | Some("error") => "failed".to_string(),
        Some("completed") | Some("done") => "completed".to_string(),
        Some("pending") => "pending".to_string(),
        _ => default.to_string(),
    }
}

fn generic_input(item: &Value) -> Value {
    let mut m = item.as_object().cloned().unwrap_or_default();
    for k in ["id", "type", "status", "phase"] { m.remove(k); }
    Value::Object(m)
}

/// Map one Codex `item` to a Puck tool row. Returns `None` for non-tool items
/// (`agent_message` / `reasoning` / `error`).
fn tool_spec(item: &Value, default_status: &str) -> Option<ToolSpec> {
    let typ = item.get("type").and_then(Value::as_str).unwrap_or("");
    let status = item_status(item, default_status);
    match typ {
        "command_execution" => {
            let command = item.get("command").and_then(Value::as_str).unwrap_or("").to_string();
            let mut output = item.get("aggregated_output").and_then(Value::as_str).unwrap_or("").to_string();
            let exit_code = item.get("exit_code").and_then(Value::as_i64);
            let mut status = status;
            if let Some(code) = exit_code {
                if code != 0 && status != "in_progress" {
                    status = "failed".to_string();
                    if !output.is_empty() && !output.ends_with('\n') { output.push('\n'); }
                    output.push_str(&format!("[exit code: {}]", code));
                }
            }
            Some(ToolSpec { title: "bash".to_string(), kind: "execute", input: json!({"command": command}), output, status })
        }
        "file_change" => {
            let changes = item.get("changes").cloned().unwrap_or_else(|| json!([]));
            let arr = changes.as_array().cloned().unwrap_or_default();
            let first_path = arr.first().and_then(|c| c.get("path")).and_then(Value::as_str).unwrap_or("").to_string();
            let all_add = !arr.is_empty() && arr.iter().all(|c| c.get("kind").and_then(Value::as_str) == Some("add"));
            let out: Vec<String> = arr.iter().map(|c| {
                format!("{} {}", c.get("kind").and_then(Value::as_str).unwrap_or("update"), c.get("path").and_then(Value::as_str).unwrap_or(""))
            }).collect();
            Some(ToolSpec {
                title: if all_add { "write".to_string() } else { "edit".to_string() },
                kind: "edit",
                input: json!({"path": first_path, "changes": changes}),
                output: trunc(&out.join("\n"), 12000),
                status,
            })
        }
        "mcp_tool_call" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            let arguments = item.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let error = item.get("error").cloned().unwrap_or(Value::Null);
            let result = item.get("result").cloned().unwrap_or(Value::Null);
            let has_error = !error.is_null() && error.as_str().map(|s| !s.is_empty()).unwrap_or(true);
            let output = mcp_output(&result, &error, &Value::Null);
            let mut status = status;
            if has_error && status != "in_progress" { status = "failed".to_string(); }
            Some(ToolSpec { title: format!("mcp__{}__{}", server, tool), kind: "other", input: arguments, output, status })
        }
        "web_search" => {
            Some(ToolSpec { title: "web_search".to_string(), kind: "fetch", input: generic_input(item), output: mcp_output(&item.get("results").cloned().unwrap_or(Value::Null), &Value::Null, &Value::Null), status })
        }
        "todo_list" => Some(ToolSpec { title: "todo".to_string(), kind: "other", input: generic_input(item), output: String::new(), status }),
        "collab_tool_call" | "sub_agent_activity" => Some(ToolSpec { title: "subagent".to_string(), kind: "other", input: generic_input(item), output: String::new(), status }),
        _ => {
            if typ.is_empty() { return None; }
            let output = item.get("output").and_then(Value::as_str).or_else(|| item.get("result").and_then(Value::as_str)).unwrap_or("").to_string();
            Some(ToolSpec { title: typ.to_string(), kind: "other", input: generic_input(item), output: trunc(&output, 12000), status })
        }
    }
}

impl RunState {
    fn emit_thought(&mut self, text: &str, trace_tx: &Option<mpsc::UnboundedSender<TraceEvent>>) {
        if text.trim().is_empty() { return; }
        self.thought.push_str(text);
        if !self.thought.ends_with('\n') { self.thought.push('\n'); }
        if let Some(tx) = trace_tx { let _ = tx.send(TraceEvent::Thought(text.to_string())); }
    }

    fn tool_id(&mut self, item: &Value) -> String {
        if let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) { return id.to_string(); }
        self.synthetic_seq += 1;
        format!("codex-item-{}", self.synthetic_seq)
    }

    fn handle_event(&mut self, v: &Value, trace_tx: &Option<mpsc::UnboundedSender<TraceEvent>>, now: i64) {
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "thread.started" => {
                if let Some(id) = v.get("thread_id").and_then(Value::as_str).filter(|s| !s.is_empty()) { self.session_id = Some(id.to_string()); }
                self.started_thread = true;
            }
            "turn.started" => { self.turn_started = true; }
            "turn.completed" => {
                self.turn_completed = true;
                if let Some(u) = v.get("usage") {
                    self.usage.input = u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                    self.usage.cached = u.get("cached_input_tokens").and_then(Value::as_i64).unwrap_or(0);
                    self.usage.output = u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                    self.usage.reasoning = u.get("reasoning_output_tokens").and_then(Value::as_i64).unwrap_or(0);
                }
            }
            "turn.failed" => {
                let msg = v.pointer("/error/message").and_then(Value::as_str).map(|s| s.to_string())
                    .or_else(|| v.get("error").map(stringify_error))
                    .or_else(|| v.get("message").and_then(Value::as_str).map(|s| s.to_string()))
                    .unwrap_or_else(|| "codex turn failed".to_string());
                self.failed_msg = Some(msg);
            }
            "error" => {
                let msg = v.get("message").and_then(Value::as_str).map(|s| s.to_string())
                    .or_else(|| v.get("error").map(stringify_error))
                    .unwrap_or_else(|| trunc(&v.to_string(), 500));
                self.last_error = Some(msg);
            }
            "item.started" | "item.updated" | "item.completed" => {
                let ev = v.get("type").and_then(Value::as_str).unwrap_or("item.completed");
                if let Some(item) = v.get("item") { self.handle_item(ev, item, trace_tx, now); }
            }
            _ => {}
        }
    }

    fn handle_item(&mut self, event: &str, item: &Value, trace_tx: &Option<mpsc::UnboundedSender<TraceEvent>>, now: i64) {
        let typ = item.get("type").and_then(Value::as_str).unwrap_or("");
        match typ {
            "agent_message" => {
                if event != "item.completed" { return; }
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() { return; }
                let phase = item.get("phase").and_then(Value::as_str).unwrap_or("");
                self.text_any.push(text.to_string());
                match phase {
                    "commentary" => {
                        self.emit_thought(text, trace_tx);
                    }
                    "partial_answer" => { self.text_partial.push(text.to_string()); }
                    _ => { self.text_final.push(text.to_string()); }
                }
            }
            "reasoning" => {
                if event == "item.started" { return; }
                let text = reasoning_text(item);
                if !text.is_empty() { self.emit_thought(&text, trace_tx); }
            }
            "error" => {
                if event != "item.completed" { return; }
                let sev = item.get("severity").and_then(Value::as_str).unwrap_or("error");
                let msg = item.get("message").and_then(Value::as_str).unwrap_or("");
                if sev == "warning" {
                    eprintln!("[codex] warning: {}", trunc(msg, 240));
                } else if !msg.is_empty() {
                    self.last_error = Some(msg.to_string());
                }
            }
            _ => {
                if event == "item.started" { self.start_tool(item, trace_tx, now); }
                else if event == "item.updated" { self.update_tool(item, trace_tx, now, false); }
                else { self.update_tool(item, trace_tx, now, true); }
            }
        }
    }

    fn start_tool(&mut self, item: &Value, trace_tx: &Option<mpsc::UnboundedSender<TraceEvent>>, now: i64) {
        let Some(spec) = tool_spec(item, "in_progress") else { return; };
        let id = self.tool_id(item);
        let tool = ToolInfo {
            id: id.clone(), title: spec.title.clone(), kind: spec.kind.to_string(), status: spec.status.clone(),
            input: input_to_string(&spec.input), output: trunc(&spec.output, 12000), duration_ms: None,
        };
        if let Some(&idx) = self.tool_index.get(&id) { self.tools[idx] = tool; }
        else { self.tool_index.insert(id.clone(), self.tools.len()); self.tools.push(tool); }
        self.tool_started_at.entry(id.clone()).or_insert(now);
        if let Some(tx) = trace_tx {
            let _ = tx.send(TraceEvent::ToolStart { id, title: spec.title, kind: spec.kind.to_string(), status: spec.status, input: spec.input });
        }
    }

    fn update_tool(&mut self, item: &Value, trace_tx: &Option<mpsc::UnboundedSender<TraceEvent>>, now: i64, completed: bool) {
        let Some(spec) = tool_spec(item, if completed { "completed" } else { "in_progress" }) else { return; };
        let id = self.tool_id(item);
        if !self.tool_index.contains_key(&id) {
            // A completed/updated item without a prior started event: synthesize the start row
            // first so the trace timeline and tool map stay consistent.
            self.start_tool(item, trace_tx, now);
        }
        let Some(&idx) = self.tool_index.get(&id) else { return; };
        let started = self.tool_started_at.get(&id).copied();
        let status = if completed { spec.status.clone() } else { "in_progress".to_string() };
        let output = trunc(&spec.output, 12000);
        if let Some(tool) = self.tools.get_mut(idx) {
            tool.title = spec.title.clone();
            tool.kind = spec.kind.to_string();
            tool.status = status.clone();
            if !spec.input.is_null() { tool.input = input_to_string(&spec.input); }
            if completed || !output.is_empty() { tool.output = output.clone(); }
            tool.duration_ms = if completed { started.map(|s| (now - s).max(0)) } else { tool.duration_ms };
        }
        let out_for_event = self.tools.get(idx).map(|t| t.output.clone()).unwrap_or(output);
        if let Some(tx) = trace_tx {
            let _ = tx.send(TraceEvent::ToolUpdate { id, title: Some(spec.title), kind: Some(spec.kind.to_string()), status, input: None, output: out_for_event });
        }
    }

    fn final_text(&self) -> String {
        if !self.text_final.is_empty() { return self.text_final.join("\n"); }
        if !self.text_partial.is_empty() { return self.text_partial.join("\n"); }
        self.text_any.join("\n")
    }
}

// ---------------------------------------------------------------------------
// Process execution
// ---------------------------------------------------------------------------
struct AttemptOutcome {
    result: Result<CodexResult, String>,
    started: bool,
    timed_out: bool,
}

async fn wait_cancel(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() { return; }
    loop {
        if cancel.changed().await.is_err() { return; }
        if *cancel.borrow() { return; }
    }
}

fn codex_args(opts: &CodexOptions, resume_sid: Option<&str>, profile: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    // `-p` / `--profile` is a global option: `codex -p <profile> exec [resume ...] ...`.
    if let Some(p) = profile { args.push("-p".into()); args.push(p.to_string()); }
    args.push("exec".into());
    if let Some(sid) = resume_sid { args.push("resume".into()); args.push(sid.to_string()); }
    for a in ["--json", "--skip-git-repo-check", "--dangerously-bypass-approvals-and-sandbox"] { args.push(a.into()); }
    if let Some(m) = opts.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) { args.push("--model".into()); args.push(m.to_string()); }
    if let Some(r) = opts.reasoning.as_deref().map(str::trim).filter(|s| !s.is_empty()) { args.push("--effort".into()); args.push(r.to_string()); }
    // `-` reads the prompt from stdin.
    args.push("-".into());
    args
}

async fn run_attempt(opts: &CodexOptions, resume_sid: Option<&str>, profile: Option<&str>) -> AttemptOutcome {
    let args = codex_args(opts, resume_sid, profile);
    let mut cmd = tokio::process::Command::new(&opts.codex_bin);
    cmd.args(&args)
        .current_dir(&opts.cwd)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .env("CODEX_HOME", &opts.codex_home)
        .env("NO_COLOR", "1")
        .kill_on_drop(true);
    for (k, v) in &opts.env { cmd.env(k, v); }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return AttemptOutcome { result: Err(format!("启动 codex 失败（{}）：{}", opts.codex_bin, e)), started: false, timed_out: false },
    };
    let pid = child.id();
    let _pid_guard = PidGuard(pid.map(|p| { active_pids().lock().unwrap().insert(p); p }));
    eprintln!("[runtime] codex child pid={:?} resume={} args={}", pid, resume_sid.is_some(), args.join(" "));

    // Prompt via stdin (write in a task so a large prompt can never deadlock the event loop).
    if let Some(mut stdin) = child.stdin.take() {
        let prompt = opts.prompt.clone();
        tokio::spawn(async move {
            let _ = stdin.write_all(prompt.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }

    let last_activity = Arc::new(AtomicU64::new(now_ms().max(0) as u64));
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    if let Some(stdout) = child.stdout.take() {
        let la = last_activity.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let t = line.trim();
                if t.is_empty() { continue; }
                la.store(now_ms().max(0) as u64, Ordering::SeqCst);
                if let Ok(v) = serde_json::from_str::<Value>(t) { if tx.send(v).is_err() { break; } }
            }
        });
    }
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(mut se) = child.stderr.take() {
        let tail = stderr_tail.clone();
        let la = last_activity.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                match se.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        la.store(now_ms().max(0) as u64, Ordering::SeqCst);
                        let s = String::from_utf8_lossy(&buf[..n]).to_string();
                        let mut t = tail.lock().unwrap();
                        t.push_str(&s);
                        if t.chars().count() > 8000 { *t = t.chars().rev().take(4000).collect::<String>().chars().rev().collect(); }
                    }
                }
            }
        });
    }

    let started_at = now_ms();
    let idle_ms = opts.timeout_ms;
    let mut state = RunState::default();
    let mut cancel_rx = opts.cancel.clone();
    let mut cancelled = false;
    let mut timed_out = false;
    let mut cancel_sent = false;
    let mut kill_deadline: Option<tokio::time::Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            biased;
            _ = wait_cancel(&mut cancel_rx), if !cancel_sent => {
                cancel_sent = true; cancelled = true;
                signal_group(pid, "INT");
                kill_deadline = Some(tokio::time::Instant::now() + KILL_GRACE);
            }
            msg = rx.recv() => {
                match msg {
                    Some(v) => state.handle_event(&v, &opts.trace_tx, now_ms()),
                    None => break,
                }
            }
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                if !cancel_sent && idle_ms > 0 {
                    let last = last_activity.load(Ordering::SeqCst) as i64;
                    if now_ms() - last > idle_ms as i64 {
                        timed_out = true; cancel_sent = true; cancelled = true;
                        eprintln!("[runtime] codex inactivity timeout ({}ms): killing group {}", idle_ms, pid.unwrap_or(0));
                        signal_group(pid, "INT");
                        kill_deadline = Some(now + KILL_GRACE);
                    }
                }
                if let Some(dl) = kill_deadline {
                    if now >= dl {
                        signal_group(pid, "KILL");
                        break;
                    }
                }
            }
        }
    }

    // Reap the child (bounded wait; a stuck process group is SIGKILLed).
    let mut exit_status: Option<std::process::ExitStatus> = None;
    match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(Ok(st)) => exit_status = Some(st),
        _ => {
            signal_group(pid, "KILL");
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
    }
    let duration_ms = now_ms() - started_at;
    let stderr_text = stderr_tail.lock().unwrap().clone();
    let stderr_trim = stderr_text.trim();

    if timed_out {
        return AttemptOutcome {
            result: Err(format!("任务长时间无进展（{}s 内没有任何输出或工具调用），已中止", idle_ms / 1000)),
            started: state.started_thread,
            timed_out: true,
        };
    }

    // Token accounting: Codex/OpenAI usage counts cached input *inside* input_tokens and
    // reasoning output *inside* output_tokens. Puck stores the three buckets separately and
    // prices thinking at the output rate, so split them without double counting:
    //   input = input_tokens - cached_input_tokens
    //   cached = cached_input_tokens
    //   output = output_tokens - reasoning_output_tokens
    //   thought = reasoning_output_tokens
    //   total = original input_tokens + output_tokens
    let input_total = state.usage.input.max(0);
    let cached = state.usage.cached.max(0);
    let output_total = state.usage.output.max(0);
    let reasoning = state.usage.reasoning.max(0).min(output_total);
    let payload = CodexResult {
        text: state.final_text(),
        thought: state.thought.trim_end().to_string(),
        stop_reason: if cancelled { "cancelled".to_string() } else { "end_turn".to_string() },
        usage_used: input_total,
        usage_size: context_window_for(opts.model.as_deref(), &opts.codex_home),
        input_tokens: (input_total - cached).max(0),
        output_tokens: (output_total - reasoning).max(0),
        cached_tokens: cached,
        thought_tokens: reasoning,
        total_tokens: input_total + output_total,
        cost_usd: 0.0,
        tools: state.tools.clone(),
        duration_ms,
        session_id: state.session_id.clone(),
        cancelled: cancelled || timed_out,
        resumed: resume_sid.is_some(),
    };
    if cancelled {
        return AttemptOutcome { result: Ok(payload), started: state.started_thread, timed_out: false };
    }

    let exit_ok = exit_status.map(|s| s.success()).unwrap_or(false);
    let exit_code = exit_status.and_then(|s| s.code());
    let explicit_error = state.failed_msg.clone().or_else(|| state.last_error.clone()).filter(|s| !s.trim().is_empty());
    if !exit_ok || explicit_error.is_some() || !state.turn_completed {
        let mut msg = explicit_error.unwrap_or_default();
        if msg.is_empty() && !stderr_trim.is_empty() { msg = trunc(stderr_trim, 800); }
        if msg.is_empty() { msg = format!("codex 未正常完成（退出码 {}）", exit_code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into())); }
        return AttemptOutcome { result: Err(format!("codex 运行失败：{}", msg)), started: state.started_thread, timed_out: false };
    }
    if !state.turn_started && state.session_id.is_none() {
        let mut msg = if stderr_trim.is_empty() { "codex 没有返回任何事件".to_string() } else { trunc(stderr_trim, 800) };
        if msg.is_empty() { msg = "codex 没有返回任何事件".to_string(); }
        return AttemptOutcome { result: Err(format!("codex 运行失败：{}", msg)), started: false, timed_out: false };
    }
    AttemptOutcome { result: Ok(payload), started: state.started_thread, timed_out: false }
}

/// Run one Codex turn. Transparently falls back to a fresh thread when `session_id` cannot be
/// resumed before the thread starts (the pipeline then records `session_resume_failed`).
pub async fn run_codex(opts: CodexOptions) -> Result<CodexResult, String> {
    let (profile_name, _profile_guard) = write_profile(&opts.run_id, &opts.codex_home, &opts.mcp_servers)?;
    let requested_sid = opts.session_id.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let mut outcome = run_attempt(&opts, requested_sid.as_deref(), Some(&profile_name)).await;
    let mut resumed = requested_sid.is_some() && outcome.result.is_ok();
    if let Some(sid) = requested_sid.as_deref() {
        if outcome.result.is_err() && !outcome.started && !outcome.timed_out {
            let err = outcome.result.as_ref().err().cloned().unwrap_or_default();
            eprintln!("[runtime] codex resume failed session={} ({}) → starting a new thread", sid, trunc(&err, 240));
            outcome = run_attempt(&opts, None, Some(&profile_name)).await;
            resumed = false;
        }
    }
    let mut res = outcome.result?;
    res.resumed = resumed;
    Ok(res)
}

// ---------------------------------------------------------------------------
// Model / reasoning catalog for the role editor (`GET /api/models?executor=codex-cli`)
// ---------------------------------------------------------------------------
fn reasoning_union(entries: &[CatalogModel], default_slug: Option<&str>) -> Vec<String> {
    let mut seen: Vec<String> = vec![];
    let ordered = entries.iter().find(|e| Some(e.slug.as_str()) == default_slug).into_iter().chain(entries.iter());
    for e in ordered {
        for l in &e.levels { if !seen.contains(l) { seen.push(l.clone()); } }
    }
    let mut out: Vec<String> = LEVEL_ORDER.iter().filter(|l| seen.iter().any(|s| s == *l)).map(|s| s.to_string()).collect();
    for s in seen { if !out.contains(&s) { out.push(s); } }
    out
}

fn models_payload(entries: Vec<CatalogModel>, default_model: Option<&str>, default_effort: Option<&str>, source: &str, error: Option<String>) -> Value {
    let default_slug: Option<String> = default_model.map(|s| s.trim().to_string())
        .filter(|m| entries.iter().any(|e| &e.slug == m))
        .or_else(|| entries.first().map(|e| e.slug.clone()));
    let levels = reasoning_union(&entries, default_slug.as_deref());
    let default_effort: Option<String> = default_effort.map(|s| s.trim().to_string()).filter(|e| levels.contains(e))
        .or_else(|| entries.iter().find(|e| Some(&e.slug) == default_slug.as_ref()).and_then(|e| e.default_level.clone()).filter(|e| levels.contains(e)))
        .or_else(|| levels.first().cloned());
    let models: Vec<Value> = entries.iter().map(|e| json!({
        "value": e.slug, "label": e.label, "name": e.label, "group": "", "provider": "",
        "description": e.description, "reasoning": !e.levels.is_empty(), "contextWindow": e.context_window,
        "isDefault": default_slug.as_deref() == Some(e.slug.as_str()),
    })).collect();
    let r_opts: Vec<Value> = levels.iter().map(|l| json!({"value": l, "label": level_label(l), "isDefault": default_effort.as_deref() == Some(l.as_str())})).collect();
    let default_label = default_slug.as_ref().and_then(|slug| entries.iter().find(|e| &e.slug == slug)).map(|e| e.label.clone());
    json!({
        "executor": EXECUTOR_ID,
        "models": models,
        "default": default_slug,
        "defaultLabel": default_label,
        "source": source,
        "reasoning": {
            "options": r_opts,
            "default": default_effort,
            "defaultLabel": default_effort.as_deref().map(level_label),
            "source": format!("{}:supported_reasoning_levels", source),
        },
        "error": error,
    })
}

fn models_error(source: &str, error: String) -> Value {
    models_payload(vec![], None, None, source, Some(error))
}

fn env_models_payload(home: &Path) -> Option<Value> {
    let models = env_models();
    if models.is_empty() { return None; }
    let levels: Vec<String> = {
        let e = env_list("PUCK_CODEX_REASONING_LEVELS");
        if e.is_empty() { DEFAULT_REASONING_LEVELS.iter().map(|s| s.to_string()).collect() } else { e }
    };
    let cfg = read_config(home);
    let default_model = env_list("PUCK_CODEX_MODEL").into_iter().next().or_else(|| cfg.get("model").cloned());
    let default_effort = env_list("PUCK_CODEX_REASONING").into_iter().next()
        .or_else(|| cfg.get("model_reasoning_effort").cloned())
        .or_else(|| Some("high".to_string()));
    let entries: Vec<CatalogModel> = models.iter().map(|m| CatalogModel {
        slug: m.clone(), label: model_label(m), description: String::new(),
        default_level: default_effort.clone(), levels: levels.clone(),
        context_window: { let cw = context_window_for(Some(m), home); if cw > 0 { Some(cw) } else { None } },
    }).collect();
    Some(models_payload(entries, default_model.as_deref(), default_effort.as_deref(), "codex-cli:env(PUCK_CODEX_MODELS)", None))
}

/// Query the selectable Codex model catalog (`codex debug models`) on the Runtime host.
pub async fn list_models() -> Value { list_models_with(&default_bin(), &default_home()).await }

async fn list_models_with(bin: &str, home: &Path) -> Value {
    let source = "codex-cli:codex debug models";
    if let Some(v) = env_models_payload(home) { return v; }
    let out = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new(bin).args(["debug", "models"])
            .env("CODEX_HOME", home).env("NO_COLOR", "1")
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).output(),
    ).await;
    let output = match out {
        Err(_) => return models_error(source, "查询 Codex 模型目录超时（20s）".to_string()),
        Ok(Err(e)) => return models_error(source, format!("启动 codex debug models 失败：{}", e)),
        Ok(Ok(o)) => o,
    };
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if err.is_empty() { format!("codex debug models 退出码 {:?}", output.status.code()) } else { trunc(&err, 600) };
        return models_error(source, format!("查询 Codex 模型目录失败：{}", msg));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let cat: Value = match serde_json::from_str(text.trim()) {
        Ok(v) => v,
        Err(e) => return models_error(source, format!("解析 Codex 模型目录失败：{}", e)),
    };
    let entries = parse_catalog(&cat);
    if entries.is_empty() {
        return models_error(source, "Codex 模型目录为空".to_string());
    }
    let cfg = read_config(home);
    models_payload(entries, cfg.get("model").map(|s| s.as_str()), cfg.get("model_reasoning_effort").map(|s| s.as_str()), source, None)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);
    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("puck-codex-{}-{}-{}-{}", tag, std::process::id(), now_ms(), n));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    fn write_exe(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn opts(bin: &str, home: &Path, cwd: &Path, cancel: watch::Receiver<bool>) -> CodexOptions {
        CodexOptions {
            run_id: "run_test_codex".into(), cwd: cwd.to_string_lossy().to_string(), session_id: None,
            prompt: "请回复 ok".into(), model: Some("deepseek-flash".into()), reasoning: Some("high".into()),
            mcp_servers: vec![], trace_tx: None, cancel, timeout_ms: 20_000,
            env: vec![], codex_bin: bin.to_string(), codex_home: home.to_path_buf(),
        }
    }

    #[test]
    fn profile_toml_injects_platform_mcp_servers_and_disables_plugin_sync() {
        let servers = vec![
            json!({"type":"http","name":"demo","url":"http://127.0.0.1:28582/v1/hub/demo_mcp","headers":[{"name":"Accept","value":"application/json, text/event-stream"},{"name":"Authorization","value":"Bearer abc\"def"}]}),
            json!({"type":"stdio","name":"local tool","command":"/usr/bin/python3","args":["-m","srv","--flag","a b"],"env":[{"name":"TOKEN","value":"x=y"}]}),
            json!({"type":"http","name":"demo","url":"http://second"}),
        ];
        let toml = build_profile_toml(&servers);
        assert!(toml.contains("plugins = false"), "{}", toml);
        assert!(toml.contains("apps = false"), "{}", toml);
        assert!(toml.contains("[mcp_servers.\"demo\"]"), "{}", toml);
        assert!(toml.contains("url = \"http://127.0.0.1:28582/v1/hub/demo_mcp\""), "{}", toml);
        assert!(toml.contains("[mcp_servers.\"demo\".http_headers]"), "{}", toml);
        assert!(toml.contains("\"Accept\" = \"application/json, text/event-stream\""), "{}", toml);
        assert!(toml.contains("\"Authorization\" = \"Bearer abc\\\"def\""), "{}", toml);
        assert!(toml.contains("[mcp_servers.\"local_tool\"]"), "{}", toml);
        assert!(toml.contains("command = \"/usr/bin/python3\""), "{}", toml);
        assert!(toml.contains("args = [\"-m\", \"srv\", \"--flag\", \"a b\"]"), "{}", toml);
        assert!(toml.contains("[mcp_servers.\"local_tool\".env]"), "{}", toml);
        assert!(toml.contains("\"TOKEN\" = \"x=y\""), "{}", toml);
        // Duplicate names must not produce duplicate TOML tables.
        assert!(toml.contains("[mcp_servers.\"demo-2\"]"), "{}", toml);
        assert_eq!(toml.matches("[mcp_servers.\"demo\"]").count(), 1);
    }

    #[test]
    fn parse_catalog_filters_hidden_models_and_builds_reasoning_menu() {
        let cat = json!({"models":[
            {"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","description":"best","default_reasoning_level":"low","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"}],"context_window":272000,"visibility":"list"},
            {"slug":"gpt-5.5","display_name":"GPT-5.5","description":"old","default_reasoning_level":"medium","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"},{"effort":"max"}],"context_window":272000,"visibility":"list"},
            {"slug":"codex-auto-review","display_name":"Auto Review","default_reasoning_level":"medium","supported_reasoning_levels":[{"effort":"medium"}],"visibility":"hide"}
        ]});
        let entries = parse_catalog(&cat);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].slug, "gpt-6.3-astra");
        let v = models_payload(entries, Some("gpt-5.5"), Some("medium"), "test", None);
        assert_eq!(v["executor"], "codex-cli");
        assert_eq!(v["models"].as_array().unwrap().len(), 2);
        assert_eq!(v["models"][1]["value"], "gpt-5.5");
        assert_eq!(v["models"][1]["isDefault"], true);
        assert_eq!(v["models"][0]["isDefault"], false);
        assert_eq!(v["default"], "gpt-5.5");
        assert_eq!(v["defaultLabel"], "GPT-5.5");
        let levels: Vec<&str> = v["reasoning"]["options"].as_array().unwrap().iter().map(|o| o["value"].as_str().unwrap()).collect();
        assert_eq!(levels, vec!["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(v["reasoning"]["default"], "medium");
        let def: Vec<&str> = v["reasoning"]["options"].as_array().unwrap().iter().filter(|o| o["isDefault"] == true).map(|o| o["value"].as_str().unwrap()).collect();
        assert_eq!(def, vec!["medium"]);
        assert_eq!(v["reasoning"]["defaultLabel"], "Medium");
    }

    #[test]
    fn configured_model_slugs_reads_model_catalog_json() {
        let dir = temp_dir("catalog");
        let cat = dir.join("models.json");
        std::fs::write(&cat, json!({"models":[{"slug":"deepseek-flash","visibility":"list"},{"slug":"deepseek-v4-pro","visibility":"list"},{"slug":"hidden","visibility":"hide"}]}).to_string()).unwrap();
        std::fs::write(dir.join("config.toml"), format!("model = \"deepseek-flash\"\nmodel_catalog_json = \"{}\"\n[features]\nplugins = false\n", cat.display())).unwrap();
        assert_eq!(configured_model_slugs_for(&dir), vec!["deepseek-flash".to_string(), "deepseek-v4-pro".to_string()]);
        assert_eq!(context_window_for(Some("deepseek-flash"), &dir), 1_000_000); // deepseek fallback when catalog has no context_window
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn event_script(log: &Path) -> String {
        let log = log.display().to_string();
        format!(r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}.args"
cat > "{log}.prompt"
cat <<'JSONL'
{{"type":"thread.started","thread_id":"thread-abc"}}
{{"type":"turn.started"}}
{{"type":"item.started","item":{{"id":"item_1","type":"command_execution","command":"echo hi","aggregated_output":"","exit_code":null,"status":"in_progress"}}}}
{{"type":"item.completed","item":{{"id":"item_1","type":"command_execution","command":"echo hi","aggregated_output":"hi\n","exit_code":0,"status":"completed"}}}}
{{"type":"item.completed","item":{{"id":"item_2","type":"file_change","changes":[{{"path":"/tmp/a.txt","kind":"add"}}],"status":"completed"}}}}
{{"type":"item.started","item":{{"id":"item_3","type":"mcp_tool_call","server":"demo","tool":"read","arguments":{{"appId":2}},"result":null,"error":null,"status":"in_progress"}}}}
{{"type":"item.completed","item":{{"id":"item_3","type":"mcp_tool_call","server":"demo","tool":"read","arguments":{{"appId":2}},"result":{{"content":[{{"type":"text","text":"hello mcp"}}]}},"error":null,"status":"completed"}}}}
{{"type":"item.completed","item":{{"id":"item_4","type":"agent_message","text":"先查一下文件","phase":"commentary"}}}}
{{"type":"item.completed","item":{{"id":"item_5","type":"agent_message","text":"最终结果","phase":"final_answer"}}}}
{{"type":"turn.completed","usage":{{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":50,"reasoning_output_tokens":20}}}}
JSONL
"#)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_codex_maps_events_to_tools_trace_and_usage() {
        let dir = temp_dir("events");
        let home = dir.join("home"); let cwd = dir.join("cwd"); std::fs::create_dir_all(&home).unwrap(); std::fs::create_dir_all(&cwd).unwrap();
        let log = dir.join("fake.log");
        let bin = write_exe(&dir, "fake-codex", &event_script(&log));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let mut o = opts(bin.to_str().unwrap(), &home, &cwd, cancel_rx);
        o.trace_tx = Some(tx);
        let r = run_codex(o).await.expect("codex run");
        assert_eq!(r.text, "最终结果");
        assert!(r.thought.contains("先查一下文件"), "thought={}", r.thought);
        assert_eq!(r.input_tokens, 600);
        assert_eq!(r.cached_tokens, 400);
        assert_eq!(r.output_tokens, 30);
        assert_eq!(r.thought_tokens, 20);
        assert_eq!(r.total_tokens, 1050);
        assert_eq!(r.session_id.as_deref(), Some("thread-abc"));
        assert_eq!(r.stop_reason, "end_turn");
        assert!(!r.resumed && !r.cancelled);
        assert_eq!(r.tools.len(), 3, "tools={:?}", r.tools.iter().map(|t| &t.title).collect::<Vec<_>>());
        assert_eq!(r.tools[0].title, "bash");
        assert_eq!(r.tools[0].kind, "execute");
        assert_eq!(r.tools[0].status, "completed");
        assert!(r.tools[0].input.contains("echo hi"));
        assert!(r.tools[0].output.contains("hi"));
        assert_eq!(r.tools[1].title, "write");
        assert_eq!(r.tools[1].status, "completed");
        assert!(r.tools[1].input.contains("/tmp/a.txt"));
        assert_eq!(r.tools[2].title, "mcp__demo__read");
        assert!(r.tools[2].output.contains("hello mcp"), "out={}", r.tools[2].output);
        assert!(r.tools[2].duration_ms.is_some());
        // Trace stream: commentary thought + 3 ToolStart and 3 ToolUpdate events.
        let mut evs = vec![];
        while let Ok(e) = rx.try_recv() { evs.push(e); }
        assert!(evs.iter().any(|e| matches!(e, TraceEvent::Thought(t) if t.contains("先查一下文件"))));
        assert_eq!(evs.iter().filter(|e| matches!(e, TraceEvent::ToolStart { .. })).count(), 3);
        assert_eq!(evs.iter().filter(|e| matches!(e, TraceEvent::ToolUpdate { .. })).count(), 3);
        // Args / prompt / profile checks.
        let args = std::fs::read_to_string(format!("{}.args", log.display())).unwrap();
        assert!(args.contains("exec"));
        assert!(args.contains("--json"));
        assert!(args.contains("--skip-git-repo-check"));
        assert!(args.contains("--dangerously-bypass-approvals-and-sandbox"));
        assert!(args.contains("--model deepseek-flash"));
        assert!(args.contains("--effort high"));
        assert!(args.contains("-p puck-run-run_test_codex"));
        assert!(!args.contains("resume"), "new session must not pass resume: {args}");
        let prompt = std::fs::read_to_string(format!("{}.prompt", log.display())).unwrap();
        assert_eq!(prompt, "请回复 ok");
        // Per-run profile must be cleaned up after the run.
        assert!(!home.join("puck-run-run_test_codex.config.toml").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_codex_resumes_existing_thread_with_resume_subcommand() {
        let dir = temp_dir("resume");
        let home = dir.join("home"); let cwd = dir.join("cwd"); std::fs::create_dir_all(&home).unwrap(); std::fs::create_dir_all(&cwd).unwrap();
        let log = dir.join("fake.log");
        let bin = write_exe(&dir, "fake-codex", &event_script(&log));
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let mut o = opts(bin.to_str().unwrap(), &home, &cwd, cancel_rx);
        o.session_id = Some("thread-abc".into());
        let r = run_codex(o).await.expect("resume run");
        assert!(r.resumed);
        let args = std::fs::read_to_string(format!("{}.args", log.display())).unwrap();
        assert!(args.contains("exec resume thread-abc"), "args={args}");
        assert!(args.contains("-p puck-run-run_test_codex"), "global profile flag before subcommand: {args}");
        assert!(args.contains("--json"), "args={args}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_codex_falls_back_to_new_thread_when_resume_fails_before_start() {
        let dir = temp_dir("resumefail");
        let home = dir.join("home"); let cwd = dir.join("cwd"); std::fs::create_dir_all(&home).unwrap(); std::fs::create_dir_all(&cwd).unwrap();
        let log = dir.join("fake.log");
        let log_s = log.display().to_string();
        let body = format!(r#"#!/bin/sh
printf '%s\n' "$*" >> "{log_s}.args"
cat > /dev/null
case "$*" in
  *"resume"*) echo "Error: thread/resume: thread/resume failed: no rollout found" >&2; exit 1 ;;
esac
echo '{{"type":"thread.started","thread_id":"thread-new"}}'
echo '{{"type":"turn.started"}}'
echo '{{"type":"item.completed","item":{{"id":"i1","type":"agent_message","text":"new thread ok","phase":"final_answer"}}}}'
echo '{{"type":"turn.completed","usage":{{"input_tokens":10,"cached_input_tokens":0,"output_tokens":3,"reasoning_output_tokens":0}}}}'
"#);
        let bin = write_exe(&dir, "fake-codex", &body);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let mut o = opts(bin.to_str().unwrap(), &home, &cwd, cancel_rx);
        o.session_id = Some("stale-thread".into());
        let r = run_codex(o).await.expect("fallback run");
        assert!(!r.resumed, "fallback to a new thread must report resumed=false");
        assert_eq!(r.session_id.as_deref(), Some("thread-new"));
        assert_eq!(r.text, "new thread ok");
        let args = std::fs::read_to_string(format!("{}.args", log.display())).unwrap();
        let lines: Vec<&str> = args.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 2, "expected stale resume attempt + new attempt: {args}");
        assert!(lines[0].contains("exec resume stale-thread"));
        assert!(!lines[1].contains("resume"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_codex_surfaces_turn_failed_errors() {
        let dir = temp_dir("failed");
        let home = dir.join("home"); let cwd = dir.join("cwd"); std::fs::create_dir_all(&home).unwrap(); std::fs::create_dir_all(&cwd).unwrap();
        let body = r#"#!/bin/sh
cat > /dev/null
echo '{"type":"thread.started","thread_id":"thread-x"}'
echo '{"type":"turn.started"}'
echo '{"type":"error","message":"unexpected status 401 Unauthorized"}'
echo '{"type":"turn.failed","error":{"message":"boom from api"}}'
exit 1
"#;
        let bin = write_exe(&dir, "fake-codex", body);
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let o = opts(bin.to_str().unwrap(), &home, &cwd, cancel_rx);
        let err = run_codex(o).await.err().expect("must fail");
        assert!(err.contains("codex 运行失败"), "err={err}");
        assert!(err.contains("boom from api"), "err={err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_codex_cancel_kills_process_group_and_returns_cancelled() {
        let dir = temp_dir("cancel");
        let home = dir.join("home"); let cwd = dir.join("cwd"); std::fs::create_dir_all(&home).unwrap(); std::fs::create_dir_all(&cwd).unwrap();
        let body = r#"#!/bin/sh
cat > /dev/null
echo '{"type":"thread.started","thread_id":"thread-cancel"}'
echo '{"type":"turn.started"}'
sleep 30
"#;
        let bin = write_exe(&dir, "fake-codex", body);
        let (ctx, crx) = watch::channel(false);
        let mut o = opts(bin.to_str().unwrap(), &home, &cwd, crx);
        o.timeout_ms = 60_000;
        let started = std::time::Instant::now();
        let task = tokio::spawn(async move { run_codex(o).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = ctx.send(true);
        let r = tokio::time::timeout(Duration::from_secs(10), task).await.expect("cancel timeout").expect("join").expect("cancelled result");
        assert!(r.cancelled);
        assert_eq!(r.stop_reason, "cancelled");
        assert!(started.elapsed() < Duration::from_secs(9), "cancel took {:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_models_parses_debug_models_catalog_and_config_defaults() {
        let dir = temp_dir("models");
        let home = dir.join("home"); std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), "model = \"deepseek-flash\"\nmodel_reasoning_effort = \"high\"\n").unwrap();
        let body = r#"#!/bin/sh
if [ "$1" = "debug" ] && [ "$2" = "models" ]; then
cat <<'JSON'
{"models":[
 {"slug":"deepseek-flash","display_name":"DeepSeek Flash","description":"fast","default_reasoning_level":"high","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"max"}],"context_window":1000000,"visibility":"list"},
 {"slug":"deepseek-v4-pro","display_name":"DeepSeek V4 Pro","description":"pro","default_reasoning_level":"high","supported_reasoning_levels":[{"effort":"high"}],"context_window":1000000,"visibility":"list"}
]}
JSON
exit 0
fi
echo "unexpected args: $*" >&2
exit 2
"#;
        let bin = write_exe(&dir, "fake-codex", body);
        let v = list_models_with(bin.to_str().unwrap(), &home).await;
        assert_eq!(v["executor"], "codex-cli");
        assert_eq!(v["models"].as_array().unwrap().len(), 2, "v={v}");
        assert_eq!(v["models"][0]["value"], "deepseek-flash");
        assert_eq!(v["models"][0]["label"], "DeepSeek Flash");
        assert_eq!(v["models"][0]["isDefault"], true);
        assert_eq!(v["default"], "deepseek-flash");
        assert_eq!(v["defaultLabel"], "DeepSeek Flash");
        assert!(v["error"].is_null(), "v={v}");
        let levels: Vec<&str> = v["reasoning"]["options"].as_array().unwrap().iter().map(|o| o["value"].as_str().unwrap()).collect();
        assert_eq!(levels, vec!["low", "medium", "high", "max"]);
        assert_eq!(v["reasoning"]["default"], "high");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_models_reports_helpful_error_when_cli_missing() {
        let dir = temp_dir("models-missing");
        let home = dir.join("home"); std::fs::create_dir_all(&home).unwrap();
        let v = list_models_with("/definitely/missing/codex-bin", &home).await;
        assert_eq!(v["executor"], "codex-cli");
        assert_eq!(v["models"], json!([]));
        assert!(v["error"].as_str().unwrap_or("").contains("codex debug models"), "v={v}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
