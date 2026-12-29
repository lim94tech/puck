use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, watch};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TraceEvent {
    Thought(String),
    ToolStart { id: String, title: String, kind: String, status: String, input: Value },
    ToolUpdate { id: String, title: Option<String>, kind: Option<String>, status: String, input: Option<Value>, output: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolInfo {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub input: String,
    pub output: String,
    pub duration_ms: Option<i64>,
}

impl ToolInfo {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "title": self.title, "kind": self.kind, "status": self.status, "input": self.input, "output": self.output, "durationMs": self.duration_ms})
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentResult {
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
    pub external_session_id: Option<String>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default)]
struct Usage { used: i64, size: i64, input: i64, output: i64, cached: i64, thought: i64, total: i64, cost: f64 }

#[derive(Default)]
struct ToolState {
    title: String,
    kind: String,
    status: String,
    input: Value,
    output: String,
    started_at: i64,
    ended_at: Option<i64>,
}

fn now_ms() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(text_of).filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n"),
        Value::Object(o) => {
            let typ = o.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if typ == "text" || typ == "thinking" { return o.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(); }
            if typ == "content" { return o.get("content").map(text_of).unwrap_or_default(); }
            String::new()
        }
        _ => String::new(),
    }
}

fn tool_output_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            let mut parts = vec![];
            for item in a {
                let typ = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match typ {
                    "content" => parts.push(item.get("content").map(text_of).unwrap_or_default()),
                    "text" => parts.push(item.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string()),
                    "diff" => parts.push(format!("--- diff {} ---\n{}\n→\n{}", item.get("path").and_then(|v| v.as_str()).unwrap_or(""), item.get("oldText").and_then(|v| v.as_str()).unwrap_or(""), item.get("newText").and_then(|v| v.as_str()).unwrap_or(""))),
                    "terminal" => parts.push(format!("[terminal {}]", item.get("terminalId").and_then(|v| v.as_str()).unwrap_or(""))),
                    "image" => parts.push("[image]".into()),
                    _ => { if let Some(c) = item.get("content") { parts.push(text_of(c)); } }
                }
            }
            parts.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n").trim().to_string()
        }
        Value::Object(o) => text_of(&Value::Object(o.clone())),
        _ => String::new(),
    }
}

fn truncate(s: &str, n: usize) -> String { if s.chars().count() > n { s.chars().take(n).collect::<String>() + "…" } else { s.to_string() } }

struct Shared {
    stdin: AsyncMutex<ChildStdin>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next_id: AtomicU64,
    session_id: AsyncMutex<Option<String>>,
    trace_tx: Option<mpsc::UnboundedSender<TraceEvent>>,
    tools: Mutex<HashMap<String, ToolState>>,
    tool_order: Mutex<Vec<String>>,
    usage: Mutex<Usage>,
    thought: Mutex<String>,
    text: Mutex<String>,
    exited: AtomicBool,
    /// Last time this ACP process produced any message on stdout/stderr. Used by the
    /// inactivity watchdog: an agent that keeps making progress is NEVER killed,
    /// regardless of how long the total run takes.
    last_activity_ms: AtomicU64,
    stderr_tail: Mutex<String>,
    permission_log: Mutex<Vec<String>>,
}

impl Shared {
    fn touch(&self) { self.last_activity_ms.store(now_ms().max(0) as u64, Ordering::SeqCst); }
    fn idle_ms(&self) -> u64 {
        let now = now_ms().max(0) as u64;
        now.saturating_sub(self.last_activity_ms.load(Ordering::SeqCst))
    }

    async fn write(&self, v: &Value) -> bool {
        let mut stdin = self.stdin.lock().await;
        let line = format!("{}\n", v);
        if stdin.write_all(line.as_bytes()).await.is_err() { return false; }
        let _ = stdin.flush().await;
        true
    }
    async fn notify(&self, method: &str, params: Value) {
        let _ = self.write(&json!({"jsonrpc":"2.0","method":method,"params":params})).await;
    }
    async fn request(&self, method: &str, params: Value, timeout_ms: u64) -> Result<Value, String> {
        if self.exited.load(Ordering::SeqCst) { return Err("ACP process is not running".into()); }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        { self.pending.lock().unwrap().insert(id, tx); }
        if !self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await {
            return Err("ACP process is not running".into());
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Err("ACP request channel closed".into()),
            Err(_) => { self.pending.lock().unwrap().remove(&id); Err(format!("ACP request timeout: {}", method)) }
        }
    }

