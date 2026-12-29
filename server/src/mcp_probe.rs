//! Connectivity + DSH-ACP-compatibility probe for MCP servers.
//!
//! DSH ACP (0.2.2-rc.1) mounts every enabled MCP server with
//! `failOnStartupError: true`. Its MCP SDK first sends a `server/discover`
//! protocol-negotiation probe and only then falls back to the legacy
//! `initialize` handshake. An unreachable server, or one that answers the
//! probe with HTTP 5xx, aborts the whole `session/new` with JSON-RPC
//! `-32603 Internal error`, and Puck only surfaces the top-level message.
//!
//! This module mirrors that handshake so the capabilities page can show, per
//! server, exactly which step fails and whether DSH ACP will be able to mount
//! it. It never persists anything and does not modify the server config.

use serde_json::{json, Value};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const STDIO_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TOOL_PAGES: usize = 12;
const MAX_PREVIEW_TOOLS: usize = 8;

fn epoch_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn snippet(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
    let clean = clean.trim();
    if clean.chars().count() <= max { clean.to_string() } else { format!("{}…", clean.chars().take(max).collect::<String>()) }
}

fn push_check(checks: &mut Vec<Value>, id: &str, label: &str, status: &str, detail: &str) {
    checks.push(json!({"id": id, "label": label, "status": status, "detail": detail}));
}

#[derive(Clone, Debug, Default)]
pub struct ProbeConfig {
    pub name: String,
    pub transport: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl ProbeConfig {
    /// Build a probe config from the resolved `{name, transport, url, headers, command, args, env}` value.
    pub fn from_value(v: &Value) -> Self {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let transport = { let t = s("transport"); if t == "stdio" { t } else { "http".into() } };
        let mut headers: Vec<(String, String)> = vec![];
        match v.get("headers") {
            Some(Value::Object(m)) => { for (k, x) in m { if let Some(sv) = x.as_str() { headers.push((k.clone(), sv.to_string())); } } }
            Some(Value::Array(a)) => { for h in a { if let (Some(k), Some(sv)) = (h.get("name").and_then(|x| x.as_str()), h.get("value").and_then(|x| x.as_str())) { headers.push((k.to_string(), sv.to_string())); } } }
            _ => {}
        }
        let mut env: Vec<(String, String)> = vec![];
        if let Some(Value::Object(m)) = v.get("env") { for (k, x) in m { if let Some(sv) = x.as_str() { env.push((k.clone(), sv.to_string())); } } }
        let args: Vec<String> = match v.get("args") {
            Some(Value::Array(a)) => a.iter().map(|x| x.as_str().unwrap_or("").to_string()).filter(|x| !x.is_empty()).collect(),
            Some(Value::String(t)) => t.split_whitespace().map(|x| x.to_string()).collect(),
            _ => vec![],
        };
        ProbeConfig { name: s("name"), transport, url: s("url"), headers, command: s("command"), args, env }
    }
}

struct ProbeState {
    ok: bool,
    dsh_compatible: bool,
    protocol_version: Option<String>,
    server_info: Value,
    tool_count: usize,
    tool_names: Vec<String>,
    tools_truncated: bool,
    checks: Vec<Value>,
    error: Option<String>,
    hint: Option<String>,
}

impl ProbeState {
    fn new() -> Self {
        ProbeState { ok: false, dsh_compatible: false, protocol_version: None, server_info: Value::Null, tool_count: 0, tool_names: vec![], tools_truncated: false, checks: vec![], error: None, hint: None }
    }
    fn check(&mut self, id: &str, label: &str, status: &str, detail: &str) { push_check(&mut self.checks, id, label, status, detail); }
    fn fail(&mut self, error: impl Into<String>, hint: Option<&str>) {
        self.ok = false;
        let e = error.into();
        if self.error.is_none() { self.error = Some(e); }
        if let Some(h) = hint { if self.hint.is_none() { self.hint = Some(h.to_string()); } }
    }
    fn finish(self, cfg: &ProbeConfig, started: Instant) -> Value {
        let verdict = if !self.ok { "fail" } else if !self.dsh_compatible { "dsh_incompatible" } else { "pass" };
        json!({
            "ok": self.ok,
            "verdict": verdict,
            "dshCompatible": self.dsh_compatible,
            "name": cfg.name,
            "transport": cfg.transport,
            "latencyMs": started.elapsed().as_millis() as u64,
            "protocolVersion": self.protocol_version,
            "serverInfo": self.server_info,
            "toolCount": self.tool_count,
            "toolNames": self.tool_names,
            "toolsTruncated": self.tools_truncated,
            "checks": self.checks,
            "error": self.error,
            "hint": self.hint,
            "testedAt": epoch_ms(),
        })
    }
}

/// Probe a configured MCP server: `server/discover` → `initialize` → `tools/list`.
pub async fn probe(cfg: &ProbeConfig) -> Value {
    let started = Instant::now();
    let mut state = ProbeState::new();
    if cfg.transport == "stdio" { probe_stdio(cfg, &mut state).await; } else { probe_http(cfg, &mut state).await; }
    state.finish(cfg, started)
}

/// Extract JSON-RPC messages from a plain JSON body or an SSE (`text/event-stream`) body.
fn extract_messages(text: &str) -> Vec<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() { return vec![]; }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if let Some(arr) = v.as_array() { return arr.clone(); }
        return vec![v];
    }
    let mut out = vec![];
    for line in text.lines() {
        let l = line.trim();
        if let Some(data) = l.strip_prefix("data:") {
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" { continue; }
            if let Ok(v) = serde_json::from_str::<Value>(data) { out.push(v); }
        }
    }
    out
}

