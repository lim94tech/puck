use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};
use crate::acp::{ToolInfo, TraceEvent};
fn now_ms() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }

pub struct PiOptions {
    pub cwd: String,
    pub session_id: Option<String>,
    pub prompt: String,
    pub model: Option<String>,
    pub trace_tx: Option<mpsc::UnboundedSender<TraceEvent>>,
    pub cancel: watch::Receiver<bool>,
    pub session_dir: String,
    pub timeout_ms: u64,
    /// Isolated pi agent dir (auth/models-store symlinks + mcp.json + settings) prepared by the runtime.
    pub agent_dir: Option<String>,
    /// Platform materialized skills root (`<workspace>/.agents-home/skills`), passed via `--skill`.
    pub skill_dir: Option<String>,
    /// Reasoning/thinking level (pi: set_thinking_level RPC value, e.g. low/medium/high/max).
    pub thinking_level: Option<String>,
    /// Extra environment variables for the pi child process (e.g. PUCK_AGENT_ROLE /
    /// PUCK_SUBAGENT_DEPTH so `./puck-subagent` inherits the caller role and guards recursion).
    pub env: Vec<(String, String)>,
}
#[derive(Default)]
pub struct PiResult {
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
}

fn trunc(s: &str, n: usize) -> String { if s.chars().count() > n { s.chars().take(n).collect::<String>() + "…" } else { s.to_string() } }

fn map_kind(name: &str) -> &'static str {
    match name.to_lowercase().as_str() {
        "bash" | "shell" | "execute" => "execute", "read" => "read", "write" | "edit" => "edit",
        "grep" | "glob" | "find" | "ls" => "search", "webfetch" | "web_search" => "fetch", _ => "other",
    }
}

fn result_text(v: &Value) -> String {
    if let Some(s) = v.as_str() { return s.to_string(); }
    if let Some(arr) = v.get("content").and_then(|x| x.as_array()) {
        let parts: Vec<String> = arr.iter().filter_map(|it| {
            if let Some(s) = it.as_str() { return Some(s.to_string()); }
            it.get("text").and_then(|t| t.as_str()).map(|x| x.to_string())
                .or_else(|| it.get("content").and_then(|c| c.as_str()).map(|x| x.to_string()))
        }).collect();
        if !parts.is_empty() { return parts.join("\n"); }
    }
    if let Some(s) = v.get("output").and_then(|x| x.as_str()) { return s.to_string(); }
    if let Some(s) = v.get("text").and_then(|x| x.as_str()) { return s.to_string(); }
    if v.is_null() { return String::new(); }
    trunc(&v.to_string(), 12000)
}

fn content_parts(msg: &Value) -> (String, String) {
    let mut text = String::new(); let mut thought = String::new();
    if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
        for it in arr {
            let typ = it.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match typ {
                "text" => { if let Some(t) = it.get("text").and_then(|v| v.as_str()) { text.push_str(t); } }
                "thinking" => { if let Some(t) = it.get("thinking").and_then(|v| v.as_str()).or_else(|| it.get("text").and_then(|v| v.as_str())) { thought.push_str(t); } }
                _ => {}
            }
        }
    }
    (text, thought)
}

fn parse_stats(v: &Value) -> (i64, i64, i64, i64, i64, f64) {
    let data = v.get("data").unwrap_or(v);
    let base = data.get("session").filter(|x| x.get("tokens").is_some()).unwrap_or(data);
    let tk = base.get("tokens").or_else(|| data.get("tokens"));
    let num = |k: &str| tk.and_then(|t| t.get(k)).and_then(|x| x.as_i64()).unwrap_or(0);
    let input = num("input"); let output = num("output");
    let cached = num("cacheRead") + num("cacheWrite");
    let total = num("total");
    let cost = base.get("cost").and_then(|x| x.as_f64()).or_else(|| data.get("cost").and_then(|x| x.as_f64())).unwrap_or(0.0);
    (input, output, cached, total, total, cost)
}