    /// `session/prompt` with an **inactivity** timeout instead of a wall-clock one.
    /// Every stdout/stderr message from the agent resets the clock (`spawn_reader` calls
    /// `touch()`), so a long-running agent that keeps calling tools / emitting thought
    /// or text is never killed; only a genuinely silent/hung process is stopped after
    /// `timeout_ms` of no activity. `timeout_ms == 0` disables the watchdog.
    async fn request_idle(&self, method: &str, params: Value, timeout_ms: u64) -> Result<Value, String> {
        if self.exited.load(Ordering::SeqCst) { return Err("ACP process is not running".into()); }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        { self.pending.lock().unwrap().insert(id, tx); }
        self.touch();
        if !self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await {
            self.pending.lock().unwrap().remove(&id);
            return Err("ACP process is not running".into());
        }
        tokio::pin!(rx);
        loop {
            if timeout_ms == 0 {
                return match (&mut rx).await {
                    Ok(Ok(v)) => Ok(v),
                    Ok(Err(e)) => Err(e),
                    Err(_) => Err("ACP request channel closed".into()),
                };
            }
            let idle = self.idle_ms();
            if idle >= timeout_ms {
                self.pending.lock().unwrap().remove(&id);
                return Err(format!("任务长时间无进展（{}s 内没有任何输出或工具调用），已中止", timeout_ms / 1000));
            }
            match tokio::time::timeout(Duration::from_millis(timeout_ms - idle), &mut rx).await {
                Ok(Ok(Ok(v))) => return Ok(v),
                Ok(Ok(Err(e))) => return Err(e),
                Ok(Err(_)) => return Err("ACP request channel closed".into()),
                // Timer elapsed: loop and re-check the idle clock (activity may have
                // reset it while we were waiting).
                Err(_) => continue,
            }
        }
    }
    async fn respond(&self, id: &Value, result: Value) {
        let _ = self.write(&json!({"jsonrpc":"2.0","id":id,"result":result})).await;
    }
    async fn respond_error(&self, id: &Value, code: i64, message: &str) {
        let _ = self.write(&json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).await;
    }
}