fn find_response(msgs: &[Value], id: i64) -> Option<Value> {
    msgs.iter().find(|m| m.get("id").and_then(|x| x.as_i64()) == Some(id)).cloned()
}

fn rpc_error_text(resp: &Value) -> Option<String> {
    let err = resp.get("error")?;
    let code = err.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
    let msg = err.get("message").and_then(|v| v.as_str()).unwrap_or("未知错误");
    Some(format!("{}（code {}）", snippet(msg, 200), code))
}

fn base_headers(cfg: &ProbeConfig) -> reqwest::header::HeaderMap {
    let mut hm = reqwest::header::HeaderMap::new();
    for (k, v) in &cfg.headers {
        if let (Ok(name), Ok(val)) = (reqwest::header::HeaderName::from_bytes(k.trim().as_bytes()), reqwest::header::HeaderValue::from_str(v)) {
            hm.insert(name, val);
        }
    }
    hm.insert(reqwest::header::CONTENT_TYPE, reqwest::header::HeaderValue::from_static("application/json"));
    hm.insert(reqwest::header::ACCEPT, reqwest::header::HeaderValue::from_static("application/json, text/event-stream"));
    hm
}

fn http_error_text(e: &reqwest::Error) -> String {
    if e.is_timeout() { "请求超时（连接或响应超时）".into() }
    else if e.is_connect() { format!("无法连接：{}", snippet(&e.to_string(), 200)) }
    else { format!("请求失败：{}", snippet(&e.to_string(), 240)) }
}

async fn http_post(client: &reqwest::Client, url: &str, headers: &reqwest::header::HeaderMap, payload: &Value) -> Result<(u16, reqwest::header::HeaderMap, String), String> {
    let resp = client.post(url).headers(headers.clone()).json(payload).send().await.map_err(|e| http_error_text(&e))?;
    let status = resp.status().as_u16();
    let hdrs = resp.headers().clone();
    let text = resp.text().await.unwrap_or_default();
    Ok((status, hdrs, text))
}