pub async fn run_pi(opts: PiOptions) -> Result<PiResult, String> {
    let req_sid = opts.session_id.clone().unwrap_or_else(|| format!("pi-{}", now_ms()));
    let (provider, model) = match opts.model.as_deref() {
        Some(m) if m.contains('/') => { let mut it = m.splitn(2, '/'); (it.next().unwrap_or("deepseek").to_string(), it.next().unwrap_or("deepseek-flash").to_string()) }
        Some(m) if !m.is_empty() => ("deepseek".to_string(), m.to_string()),
        _ => ("deepseek".to_string(), "deepseek-flash".to_string()),
    };
    // Platform MCP + skills support:
    // - isolated --agent-dir has auth/models-store symlinks, a generated mcp.json and minimal settings;
    // - extensions are enabled only inside that isolated dir (built-in MCP support needs extensions);
    // - platform skills are loaded explicitly via --skill <skills root> while discovery stays off.
    // Do NOT pass --no-extensions / --no-mcp here: those disable pi's built-in MCP client.
    let mut args: Vec<String> = vec!["--mode".into(), "rpc".into(), "--no-skills".into(), "--no-prompt-templates".into(), "--no-context-files".into(), "--no-approve".into()];
    if let Some(adir) = opts.agent_dir.as_deref().filter(|x| !x.is_empty()) { args.push("--agent-dir".into()); args.push(adir.to_string()); }
    if let Some(sdir) = opts.skill_dir.as_deref().filter(|x| !x.is_empty()) { args.push("--skill".into()); args.push(sdir.to_string()); }
    args.extend(["--provider".into(), provider.clone(), "--model".into(), model.clone(), "--session-dir".into(), opts.session_dir.clone(), "--session-id".into(), req_sid.clone()]);
    let mut cmd = tokio::process::Command::new("pi");
    cmd.args(&args)
        .current_dir(&opts.cwd)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    for (k, v) in &opts.env { cmd.env(k, v); }
    let _ = std::fs::create_dir_all(&opts.session_dir);
    let mut child = cmd.spawn().map_err(|e| format!("spawn pi failed: {}", e))?;
    let mut stdin = child.stdin.take().ok_or("pi stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("pi stdout unavailable")?;
    let stderr = child.stderr.take();
    let (tx_out, mut rx_out) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let line = line.trim();
            if line.is_empty() { continue; }
            if let Ok(v) = serde_json::from_str::<Value>(line) { if tx_out.send(v).is_err() { break; } }
        }
    });
    let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(mut se) = stderr {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                match tokio::io::AsyncReadExt::read(&mut se, &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => { let s = String::from_utf8_lossy(&buf[..n]).to_string(); let mut t = tail.lock().unwrap(); let old: String = t.chars().rev().take(2000).collect::<String>().chars().rev().collect(); *t = format!("{}{}", old, s); }
                }
            }
        });
    }
    async fn send_line(stdin: &mut tokio::process::ChildStdin, v: Value) -> Result<(), String> {
        let line = format!("{}\n", v);
        stdin.write_all(line.as_bytes()).await.map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())
    }
    let _ = send_line(&mut stdin, json!({"id": 1, "type": "get_state"})).await;
    // Wait for get_state response (timeout 10s).
    let mut session_id = req_sid.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match tokio::time::timeout_at(deadline, rx_out.recv()).await {
            Ok(Some(v)) => {
                if v.get("type").and_then(|x| x.as_str()) == Some("response") && v.get("id").and_then(|x| x.as_i64()) == Some(1) {
                    if let Some(d) = v.get("data") { if let Some(sid) = d.get("sessionId").and_then(|x| x.as_str()) { if !sid.is_empty() { session_id = sid.to_string(); } } }
                    break;
                }
            }
            _ => break,
        }
    }

    // Snapshot cumulative session tokens before this prompt (delta = this run).
    let mut before = (0i64, 0i64, 0i64, 0i64, 0i64, 0.0f64);
    let _ = send_line(&mut stdin, json!({"id": 10, "type": "get_session_stats"})).await;
    let d10 = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match tokio::time::timeout_at(d10, rx_out.recv()).await {
            Ok(Some(v)) => { if v.get("type").and_then(|x| x.as_str()) == Some("response") && v.get("id").and_then(|x| x.as_i64()) == Some(10) { before = parse_stats(&v); break; } }
            _ => break,
        }
    }
    if let Some(lvl) = opts.thinking_level.as_deref().map(|x| x.trim()).filter(|x| !x.is_empty()) {
        let _ = send_line(&mut stdin, json!({"id": 3, "type": "set_thinking_level", "level": lvl})).await;
        let d3 = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            match tokio::time::timeout_at(d3, rx_out.recv()).await {
                Ok(Some(v)) => { if v.get("type").and_then(|x| x.as_str()) == Some("response") && v.get("id").and_then(|x| x.as_i64()) == Some(3) { break; } }
                _ => break,
            }
        }
    }
    let start = now_ms();
    let _ = send_line(&mut stdin, json!({"id": 2, "type": "prompt", "message": opts.prompt})).await;
    let mut text = String::new();
    let mut thought = String::new();
    struct Ptool { id: String, title: String, kind: String, status: String, input: Value, output: String, started: i64, ended: Option<i64> }
    let mut tools: Vec<Ptool> = vec![];
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut settled = false;
    let mut aborted = false;
    let mut cancelled = false;
    let mut error_msg: Option<String> = None;
    let mut stop_reason = String::from("end_turn");
    let mut disposition = String::new();
    // Inactivity timeout: every message from the pi process resets the clock, so a task
    // that is still working (tools / text / thought) is never killed for being slow.
    let idle_ms = opts.timeout_ms;
    let mut timeout_at: Option<tokio::time::Instant> = if idle_ms == 0 { None } else { Some(tokio::time::Instant::now() + Duration::from_millis(idle_ms)) };
    let mut timed_out = false;
    let mut cancel_rx = opts.cancel;
    let mut abort_sent = false;
    let mut abort_deadline: Option<tokio::time::Instant> = None;

    while !settled {
        let next = tokio::select! {
            m = rx_out.recv() => m,
            _ = async { match timeout_at { Some(d) => tokio::time::sleep_until(d).await, None => std::future::pending::<()>().await } } => {
                if !abort_sent {
                    let _ = send_line(&mut stdin, json!({"id": 900, "type": "abort"})).await;
                    abort_sent = true; cancelled = true; timed_out = true; abort_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(4));
                    continue;
                }
                break;
            }
            _ = wait_cancel(&mut cancel_rx) => {
                if !abort_sent {
                    let _ = send_line(&mut stdin, json!({"id": 901, "type": "abort"})).await;
                    abort_sent = true; cancelled = true; abort_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(4));
                }
                continue;
            }
            _ = async { match abort_deadline { Some(d) => tokio::time::sleep_until(d).await, None => std::future::pending::<()>().await } } => { break; }
        };
        let Some(v) = next else { break; };
        // Any message from pi counts as progress → reset the inactivity watchdog.
        if idle_ms > 0 && !abort_sent { timeout_at = Some(tokio::time::Instant::now() + Duration::from_millis(idle_ms)); }
        let typ = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        match typ {
            "response" => {
                if v.get("id").and_then(|x| x.as_i64()) == Some(2) {
                    if v.get("success").and_then(|x| x.as_bool()) == Some(false) {
                        error_msg = Some(v.get("error").map(|e| e.as_str().map(|s| s.to_string()).unwrap_or_else(|| e.to_string())).unwrap_or_else(|| "pi prompt failed".into()));
                    } else {
                        disposition = v.pointer("/data/disposition").and_then(|x| x.as_str()).unwrap_or("started").to_string();
                        if disposition == "handled" { stop_reason = "end_turn".into(); settled = true; }
                    }
                }
            }
            "agent_start" => {}
            "message_update" => {
                let a = v.get("assistantMessageEvent");
                if let Some(a) = a {
                    match a.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                        "text_delta" => { if let Some(d) = a.get("delta").and_then(|x| x.as_str()) { text.push_str(d); } }
                        "thinking_delta" => { if let Some(d) = a.get("delta").and_then(|x| x.as_str()) { if !d.is_empty() { thought.push_str(d); if let Some(tx) = &opts.trace_tx { let _ = tx.send(TraceEvent::Thought(d.to_string())); } } } }
                        "error" => { let m = a.get("error").and_then(|e| e.get("errorMessage").or_else(|| e.get("message")).and_then(|x| x.as_str())).or_else(|| a.get("reason").and_then(|x| x.as_str())).unwrap_or("pi stream error"); error_msg = Some(m.to_string()); }
                        _ => {}
                    }
                }
            }
            "message_end" => {
                if let Some(m) = v.get("message") {
                    if m.get("role").and_then(|x| x.as_str()) == Some("assistant") {
                        let (ft, fth) = content_parts(m);
                        if text.trim().is_empty() && !ft.trim().is_empty() { text = ft; }
                        if thought.trim().is_empty() && !fth.trim().is_empty() { thought = fth; if let Some(tx) = &opts.trace_tx { let _ = tx.send(TraceEvent::Thought(thought.clone())); } }
                        let sr = m.get("stopReason").and_then(|x| x.as_str()).unwrap_or("");
                        if sr == "error" { stop_reason = "error".into(); if error_msg.is_none() { error_msg = Some(m.get("errorMessage").and_then(|x| x.as_str()).unwrap_or("assistant turn ended with error").to_string()); } }
                        else if sr == "aborted" { stop_reason = "cancelled".into(); }
                    }
                }
            }
            "tool_execution_start" => {
                let id = v.get("toolCallId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let name = v.get("toolName").and_then(|x| x.as_str()).unwrap_or("tool").to_string();
                let args = v.get("args").cloned().unwrap_or(Value::Null);
                let idx = if let Some(i) = index.get(&id) { *i } else { tools.push(Ptool { id: id.clone(), title: name.clone(), kind: map_kind(&name).into(), status: "in_progress".into(), input: args.clone(), output: String::new(), started: now_ms(), ended: None }); let i = tools.len() - 1; index.insert(id.clone(), i); i };
                tools[idx].status = "in_progress".into(); if !args.is_null() { tools[idx].input = args.clone(); }
                if let Some(tx) = &opts.trace_tx { let _ = tx.send(TraceEvent::ToolStart { id, title: name, kind: map_kind("").into(), status: "in_progress".into(), input: args }); }
            }
            "tool_execution_update" => {
                let id = v.get("toolCallId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                if let Some(&idx) = index.get(&id) {
                    if let Some(p) = v.get("partialResult") { let out = result_text(p); if !out.is_empty() { tools[idx].output = trunc(&out, 12000); } }
                    if let Some(tx) = &opts.trace_tx { let _ = tx.send(TraceEvent::ToolUpdate { id, title: Some(tools[idx].title.clone()), kind: None, status: "in_progress".into(), input: None, output: tools[idx].output.clone() }); }
                }
            }
            "tool_execution_end" => {
                let id = v.get("toolCallId").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
                let out = v.get("result").map(result_text).unwrap_or_default();
                if let Some(&idx) = index.get(&id) {
                    tools[idx].status = if is_err { "failed".into() } else { "completed".into() };
                    if !out.is_empty() { tools[idx].output = trunc(&out, 12000); }
                    tools[idx].ended = Some(now_ms());
                    if let Some(tx) = &opts.trace_tx { let _ = tx.send(TraceEvent::ToolUpdate { id, title: Some(tools[idx].title.clone()), kind: None, status: tools[idx].status.clone(), input: None, output: tools[idx].output.clone() }); }
                }
            }
            "agent_settled" => {
                aborted = v.get("aborted").and_then(|x| x.as_bool()).unwrap_or(false);
                settled = true;
                if aborted { stop_reason = "cancelled".into(); }
            }
            _ => {}
        }
    }
    // Best-effort stats for usage.
    let mut usage_used: i64 = 0; let mut usage_size: i64 = 0;
    let mut after = (0i64, 0i64, 0i64, 0i64, 0i64, 0.0f64);
    if !abort_sent && settled && stop_reason != "error" {
        let _ = send_line(&mut stdin, json!({"id": 3, "type": "get_session_stats"})).await;
        let d = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match tokio::time::timeout_at(d, rx_out.recv()).await {
                Ok(Some(v)) => {
                    if v.get("type").and_then(|x| x.as_str()) == Some("response") && v.get("id").and_then(|x| x.as_i64()) == Some(3) {
                        after = parse_stats(&v);
                        if let Some(cu) = v.pointer("/data/contextUsage") { usage_used = cu.get("tokens").and_then(|x| x.as_i64()).unwrap_or(0); usage_size = cu.get("contextWindow").and_then(|x| x.as_i64()).unwrap_or(0); }
                        else if let Some(cu) = v.pointer("/data/session/contextUsage") { usage_used = cu.get("tokens").and_then(|x| x.as_i64()).unwrap_or(0); usage_size = cu.get("contextWindow").and_then(|x| x.as_i64()).unwrap_or(0); }
                        break;
                    }
                }
                _ => break,
            }
        }
    }
    let _ = stdin.shutdown().await;
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_millis(1200), child.wait()).await;
    let _ = child.start_kill();
    let duration_ms = now_ms() - start;
    if timed_out {
        return Err(format!("任务长时间无进展（{}s 内没有任何输出或工具调用），已中止", idle_ms / 1000));
    }
    if let Some(e) = &error_msg {
        if stop_reason == "error" || error_msg.is_some() && text.is_empty() && !cancelled {
            return Err(format!("pi 运行失败：{}", e));
        }
    }
    let finite_tools: Vec<ToolInfo> = tools.iter().map(|t| ToolInfo { id: t.id.clone(), title: t.title.clone(), kind: t.kind.clone(), status: t.status.clone(), input: if t.input.is_null() { String::new() } else { trunc(&t.input.to_string(), 6000) }, output: t.output.clone(), duration_ms: t.ended.map(|e| e - t.started) }).collect();
    let delta = |a: i64, b: i64| if a >= b { a - b } else { a };
    Ok(PiResult { text, thought, stop_reason: if cancelled { "cancelled".into() } else { stop_reason }, usage_used, usage_size,
        input_tokens: delta(after.0, before.0), output_tokens: delta(after.1, before.1), cached_tokens: delta(after.2, before.2), thought_tokens: 0,
        total_tokens: delta(after.3, before.3), cost_usd: (after.5 - before.5).max(0.0), tools: finite_tools, duration_ms, session_id: Some(session_id), cancelled: cancelled || aborted })
}