fn handle_update(shared: &Arc<Shared>, u: &Value) {
    let kind = u.get("sessionUpdate").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "agent_message_chunk" => {
            let t = u.get("content").map(text_of).unwrap_or_default();
            if !t.is_empty() { shared.text.lock().unwrap().push_str(&t); }
        }
        "agent_thought_chunk" => {
            let t = u.get("content").map(text_of).unwrap_or_default();
            if !t.is_empty() {
                shared.thought.lock().unwrap().push_str(&t);
                if let Some(tx) = &shared.trace_tx { let _ = tx.send(TraceEvent::Thought(t)); }
            }
        }
        "usage_update" => {
            if std::env::var("PUCK_DEBUG_USAGE").ok().as_deref() == Some("1") { eprintln!("[usage_update raw] {}", u); }
            let mut g = shared.usage.lock().unwrap();
            if let Some(v) = u.get("used").and_then(|v| v.as_i64()) { g.used = v; }
            if let Some(v) = u.get("size").and_then(|v| v.as_i64()) { if v > 0 { g.size = v; } }
            if let Some(v) = u.get("inputTokens").and_then(|v| v.as_i64()) { g.input = v; }
            if let Some(v) = u.get("outputTokens").and_then(|v| v.as_i64()) { g.output = v; }
            if let Some(v) = u.get("cachedReadTokens").and_then(|v| v.as_i64()) { g.cached = v + u.get("cacheWriteTokens").and_then(|v| v.as_i64()).unwrap_or(0); }
            else if let Some(v) = u.get("cachedTokens").and_then(|v| v.as_i64()) { g.cached = v; }
            if let Some(v) = u.get("thoughtTokens").and_then(|v| v.as_i64()) { g.thought = v; }
            if let Some(v) = u.get("totalTokens").and_then(|v| v.as_i64()) { g.total = v; }
            if let Some(v) = u.get("cost") { if let Some(n) = v.as_f64() { g.cost = n; } else if let Some(n) = v.get("amount").and_then(|x| x.as_f64()) { g.cost = n; } }
        }
        "tool_call" => {
            let id = u.get("toolCallId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let title = u.get("title").and_then(|v| v.as_str()).unwrap_or("tool").to_string();
            let kind = u.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let status = u.get("status").and_then(|v| v.as_str()).unwrap_or("pending").to_string();
            let input = u.get("rawInput").cloned().unwrap_or(Value::Null);
            {
                let mut tools = shared.tools.lock().unwrap();
                if !tools.contains_key(&id) { shared.tool_order.lock().unwrap().push(id.clone()); }
                tools.insert(id.clone(), ToolState { title: title.clone(), kind: kind.clone(), status: status.clone(), input: input.clone(), output: String::new(), started_at: now_ms(), ended_at: None });
            }
            if let Some(tx) = &shared.trace_tx { let _ = tx.send(TraceEvent::ToolStart { id, title, kind, status, input }); }
        }
        "tool_call_update" => {
            let id = u.get("toolCallId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut title_out: Option<String> = None;
            let mut kind_out: Option<String> = None;
            let mut status_out = "updated".to_string();
            let mut input_out: Option<Value> = None;
            let mut output_out = String::new();
            {
                let mut tools = shared.tools.lock().unwrap();
                let st = tools.entry(id.clone()).or_insert_with(|| { shared.tool_order.lock().unwrap().push(id.clone()); ToolState::default() });
                if let Some(t) = u.get("title").and_then(|v| v.as_str()) { st.title = t.to_string(); title_out = Some(t.to_string()); }
                if let Some(k) = u.get("kind").and_then(|v| v.as_str()) { st.kind = k.to_string(); kind_out = Some(k.to_string()); }
                if let Some(s) = u.get("status").and_then(|v| v.as_str()) { st.status = s.to_string(); status_out = s.to_string(); }
                if let Some(inp) = u.get("rawInput") { st.input = inp.clone(); input_out = Some(inp.clone()); }
                let out = u.get("content").map(tool_output_text).unwrap_or_default();
                if !out.is_empty() { st.output = truncate(&out, 14000); }
                output_out = st.output.clone();
                if ["completed", "failed", "cancelled"].contains(&status_out.as_str()) { st.ended_at = Some(now_ms()); }
                title_out = title_out.or_else(|| if st.title.is_empty() { None } else { Some(st.title.clone()) });
                kind_out = kind_out.or_else(|| if st.kind.is_empty() { None } else { Some(st.kind.clone()) });
            }
            if let Some(tx) = &shared.trace_tx {
                let _ = tx.send(TraceEvent::ToolUpdate { id, title: title_out, kind: kind_out, status: status_out, input: input_out, output: output_out });
            }
        }
        _ => {}
    }
}

async fn handle_agent_request(shared: &Arc<Shared>, msg: &Value) {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    if method == "session/request_permission" {
        let opts = msg.pointer("/params/options").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let pick = opts.iter().find(|o| o.get("optionId").and_then(|v| v.as_str()).map(|x| x.to_lowercase().contains("allow")).unwrap_or(false))
            .or_else(|| opts.iter().find(|o| o.get("kind").and_then(|v| v.as_str()).map(|x| x.contains("allow")).unwrap_or(false)))
            .or_else(|| opts.first());
        let option_id = pick.and_then(|o| o.get("optionId").and_then(|v| v.as_str())).unwrap_or("");
        shared.permission_log.lock().unwrap().push(format!("auto-allow {}", option_id));
        let result = if option_id.is_empty() { json!({"outcome":{"outcome":"cancelled"}}) } else { json!({"outcome":{"outcome":"selected","optionId":option_id}}) };
        shared.respond(&id, result).await;
    } else {
        shared.respond_error(&id, -32601, &format!("Method not supported by Puck ACP client: {}", method)).await;
    }
}

pub struct AcpSession {
    child: Child,
    shared: Arc<Shared>,
    pub session_id: String,
    pub resumed: bool,
    pub config_options: Value,
}

fn spawn_reader(shared: Arc<Shared>, stdout: tokio::process::ChildStdout) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    shared.touch();
                    let line = line.trim();
                    if line.is_empty() { continue; }
                    let Ok(msg) = serde_json::from_str::<Value>(line) else { continue; };
                    let has_id = msg.get("id").is_some();
                    let method = msg.get("method").and_then(|v| v.as_str());
                    if has_id && method.is_none() {
                        let id = msg.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                        let tx = shared.pending.lock().unwrap().remove(&id);
                        if let Some(tx) = tx {
                            if let Some(err) = msg.get("error") {
                                let _ = tx.send(Err(format!("{} (code={})", err.get("message").and_then(|v| v.as_str()).unwrap_or("ACP error"), err.get("code").and_then(|v| v.as_i64()).unwrap_or(-1))));
                            } else { let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null))); }
                        }
                    } else if has_id && method.is_some() {
                        handle_agent_request(&shared, &msg).await;
                    } else if method == Some("session/update") {
                        if let Some(u) = msg.pointer("/params/update") { handle_update(&shared, u); }
                    }
                }
                _ => break,
            }
        }
        shared.exited.store(true, Ordering::SeqCst);
        let mut pending = shared.pending.lock().unwrap();
        for (_, tx) in pending.drain() { let _ = tx.send(Err("ACP process exited".into())); }
    });
}