async fn probe_http(cfg: &ProbeConfig, state: &mut ProbeState) {
    let url = cfg.url.trim().to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        state.check("connect", "连接 MCP 端点", "fail", "URL 需要以 http:// 或 https:// 开头");
        state.fail("HTTP MCP 需要合法的 http(s) URL", None);
        return;
    }
    let client = match reqwest::Client::builder().connect_timeout(HTTP_CONNECT_TIMEOUT).timeout(HTTP_TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => { state.fail(format!("无法初始化 HTTP 客户端：{}", e), None); return; }
    };
    let mut headers = base_headers(cfg);

    // 1) server/discover — the protocol-negotiation probe DSH's MCP SDK sends first.
    let discover = json!({
        "jsonrpc": "2.0", "id": 1, "method": "server/discover",
        "params": {"_meta": {
            "io.modelcontextprotocol/protocolVersion": MODERN_PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientInfo": {"name": "puck-mcp-test", "version": "0.1.0"},
            "io.modelcontextprotocol/clientCapabilities": {}
        }}
    });
    let (status, _hdrs, body) = match http_post(&client, &url, &headers, &discover).await {
        Ok(v) => v,
        Err(e) => {
            state.check("discover", "DSH 协议探测 server/discover", "fail", &e);
            state.fail(e, Some("检查 MCP 的 URL、网络/VPN 与鉴权 Header 是否正确"));
            return;
        }
    };
    state.dsh_compatible = false;
    if status == 401 || status == 403 {
        state.check("discover", "DSH 协议探测 server/discover", "fail", &format!("HTTP {}（鉴权失败 / 无权限）", status));
        state.fail(format!("鉴权失败（HTTP {}）", status), Some("检查 Authorization 等请求 Header 是否有效"));
        return;
    }
    if status >= 500 {
        let snip = snippet(&body, 200);
        let detail = if snip.is_empty() { format!("HTTP {}", status) } else { format!("HTTP {}：{}", status, snip) };
        state.check("discover", "DSH 协议探测 server/discover", "fail", &detail);
        state.hint = Some("标准 MCP 握手（initialize + tools/list）正常；失败的是 DSH 内置客户端额外发送的 server/discover 现代协议探测（2026-07-28）：服务端对未知方法返回 HTTP 5xx，DSH 判为版本协商失败且不回退 legacy initialize → session/new 报 Internal error (code=-32603)。修复服务端探测响应，或先停用该 MCP。".into());
    } else if (200..300).contains(&status) {
        let msgs = extract_messages(&body);
        match find_response(&msgs, 1) {
            Some(resp) if resp.get("error").is_some() => {
                let code = resp.pointer("/error/code").and_then(|v| v.as_i64()).unwrap_or(0);
                if code == -32022 {
                    let supported: Vec<String> = resp.pointer("/error/data/supported").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
                    if supported.iter().any(|v| v == MODERN_PROTOCOL_VERSION) {
                        state.dsh_compatible = true;
                        state.check("discover", "DSH 协议探测 server/discover", "ok", "服务器支持现代协议协商（supportedVersions 含 2026-07-28）");
                    } else if supported.iter().any(|v| v.as_str() >= MODERN_PROTOCOL_VERSION) {
                        state.check("discover", "DSH 协议探测 server/discover", "fail", &format!("仅支持不兼容的现代协议版本：{}", supported.join(", ")));
                    } else {
                        state.dsh_compatible = true;
                        state.check("discover", "DSH 协议探测 server/discover", "ok", &format!("服务器不支持 server/discover（-32022）→ DSH 回退 legacy 握手（声明支持：{}）", if supported.is_empty() { "未声明".to_string() } else { supported.join(", ") }));
                    }
                } else {
                    state.dsh_compatible = true;
                    state.check("discover", "DSH 协议探测 server/discover", "ok", &format!("server/discover 返回 JSON-RPC 错误（code {}）→ DSH 回退 legacy 握手", code));
                }
            }
            Some(resp) if resp.get("result").is_some() => {
                state.dsh_compatible = true;
                let versions: Vec<String> = resp.pointer("/result/supportedVersions").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
                if versions.iter().any(|v| v == MODERN_PROTOCOL_VERSION) {
                    state.check("discover", "DSH 协议探测 server/discover", "ok", &format!("服务器支持现代协议（{}）", versions.join(", ")));
                } else if versions.is_empty() {
                    state.check("discover", "DSH 协议探测 server/discover", "ok", "server/discover 返回 200（无 supportedVersions）→ 按 legacy 握手");
                } else {
                    state.check("discover", "DSH 协议探测 server/discover", "ok", &format!("supportedVersions=[{}] → DSH 回退 legacy 握手", versions.join(", ")));
                }
            }
            _ => {
                state.dsh_compatible = true;
                state.check("discover", "DSH 协议探测 server/discover", "ok", "server/discover 返回 2xx（无可解析 JSON-RPC 响应）→ 按 legacy 握手");
            }
        }
    } else {
        state.dsh_compatible = true;
        state.check("discover", "DSH 协议探测 server/discover", "ok", &format!("HTTP {} → DSH 按 legacy 回退", status));
    }

    // 2) initialize (legacy handshake)
    let init_payload = json!({
        "jsonrpc": "2.0", "id": 2, "method": "initialize",
        "params": {"protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "puck-mcp-test", "version": "0.1.0"}}
    });
    let (status, hdrs, body) = match http_post(&client, &url, &headers, &init_payload).await {
        Ok(v) => v,
        Err(e) => { state.check("initialize", "标准 MCP 握手 initialize", "fail", &e); state.fail(format!("initialize 请求失败：{}", e), None); return; }
    };
    if status == 401 || status == 403 {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", &format!("HTTP {}（鉴权失败 / 无权限）", status));
        state.fail(format!("鉴权失败（HTTP {}）", status), None);
        return;
    }
    if status >= 400 {
        let snip = snippet(&body, 200);
        let detail = if snip.is_empty() { format!("HTTP {}", status) } else { format!("HTTP {}：{}", status, snip) };
        state.check("initialize", "标准 MCP 握手 initialize", "fail", &detail);
        state.fail(format!("initialize 失败：HTTP {}", status), None);
        return;
    }
    let msgs = extract_messages(&body);
    let Some(resp) = find_response(&msgs, 2) else {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", &format!("HTTP {} 但未返回 JSON-RPC 响应", status));
        state.fail("initialize 未返回有效响应", None);
        return;
    };
    if let Some(err) = rpc_error_text(&resp) {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", &format!("JSON-RPC 错误 {}", err));
        state.fail(format!("initialize 失败：{}", err), None);
        return;
    }
    let Some(result) = resp.get("result") else {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", "响应中没有 result");
        state.fail("initialize 响应缺少 result", None);
        return;
    };
    let protocol_version = result.get("protocolVersion").and_then(|v| v.as_str()).map(|s| s.to_string());
    state.protocol_version = protocol_version.clone();
    state.server_info = result.get("serverInfo").cloned().unwrap_or(Value::Null);
    let supports_tools = result.pointer("/capabilities/tools").map(|v| !v.is_null()).unwrap_or(false);
    let server_name = state.server_info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let server_ver = state.server_info.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut d = format!("协商协议 {}", protocol_version.clone().unwrap_or_else(|| "—".into()));
    if !server_name.is_empty() { d.push_str(&format!(" · 服务端 {} {}", server_name, server_ver)); }
    state.check("initialize", "标准 MCP 握手 initialize", "ok", &d);

    // Session id + negotiated protocol header for follow-up requests.
    if let Some(sid) = hdrs.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        if let Ok(hv) = reqwest::header::HeaderValue::from_str(sid) { headers.insert(reqwest::header::HeaderName::from_static("mcp-session-id"), hv); }
    }
    if let Some(pv) = &protocol_version {
        if let Ok(hv) = reqwest::header::HeaderValue::from_str(pv) { headers.insert(reqwest::header::HeaderName::from_static("mcp-protocol-version"), hv); }
    }

    // 3) notifications/initialized — best effort (no id, no response expected).
    let _ = http_post(&client, &url, &headers, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    // 4) tools/list (follows nextCursor pagination like DSH's MCP client does)
    if !supports_tools {
        state.ok = true;
        state.check("tools", "标准 MCP 工具列表 tools/list", "skip", "服务器未声明 tools 能力");
    } else {
        let mut all: Vec<String> = vec![];
        let mut cursor: Option<String> = None;
        let mut failure: Option<String> = None;
        let mut next_id = 3i64;
        for _page in 0..MAX_TOOL_PAGES {
            let mut params = serde_json::Map::new();
            if let Some(c) = &cursor { params.insert("cursor".into(), json!(c)); }
            let payload = json!({"jsonrpc": "2.0", "id": next_id, "method": "tools/list", "params": Value::Object(params)});
            let (status, _h, body) = match http_post(&client, &url, &headers, &payload).await {
                Ok(v) => v,
                Err(e) => { failure = Some(format!("tools/list 请求失败：{}", e)); break; }
            };
            if status == 401 || status == 403 { failure = Some(format!("tools/list 鉴权失败（HTTP {}）", status)); break; }
            if status >= 400 {
                let snip = snippet(&body, 200);
                failure = Some(format!("tools/list 失败：HTTP {}{}", status, if snip.is_empty() { String::new() } else { format!("：{}", snip) }));
                break;
            }
            let msgs = extract_messages(&body);
            let Some(resp) = find_response(&msgs, next_id) else { failure = Some(format!("tools/list 未返回有效响应（HTTP {}）", status)); break; };
            if let Some(err) = rpc_error_text(&resp) { failure = Some(format!("tools/list 失败：{}", err)); break; }
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            if let Some(arr) = result.get("tools").and_then(|v| v.as_array()) {
                for t in arr { if let Some(n) = t.get("name").and_then(|v| v.as_str()) { all.push(n.to_string()); } }
            }
            match result.get("nextCursor").and_then(|v| v.as_str()) {
                Some(c) if !c.is_empty() => { cursor = Some(c.to_string()); next_id += 1; }
                _ => { break; }
            }
        }
        state.tool_count = all.len();
        state.tool_names = all.iter().take(MAX_PREVIEW_TOOLS).cloned().collect();
        state.tools_truncated = all.len() > MAX_PREVIEW_TOOLS;
        if let Some(f) = failure {
            state.check("tools", "标准 MCP 工具列表 tools/list", "fail", &f);
            state.fail(f, None);
        } else {
            state.ok = true;
            let mut d = format!("发现 {} 个工具", all.len());
            if let Some(first) = all.first() { d.push_str(&format!("（如 {}）", first)); }
            state.check("tools", "标准 MCP 工具列表 tools/list", "ok", &d);
        }
    }

    // 5) terminate the session (best effort, short timeout).
    if headers.contains_key("mcp-session-id") {
        let _ = client.delete(&url).headers(headers.clone()).timeout(Duration::from_secs(2)).send().await;
    }
}