async fn wait_cancel(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() { return; }
    loop { if cancel.changed().await.is_err() { return; } if *cancel.borrow() { return; } }
}

/// List selectable thinking/reasoning levels from the pi RPC (`get_available_thinking_levels`).
pub async fn available_thinking_levels(session_dir: &str) -> Result<Vec<String>, String> {
    let _ = std::fs::create_dir_all(session_dir);
    let sid = format!("puck-levels-{}", now_ms());
    let mut cmd = tokio::process::Command::new("pi");
    cmd.args(["--mode", "rpc", "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-context-files", "--no-mcp", "--offline", "--no-approve", "--session-dir", session_dir, "--session-id", &sid])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("spawn pi failed: {}", e))?;
    let mut stdin = child.stdin.take().ok_or("pi stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("pi stdout unavailable")?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move { let mut lines = BufReader::new(stdout).lines(); while let Ok(Some(line)) = lines.next_line().await { if let Ok(v) = serde_json::from_str::<Value>(line.trim()) { if tx.send(v).is_err() { break; } } } });
    let _ = stdin.write_all(format!("{}\n", json!({"id": 1, "type": "get_available_thinking_levels"})).as_bytes()).await;
    let _ = stdin.flush().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut result: Result<Vec<String>, String> = Err("pi 思考强度列表超时".into());
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(v)) => {
                if v.get("type").and_then(|x| x.as_str()) == Some("response") && v.get("command").and_then(|x| x.as_str()) == Some("get_available_thinking_levels") {
                    let mut out = vec![];
                    if let Some(arr) = v.pointer("/data/levels").and_then(|x| x.as_array()) { for l in arr { if let Some(s) = l.as_str() { out.push(s.to_string()); } } }
                    result = Ok(out); break;
                }
            }
            _ => break,
        }
    }
    let _ = child.kill().await;
    result
}