pub struct AcpOptions {
    pub cwd: String,
    pub session_id: Option<String>,
    pub mcp_servers: Vec<Value>,
    pub env: Vec<(String, String)>,
    pub command: String,
    pub args: Vec<String>,
    pub trace_tx: Option<mpsc::UnboundedSender<TraceEvent>>,
}

pub async fn open(opts: AcpOptions) -> Result<AcpSession, String> {
    let mut cmd = Command::new(&opts.command);
    cmd.args(&opts.args).current_dir(&opts.cwd);
    for (k, v) in &opts.env { cmd.env(k, v); }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    // Put each agent CLI in its own process group: on Runtime shutdown the whole tree
    // (CLI + any helper children) can be killed, instead of orphaning a still-working agent
    // that would keep writing into the task workspace after its run was marked interrupted.
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("spawn {} failed: {}", opts.command, e))?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let stderr = child.stderr.take();
    let shared = Arc::new(Shared {
        stdin: AsyncMutex::new(stdin), pending: Mutex::new(HashMap::new()), next_id: AtomicU64::new(0),
        session_id: AsyncMutex::new(None), trace_tx: opts.trace_tx.clone(), tools: Mutex::new(HashMap::new()),
        tool_order: Mutex::new(vec![]), usage: Mutex::new(Usage::default()), thought: Mutex::new(String::new()), text: Mutex::new(String::new()),
        exited: AtomicBool::new(false), last_activity_ms: AtomicU64::new(now_ms().max(0) as u64), stderr_tail: Mutex::new(String::new()), permission_log: Mutex::new(vec![]),
    });
    spawn_reader(shared.clone(), stdout);
    if let Some(mut se) = stderr {
        let sh = shared.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match tokio::io::AsyncReadExt::read(&mut se, &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => { sh.touch(); let s = String::from_utf8_lossy(&buf[..n]).to_string(); let mut t = sh.stderr_tail.lock().unwrap(); let keep: String = t.chars().rev().take(4000).collect::<String>().chars().rev().collect(); *t = format!("{}{}", keep, s); }
                }
            }
        });
    }
    // initialize
    shared.request("initialize", json!({"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}}), 30000).await?;
    // resume or new
    let mut session_id = String::new();
    let mut resumed = false;
    let mut config_options = Value::Null;
    if let Some(sid) = opts.session_id.clone() {
        match shared.request("session/resume", json!({"sessionId": sid, "cwd": opts.cwd, "mcpServers": opts.mcp_servers}), 30000).await {
            Ok(res) => { session_id = sid; resumed = true; config_options = res.get("configOptions").cloned().unwrap_or(Value::Null); }
            Err(_) => {
                let res = shared.request("session/new", json!({"cwd": opts.cwd, "mcpServers": opts.mcp_servers}), 30000).await?;
                session_id = res.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                config_options = res.get("configOptions").cloned().unwrap_or(Value::Null);
            }
        }
    } else {
        let res = shared.request("session/new", json!({"cwd": opts.cwd, "mcpServers": opts.mcp_servers}), 30000).await?;
        session_id = res.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        config_options = res.get("configOptions").cloned().unwrap_or(Value::Null);
    }
    if session_id.is_empty() { return Err("ACP session/new returned no sessionId".into()); }
    *shared.session_id.lock().await = Some(session_id.clone());
    Ok(AcpSession { child, shared, session_id, resumed, config_options })
}

impl AcpSession {
    pub async fn prompt(&mut self, text: &str, timeout_ms: u64, mut cancel: watch::Receiver<bool>) -> Result<AgentResult, String> {
        // reset accumulators
        { self.shared.text.lock().unwrap().clear(); self.shared.thought.lock().unwrap().clear(); self.shared.tools.lock().unwrap().clear(); self.shared.tool_order.lock().unwrap().clear(); *self.shared.usage.lock().unwrap() = Usage::default(); }
        let start = now_ms();
        let params = json!({"sessionId": self.session_id, "prompt": [{"type":"text","text":text}]});
        // Inactivity timeout, not wall-clock: every stdout/stderr message from the agent
        // resets the clock. A task that is still doing work is never killed for being slow.
        let fut = self.shared.request_idle("session/prompt", params, timeout_ms);
        tokio::pin!(fut);
        let mut cancelled = false;
        let result: Result<Value, String> = tokio::select! {
            r = &mut fut => r,
            _ = wait_cancel(&mut cancel) => {
                cancelled = true;
                self.shared.notify("session/cancel", json!({"sessionId": self.session_id})).await;
                self.shared.notify("$/cancel_request", json!({"sessionId": self.session_id})).await;
                match tokio::time::timeout(Duration::from_millis(4000), &mut fut).await {
                    Ok(r) => r,
                    Err(_) => Ok(json!({"stopReason":"cancelled"})),
                }
            }
        };
        if result.is_err() && !cancelled {
            // Watchdog fired (or the stream broke): ask the agent CLI to stop too so it
            // does not keep working after the run has been marked failed.
            let _ = self.shared.notify("session/cancel", json!({"sessionId": self.session_id})).await;
            let _ = self.shared.notify("$/cancel_request", json!({"sessionId": self.session_id})).await;
        }
        let res = result?;
        let stop_reason = res.get("stopReason").and_then(|v| v.as_str()).unwrap_or(if cancelled { "cancelled" } else { "end_turn" }).to_string();
        let duration_ms = now_ms() - start;
        let usage = self.shared.usage.lock().unwrap().clone();
        let (used, size) = (usage.used, usage.size);
        let output = self.shared.text.lock().unwrap().clone();
        let thought = self.shared.thought.lock().unwrap().clone();
        let mut tools: Vec<ToolInfo> = vec![];
        {
            let order = self.shared.tool_order.lock().unwrap().clone();
            let map = self.shared.tools.lock().unwrap();
            for id in order {
                if let Some(t) = map.get(&id) {
                    let input = if t.input.is_null() { String::new() } else if let Some(s) = t.input.as_str() { s.to_string() } else { truncate(&t.input.to_string(), 6000) };
                    tools.push(ToolInfo { id: id.clone(), title: t.title.clone(), kind: t.kind.clone(), status: if t.status.is_empty() { "completed".into() } else { t.status.clone() }, input, output: t.output.clone(), duration_ms: t.ended_at.map(|e| e - t.started_at) });
                }
            }
        }
        Ok(AgentResult { text: output, thought, stop_reason: if cancelled { "cancelled".into() } else { stop_reason }, usage_used: used, usage_size: size, input_tokens: usage.input, output_tokens: usage.output, cached_tokens: usage.cached, thought_tokens: usage.thought, total_tokens: usage.total, cost_usd: usage.cost, tools, duration_ms, external_session_id: Some(self.session_id.clone()), cancelled })
    }

    pub async fn cancel(&self) {
        let _ = self.shared.notify("session/cancel", json!({"sessionId": self.session_id})).await;
    }

    /// Set an ACP session config option (e.g. model) and refresh cached configOptions.
    pub async fn set_config_option(&mut self, config_id: &str, value: &str) -> Result<Value, String> {
        let res = self.shared.request("session/set_config_option", json!({"sessionId": self.session_id, "configId": config_id, "value": value}), 15000).await?;
        if let Some(co) = res.get("configOptions") { self.config_options = co.clone(); }
        Ok(self.config_options.clone())
    }

    pub async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_millis(1500), self.shared.request("session/close", json!({"sessionId": self.session_id}), 3000)).await;
        drop(self.shared.stdin.lock().await);
        let _ = tokio::time::timeout(Duration::from_millis(1200), self.child.wait()).await;
        let _ = self.child.start_kill();
    }

    /// OS pid of the agent CLI process (process group id too, see `process_group(0)` above).
    pub fn child_pid(&self) -> Option<u32> { self.child.id() }
}