async fn stdio_send(stdin: &mut tokio::process::ChildStdin, v: &Value) -> Result<(), String> {
    let mut s = v.to_string();
    s.push('\n');
    stdin.write_all(s.as_bytes()).await.map_err(|e| format!("写入 stdin 失败：{}", e))?;
    stdin.flush().await.map_err(|e| format!("写入 stdin 失败：{}", e))?;
    Ok(())
}

async fn stdio_wait(lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>, id: i64) -> Result<Value, String> {
    let fut = async {
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let line = line.trim();
                    if line.is_empty() { continue; }
                    if let Ok(v) = serde_json::from_str::<Value>(line) {
                        if v.get("id").and_then(|x| x.as_i64()) == Some(id) { return Ok(v); }
                    }
                }
                Ok(None) => return Err("进程提前退出（stdout EOF）".to_string()),
                Err(e) => return Err(format!("读取 stdout 失败：{}", e)),
            }
        }
    };
    match tokio::time::timeout(STDIO_TIMEOUT, fut).await {
        Ok(r) => r,
        Err(_) => Err(format!("等待响应超时（{} 秒）", STDIO_TIMEOUT.as_secs())),
    }
}

async fn probe_stdio(cfg: &ProbeConfig, state: &mut ProbeState) {
    // DSH's stdio era probe is disposable and falls back to legacy on error, so a
    // working stdio handshake is considered DSH-compatible.
    state.dsh_compatible = true;
    if cfg.command.trim().is_empty() {
        state.check("spawn", "启动 stdio 进程", "fail", "command 为空");
        state.fail("stdio MCP 需要 command", None);
        return;
    }
    let mut cmd = tokio::process::Command::new(&cfg.command);
    cmd.args(&cfg.args);
    for (k, v) in &cfg.env { cmd.env(k, v); }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            state.check("spawn", "启动 stdio 进程", "fail", &snippet(&e.to_string(), 200));
            state.fail(format!("无法启动进程 {}：{}", cfg.command, snippet(&e.to_string(), 200)), Some("检查 command / args 是否存在且可执行"));
            return;
        }
    };
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut lines = BufReader::new(stdout).lines();

    state.check("discover", "DSH 协议探测 server/discover", "skip", "stdio 传输，无需 HTTP server/discover 探测");

    let init_payload = json!({
        "jsonrpc": "2.0", "id": 2, "method": "initialize",
        "params": {"protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "puck-mcp-test", "version": "0.1.0"}}
    });
    if let Err(e) = stdio_send(&mut stdin, &init_payload).await {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", &e);
        state.fail(format!("initialize 失败：{}", e), None);
        return;
    }
    let resp = match stdio_wait(&mut lines, 2).await {
        Ok(v) => v,
        Err(e) => { state.check("initialize", "标准 MCP 握手 initialize", "fail", &e); state.fail(format!("initialize 失败：{}", e), None); return; }
    };
    if let Some(err) = rpc_error_text(&resp) {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", &format!("JSON-RPC 错误 {}", err));
        state.fail(format!("initialize 失败：{}", err), None);
        return;
    }
    let Some(result) = resp.get("result") else {
        state.check("initialize", "标准 MCP 握手 initialize", "fail", "响应中没有 result");
        state.fail("initialize 响应缺少 result", None);
        return;
    };
    let protocol_version = result.get("protocolVersion").and_then(|v| v.as_str()).map(|s| s.to_string());
    state.protocol_version = protocol_version.clone();
    state.server_info = result.get("serverInfo").cloned().unwrap_or(Value::Null);
    let supports_tools = result.pointer("/capabilities/tools").map(|v| !v.is_null()).unwrap_or(false);
    let server_name = state.server_info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let server_ver = state.server_info.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let mut d = format!("协商协议 {}", protocol_version.clone().unwrap_or_else(|| "—".into()));
    if !server_name.is_empty() { d.push_str(&format!(" · 服务端 {} {}", server_name, server_ver)); }
    state.check("initialize", "标准 MCP 握手 initialize", "ok", &d);

    let _ = stdio_send(&mut stdin, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    if !supports_tools {
        state.ok = true;
        state.check("tools", "标准 MCP 工具列表 tools/list", "skip", "服务器未声明 tools 能力");
    } else {
        let mut all: Vec<String> = vec![];
        let mut cursor: Option<String> = None;
        let mut failure: Option<String> = None;
        let mut next_id = 3i64;
        for _page in 0..MAX_TOOL_PAGES {
            let mut params = serde_json::Map::new();
            if let Some(c) = &cursor { params.insert("cursor".into(), json!(c)); }
            let payload = json!({"jsonrpc": "2.0", "id": next_id, "method": "tools/list", "params": Value::Object(params)});
            if let Err(e) = stdio_send(&mut stdin, &payload).await { failure = Some(format!("tools/list 写入失败：{}", e)); break; }
            let resp = match stdio_wait(&mut lines, next_id).await {
                Ok(v) => v,
                Err(e) => { failure = Some(format!("tools/list 失败：{}", e)); break; }
            };
            if let Some(err) = rpc_error_text(&resp) { failure = Some(format!("tools/list 失败：{}", err)); break; }
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            if let Some(arr) = result.get("tools").and_then(|v| v.as_array()) {
                for t in arr { if let Some(n) = t.get("name").and_then(|v| v.as_str()) { all.push(n.to_string()); } }
            }
            match result.get("nextCursor").and_then(|v| v.as_str()) {
                Some(c) if !c.is_empty() => { cursor = Some(c.to_string()); next_id += 1; }
                _ => { break; }
            }
        }
        state.tool_count = all.len();
        state.tool_names = all.iter().take(MAX_PREVIEW_TOOLS).cloned().collect();
        state.tools_truncated = all.len() > MAX_PREVIEW_TOOLS;
        if let Some(f) = failure {
            state.check("tools", "标准 MCP 工具列表 tools/list", "fail", &f);
            state.fail(f, None);
        } else {
            state.ok = true;
            let mut d = format!("发现 {} 个工具", all.len());
            if let Some(first) = all.first() { d.push_str(&format!("（如 {}）", first)); }
            state.check("tools", "标准 MCP 工具列表 tools/list", "ok", &d);
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_json_and_sse_bodies() {
        let plain = r#"{"jsonrpc":"2.0","id":1,"result":{"supportedVersions":["2025-03-26"]}}"#;
        assert_eq!(extract_messages(plain).len(), 1);
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}\n\n";
        let msgs = extract_messages(sse);
        assert_eq!(msgs.len(), 1);
        assert!(find_response(&msgs, 2).is_some());
        assert!(find_response(&msgs, 9).is_none());
    }

    #[test]
    fn builds_probe_config_from_resolved_value() {
        let v = json!({"name":"X","transport":"stdio","command":"npx","args":["-y","pkg"],"env":{"A":"1"},"headers":{}});
        let c = ProbeConfig::from_value(&v);
        assert_eq!(c.transport, "stdio");
        assert_eq!(c.command, "npx");
        assert_eq!(c.args, vec!["-y","pkg"]);
        assert_eq!(c.env, vec![("A".to_string(),"1".to_string())]);
    }
}