/// List selectable models from the pi RPC (`get_available_models`).
pub async fn available_models(session_dir: &str) -> Result<Vec<Value>, String> {
    let _ = std::fs::create_dir_all(session_dir);
    let sid = format!("puck-models-{}", now_ms());
    let mut cmd = tokio::process::Command::new("pi");
    cmd.args(["--mode", "rpc", "--no-extensions", "--no-skills", "--no-prompt-templates", "--no-context-files", "--no-mcp", "--offline", "--no-approve", "--session-dir", session_dir, "--session-id", &sid])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("spawn pi failed: {}", e))?;
    let mut stdin = child.stdin.take().ok_or("pi stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("pi stdout unavailable")?;
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) { if tx.send(v).is_err() { break; } }
        }
    });
    let _ = stdin.write_all(format!("{}\n", json!({"id": 1, "type": "get_available_models"})).as_bytes()).await;
    let _ = stdin.flush().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut result: Result<Vec<Value>, String> = Err("pi 模型列表超时".into());
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(v)) => {
                if v.get("type").and_then(|x| x.as_str()) == Some("response") && v.get("command").and_then(|x| x.as_str()) == Some("get_available_models") {
                    if v.get("success").and_then(|x| x.as_bool()).unwrap_or(false) {
                        let mut out = vec![];
                        if let Some(arr) = v.pointer("/data/models").and_then(|x| x.as_array()) {
                            for m in arr {
                                let prov = m.get("provider").and_then(|x| x.as_str()).unwrap_or("");
                                let id = m.get("id").and_then(|x| x.as_str()).unwrap_or("");
                                if id.is_empty() { continue; }
                                out.push(json!({"value": format!("{}/{}", prov, id), "label": m.get("name").and_then(|x| x.as_str()).unwrap_or(id), "id": id, "provider": prov, "group": prov, "reasoning": m.get("reasoning").and_then(|x| x.as_bool()).unwrap_or(false), "contextWindow": m.get("contextWindow"), "cost": m.get("cost").cloned().unwrap_or(Value::Null)}));
                            }
                        }
                        result = Ok(out);
                    } else { result = Err(format!("pi get_available_models 失败: {}", v)); }
                    break;
                }
            }
            _ => break,
        }
    }
    let _ = child.kill().await;
    result
}