async fn wait_cancel(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() { return; }
    loop {
        if cancel.changed().await.is_err() { return; }
        if *cancel.borrow() { return; }
    }
}

#[cfg(test)]
mod idle_timeout_tests {
    use super::*;

    // Minimal ACP JSON-RPC fake. In active mode it streams a `tool_call` update every
    // 120ms for ~1.4s (total >> the timeout passed by the test); in silent mode it says
    // nothing and just sleeps. Python is only used as a tiny test double.
    const FAKE_ACP: &str = r#"
import sys, json, time, os
def send(o):
    sys.stdout.write(json.dumps(o, ensure_ascii=False) + "\n")
    sys.stdout.flush()
active = os.environ.get("FAKE_ACP_ACTIVE") == "1"
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1}})
    elif method in ("session/new", "session/resume"):
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "fake-session"}})
    elif method == "session/prompt":
        if active:
            for i in range(12):
                time.sleep(0.12)
                send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "fake-session", "update": {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "progress", "kind": "other", "status": "pending"}}})
        else:
            time.sleep(30)
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    else:
        if mid is not None:
            send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#;

    fn fake_opts(active: bool) -> AcpOptions {
        AcpOptions {
            cwd: std::env::temp_dir().to_string_lossy().to_string(),
            session_id: None,
            mcp_servers: vec![],
            env: vec![("FAKE_ACP_ACTIVE".to_string(), if active { "1".to_string() } else { "0".to_string() })],
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), FAKE_ACP.to_string()],
            trace_tx: None,
        }
    }

    #[tokio::test]
    async fn active_long_running_agent_is_not_killed_by_timeout() {
        let mut sess = open(fake_opts(true)).await.expect("fake acp open");
        let (_tx, rx) = watch::channel(false);
        let started = std::time::Instant::now();
        // Timeout is 500ms but the fake streams progress for ~1.4s → must NOT be killed.
        let res = sess.prompt("hi", 500, rx).await;
        let elapsed = started.elapsed();
        assert!(res.is_ok(), "active agent must not be killed: {:?}", res.err());
        assert!(elapsed.as_millis() >= 1000, "fake should run past the 500ms wall-clock threshold, elapsed={:?}", elapsed);
        sess.close().await;
    }

    #[tokio::test]
    async fn silent_agent_is_stopped_after_idle_timeout() {
        let mut sess = open(fake_opts(false)).await.expect("fake acp open");
        let (_tx, rx) = watch::channel(false);
        let started = std::time::Instant::now();
        let res = sess.prompt("hi", 400, rx).await;
        let elapsed = started.elapsed();
        let err = res.expect_err("a silent agent should hit the inactivity timeout");
        assert!(err.contains("长时间无进展"), "unexpected error: {}", err);
        assert!(elapsed.as_millis() >= 300, "should wait for the idle window, elapsed={:?}", elapsed);
        assert!(elapsed.as_millis() < 4000, "should not wait for the fake's 30s sleep, elapsed={:?}", elapsed);
        drop(sess);
    }
}
