//! End-to-end verification: profile discovery, isolated service environments, test runs,
//! and the structured report gate used by the Tester loop.
//!
//! Design: docs/E2E_VERIFICATION.md. The profile is a file in the task workspace
//! (`puck.verify.json`); the report is written by the Tester to `verification/report.json`.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::{Child, Command};

use crate::db::*;
use crate::state::AppState;

pub const PROFILE_NAME: &str = "puck.verify.json";
pub const REPORT_REL: &str = "verification/report.json";

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn now_ms() -> i64 { crate::db::now_ms() }

fn ms_of(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn to_posix(p: &Path) -> String { p.to_string_lossy().replace('\\', "/") }

fn rel_to_ws(ws: &str, p: &Path) -> String {
    let ws = Path::new(ws);
    let r = p.strip_prefix(ws).unwrap_or(p);
    let t = to_posix(r);
    if t.is_empty() { ".".to_string() } else { t }
}

fn read_tail_lines(path: &Path, max_lines: usize) -> String {
    let Ok(text) = fs::read_to_string(path) else { return String::new() };
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

// ---------------------------------------------------------------------------
// Profile
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ServiceCfg {
    pub name: String,
    pub cwd: String,
    pub command: String,
    pub port: Option<u16>,
    pub port_env: String,
    pub ready: Option<String>,
    pub ready_timeout_sec: u64,
}

#[derive(Clone, Debug)]
pub struct ComposeCfg {
    pub file: String,
    pub project: Option<String>,
    pub env: Vec<(String, String)>,
    pub up_timeout_sec: u64,
}

#[derive(Clone, Debug)]
pub struct RemoteCfg {
    pub base_url: String,
    pub commits: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub path: PathBuf,
    pub rel: String,
    pub root: PathBuf,
    pub root_rel: String,
    pub base_service: Option<String>,
    pub services: Vec<ServiceCfg>,
    pub env: Vec<(String, String)>,
    pub seed: Option<String>,
    pub seed_timeout_sec: u64,
    pub test: Option<String>,
    pub test_timeout_sec: u64,
    /// Docker Compose closed-loop env (backend services/DB/etc). When present the
    /// platform runs `docker compose up` instead of spawning `services[].command`.
    pub compose: Option<ComposeCfg>,
    /// Remote E2E mode: test against an already-deployed environment (deploy gate).
    /// Mutually exclusive with services/compose; no local processes are started.
    pub remote: Option<RemoteCfg>,
}

pub fn has_profile(workspace: &str) -> bool { find_profile_path(workspace).is_some() }

/// `puck.verify.json` lives at the **task workspace root** only. Services can point
/// `cwd` at `repos/<name>` when the code lives in a checked-out repository; all
/// verification artifacts stay workspace-relative (test cwd == profile root == workspace).
fn find_profile_path(workspace: &str) -> Option<PathBuf> {
    if workspace.trim().is_empty() { return None; }
    let p = Path::new(workspace).join(PROFILE_NAME);
    if p.is_file() { Some(p) } else { None }
}

fn optional_str(v: &Value, key: &str) -> Result<Option<String>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim().to_string();
            Ok(if t.is_empty() { None } else { Some(t) })
        }
        Some(_) => Err(format!("{} 必须是字符串", key)),
    }
}

fn timeout_of(v: &Value, key: &str, default: u64) -> Result<u64, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(x) => {
            let n = x.as_u64().ok_or_else(|| format!("{} 必须是正整数", key))?;
            if n == 0 { return Err(format!("{} 必须大于 0", key)); }
            Ok(n.min(1800))
        }
    }
}

fn parse_profile(v: &Value, path: &Path, workspace: &str) -> Result<Profile, String> {
    let obj = v.as_object().ok_or("根节点必须是 JSON 对象")?;
    let version = obj.get("version").and_then(|x| x.as_i64()).unwrap_or(0);
    if version != 1 { return Err("version 必须为 1".to_string()); }

    let mut compose: Option<ComposeCfg> = None;
    if let Some(cv) = obj.get("compose") {
        if !cv.is_null() {
            let co = cv.as_object().ok_or("compose 必须是对象")?;
            let file = co.get("file").and_then(|x| x.as_str()).unwrap_or("docker-compose.yml").trim().to_string();
            if file.is_empty() { return Err("compose.file 不能为空".into()); }
            let fp = Path::new(&file);
            if fp.is_absolute() || fp.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
                return Err("compose.file 必须是相对 profile 目录的路径，不能含 ..".into());
            }
            let project = optional_str(cv, "project")?;
            let mut cenv: Vec<(String, String)> = vec![];
            if let Some(ev) = co.get("env") {
                let eo = ev.as_object().ok_or("compose.env 必须是对象")?;
                for (k, val) in eo {
                    let sv = match val { Value::String(x) => x.clone(), Value::Number(x) => x.to_string(), Value::Bool(x) => x.to_string(), _ => return Err(format!("compose.env.{} 必须是字符串/数字/布尔", k)) };
                    cenv.push((k.clone(), sv));
                }
                cenv.sort_by(|a, b| a.0.cmp(&b.0));
            }
            let up_timeout_sec = timeout_of(cv, "upTimeoutSec", 300)?;
            compose = Some(ComposeCfg { file, project, env: cenv, up_timeout_sec });
        }
    }

    let mut remote: Option<RemoteCfg> = None;
    if let Some(rv) = obj.get("remote") {
        if !rv.is_null() {
            let ro = rv.as_object().ok_or("remote 必须是对象")?;
            let base_url = ro.get("baseUrl").or_else(|| ro.get("base_url")).and_then(|x| x.as_str()).unwrap_or("").trim().trim_end_matches('/').to_string();
            if base_url.is_empty() { return Err("remote.baseUrl 不能为空".into()); }
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) { return Err("remote.baseUrl 必须是 http(s) URL".into()); }
            let mut commits: Vec<Value> = vec![];
            if let Some(cv) = ro.get("commits") {
                if let Some(arr) = cv.as_array() {
                    for c in arr {
                        let repo = c.get("repo").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                        let commit = c.get("commit").or_else(|| c.get("sha")).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                        if commit.is_empty() { continue; }
                        commits.push(json!({"repo": repo, "commit": commit}));
                    }
                }
            }
            remote = Some(RemoteCfg { base_url, commits });
        }
    }
    if remote.is_some() && compose.is_some() { return Err("remote 与 compose 不能同时配置".into()); }
    if remote.is_some() && obj.get("services").and_then(|v| v.as_array()).map(|a| !a.is_empty()).unwrap_or(false) { return Err("remote 模式下 services 必须为空（不启动本地服务）".into()); }
    if remote.is_some() && optional_str(v, "baseService")?.is_some() { return Err("remote 模式不能设置 baseService".into()); }

    let mut services = Vec::new();
    if let Some(sv) = obj.get("services") {
        let arr = sv.as_array().ok_or("services 必须是数组")?;
        for (i, item) in arr.iter().enumerate() {
            let o = item.as_object().ok_or_else(|| format!("services[{}] 必须是对象", i))?;
            let name = o.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if name.is_empty() { return Err(format!("services[{}].name 不能为空", i)); }
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                return Err(format!("services[{}].name 只能包含字母数字、_、-", i));
            }
            if services.iter().any(|x: &ServiceCfg| x.name == name) { return Err(format!("服务名重复：{}", name)); }
            let command = o.get("command").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if command.is_empty() && compose.is_none() && remote.is_none() { return Err(format!("services[{}].command 不能为空（仅 compose 模式可省略）", i)); }
            let cwd = o.get("cwd").and_then(|x| x.as_str()).unwrap_or(".").trim().to_string();
            let cwd = if cwd.is_empty() { ".".to_string() } else { cwd };
            let cp = Path::new(&cwd);
            if cp.is_absolute() || cp.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
                return Err(format!("services[{}].cwd 必须是相对 profile 目录的路径，不能含 ..", i));
            }
            let port = match o.get("port") {
                None | Some(Value::Null) => None,
                Some(x) => {
                    let n = x.as_u64().ok_or_else(|| format!("services[{}].port 必须是整数", i))?;
                    if n > 65535 { return Err(format!("services[{}].port 超出范围", i)); }
                    if n == 0 { None } else { Some(n as u16) }
                }
            };
            let port_env = o.get("portEnv").and_then(|x| x.as_str()).unwrap_or("PORT").trim().to_string();
            let port_env = if port_env.is_empty() { "PORT".to_string() } else { port_env };
            let ready = optional_str(item, "ready")?;
            let ready_timeout_sec = timeout_of(item, "readyTimeoutSec", 30)?;
            services.push(ServiceCfg { name, cwd, command, port, port_env, ready, ready_timeout_sec });
        }
    }

    let base_service = optional_str(v, "baseService")?;
    if let Some(b) = &base_service {
        if !services.iter().any(|x| &x.name == b) { return Err(format!("baseService「{}」不存在于 services", b)); }
    }

    let mut env = Vec::new();
    if let Some(ev) = obj.get("env") {
        let eo = ev.as_object().ok_or("env 必须是对象")?;
        for (k, val) in eo {
            let sv = match val {
                Value::String(x) => x.clone(),
                Value::Number(x) => x.to_string(),
                Value::Bool(x) => x.to_string(),
                _ => return Err(format!("env.{} 必须是字符串/数字/布尔", k)),
            };
            env.push((k.clone(), sv));
        }
        env.sort_by(|a, b| a.0.cmp(&b.0));
    }

    let seed = optional_str(v, "seed")?;
    let test = optional_str(v, "test")?;
    let seed_timeout_sec = timeout_of(v, "seedTimeoutSec", 120)?;
    let test_timeout_sec = timeout_of(v, "testTimeoutSec", 180)?;

    let root = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from(workspace));
    if let Some(c) = &compose {
        if !root.join(&c.file).is_file() { return Err(format!("compose.file 不存在：{}（相对 profile 目录）", c.file)); }
    }
    let rel = rel_to_ws(workspace, path);
    let root_rel = rel_to_ws(workspace, &root);

    Ok(Profile { path: path.to_path_buf(), rel, root, root_rel, base_service, services, env, seed, seed_timeout_sec, test, test_timeout_sec, compose, remote })
}

fn load_profile_at(workspace: &str, path: &Path) -> Result<Profile, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("读取 {} 失败：{}", rel_to_ws(workspace, path), e))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("{} 不是合法 JSON：{}", rel_to_ws(workspace, path), e))?;
    parse_profile(&value, path, workspace).map_err(|e| format!("{}：{}", rel_to_ws(workspace, path), e))
}

pub fn load_profile(workspace: &str) -> Result<Option<Profile>, String> {
    let Some(path) = find_profile_path(workspace) else { return Ok(None); };
    load_profile_at(workspace, &path).map(Some)
}

pub fn profile_json(p: &Profile) -> Value {
    let mut env = serde_json::Map::new();
    for (k, v) in &p.env { env.insert(k.clone(), Value::String(v.clone())); }
    json!({
        "found": true, "path": p.rel, "root": p.root_rel, "version": 1,
        "baseService": p.base_service,
        "services": p.services.iter().map(|x| json!({
            "name": x.name, "cwd": x.cwd, "command": x.command,
            "port": x.port, "portEnv": x.port_env, "ready": x.ready, "readyTimeoutSec": x.ready_timeout_sec
        })).collect::<Vec<_>>(),
        "env": Value::Object(env),
        "seed": p.seed, "seedTimeoutSec": p.seed_timeout_sec,
        "test": p.test, "testTimeoutSec": p.test_timeout_sec,
        "compose": p.compose.as_ref().map(|c| {
            let mut ce = serde_json::Map::new();
            for (k, v) in &c.env { ce.insert(k.clone(), Value::String(v.clone())); }
            json!({"file": c.file, "project": c.project, "env": Value::Object(ce), "upTimeoutSec": c.up_timeout_sec})
        }),
        "remote": p.remote.as_ref().map(|r| json!({"baseUrl": r.base_url, "commits": r.commits})),
    })
}

pub fn profile_state(workspace: &str) -> Value {
    match find_profile_path(workspace) {
        None => json!({"found": false}),
        Some(path) => match load_profile_at(workspace, &path) {
            Ok(p) => profile_json(&p),
            Err(e) => json!({"found": true, "path": rel_to_ws(workspace, &path), "error": e}),
        },
    }
}

// ---------------------------------------------------------------------------
// Placeholders and child environment
// ---------------------------------------------------------------------------

fn service_url(port: u16) -> String { format!("http://127.0.0.1:{}", port) }

fn expand(template: &str, ports: &HashMap<String, u16>, this: Option<&str>, env_id: &str) -> String {
    let mut out = template.to_string();
    for (name, port) in ports {
        out = out.replace(&format!("{{{{url:{}}}}}", name), &service_url(*port));
        out = out.replace(&format!("{{{{port:{}}}}}", name), &port.to_string());
    }
    let (port, url) = match this.and_then(|n| ports.get(n)) {
        Some(p) => (p.to_string(), service_url(*p)),
        None => (String::new(), String::new()),
    };
    out = out.replace("{{port}}", &port).replace("{{url}}", &url).replace("{{envId}}", env_id);
    out
}

fn base_service_name(p: &Profile, ports: &HashMap<String, u16>) -> Option<String> {
    if let Some(b) = &p.base_service { return Some(b.clone()); }
    p.services.iter().map(|s| s.name.clone()).find(|n| ports.contains_key(n))
}

fn make_env_overlay(p: &Profile, ports: &HashMap<String, u16>, base: Option<&str>, env_id: &str, workspace: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = p.env.clone();
    if let Some(c) = &p.compose { out.extend(c.env.clone()); }
    let ws = Path::new(workspace);
    let evidence = ws.join("verification").join("evidence");
    let mut node_paths = vec![crate::config::product_root().join("verifier").join("node_modules").to_string_lossy().to_string()];
    if let Ok(old) = std::env::var("NODE_PATH") { if !old.trim().is_empty() { node_paths.push(old); } }
    out.push(("NODE_PATH".into(), node_paths.join(":")));
    out.push(("PUCK_VERIFY".into(), "1".into()));
    out.push(("PUCK_VERIFY_ENV_ID".into(), env_id.into()));
    out.push(("PUCK_VERIFY_PROFILE_DIR".into(), p.root.to_string_lossy().to_string()));
    out.push(("PUCK_VERIFY_ARTIFACTS_DIR".into(), evidence.to_string_lossy().to_string()));
    if let Some(r) = &p.remote {
        out.push(("PUCK_VERIFY_BASE_URL".into(), r.base_url.clone()));
        out.push(("PUCK_VERIFY_MODE".into(), "remote".into()));
        out.push(("PUCK_VERIFY_REMOTE_COMMITS".into(), Value::Array(r.commits.clone()).to_string()));
    }
    if let Some(b) = base {
        if let Some(port) = ports.get(b) { out.push(("PUCK_VERIFY_BASE_URL".into(), service_url(*port))); }
    }
    for (name, port) in ports {
        let upper: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
        out.push((format!("PUCK_VERIFY_PORT_{}", upper), port.to_string()));
    }
    out
}

// ---------------------------------------------------------------------------
// Report gate
// ---------------------------------------------------------------------------

fn status_bucket(r: &str) -> &str {
    match r.trim().to_ascii_lowercase().as_str() {
        "passed" | "pass" => "passed",
        "failed" | "fail" => "failed",
        "blocked" | "block" => "blocked",
        "skipped" | "skip" => "skipped",
        _ => "invalid",
    }
}

fn gate_errors(verdict: &str, errors: Vec<String>) -> Value {
    json!({"exists": true, "valid": false, "pass": false, "verdict": verdict,
           "errors": errors, "counts": {"requirements": 0, "checks": 0, "passed": 0, "failed": 0, "blocked": 0, "skipped": 0, "evidence": 0},
           "failures": [], "summary": ""})
}

fn valid_evidence(workspace: &str, rel: &str) -> Result<(), String> {
    if rel.trim().is_empty() { return Err("evidence 路径为空".into()); }
    if rel.contains('\0') { return Err("evidence 路径非法".into()); }
    let p = Path::new(rel);
    if p.is_absolute() { return Err(format!("evidence 必须是相对路径：{}", rel)); }
    if !rel.starts_with("verification/") { return Err(format!("evidence 必须在 verification/ 下：{}", rel)); }
    if p.components().any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_))) {
        return Err(format!("evidence 不能含 ..：{}", rel));
    }
    let ws = Path::new(workspace);
    let abs = ws.join(p);
    let Ok(canon) = abs.canonicalize() else { return Err(format!("evidence 文件不存在：{}", rel)); };
    let Ok(wscanon) = ws.canonicalize() else { return Err("工作区不存在".into()); };
    if !canon.starts_with(&wscanon) { return Err(format!("evidence 越出工作区：{}", rel)); }
    for self_ref in ["verification/report.json", "verification/acceptance.md"] {
        if let Ok(p) = ws.join(self_ref).canonicalize() {
            if canon == p { return Err(format!("{} 不能当作执行证据（需要截图/日志/trace 等真实证据）", rel)); }
        }
    }
    let Ok(md) = fs::metadata(&canon) else { return Err(format!("evidence 无法读取：{}", rel)); };
    if !md.is_file() { return Err(format!("evidence 必须是文件：{}", rel)); }
    if md.len() == 0 { return Err(format!("evidence 是空文件：{}", rel)); }
    Ok(())
}

/// Evaluate `verification/report.json` against the structural/evidence rules.
/// When `min_mtime_ms` is given, the report must have been written at/after that instant
/// (so a previous round's PASS cannot be reused after a Builder fix).
pub fn evaluate_report(workspace: &str, min_mtime_ms: Option<i64>) -> Value {
    let path = Path::new(workspace).join(REPORT_REL);
    let Ok(meta) = fs::metadata(&path) else {
        return json!({"exists": false, "valid": false, "pass": false, "verdict": "MISSING",
                      "errors": ["未找到 verification/report.json"], "counts": Value::Null,
                      "failures": [], "summary": ""});
    };
    let mtime = meta.modified().map(ms_of).unwrap_or(0);
    let text = match fs::read_to_string(&path) { Ok(t) => t, Err(e) => return gate_errors("INVALID", vec![format!("读取 report.json 失败：{}", e)]) };
    let report: Value = match serde_json::from_str(&text) { Ok(v) => v, Err(e) => return gate_errors("INVALID", vec![format!("report.json 不是合法 JSON：{}", e)]) };
    let mut errors: Vec<String> = Vec::new();
    if let Some(min) = min_mtime_ms { if mtime < min { errors.push(format!("报告未在本轮更新（mtime={} 早于本轮开始={}）", mtime, min)); } }

    let Some(obj) = report.as_object() else { return gate_errors("INVALID", vec!["报告根节点必须是对象".into()]); };
    if obj.get("schemaVersion").and_then(|v| v.as_i64()) != Some(1) { errors.push("schemaVersion 必须为 1".into()); }

    let reqs = obj.get("requirements").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let checks = obj.get("checks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if reqs.is_empty() { errors.push("requirements 不能为空（每个验收项要有 id 与 text）".into()); }
    if checks.is_empty() { errors.push("checks 不能为空（至少要有一个检查点）".into()); }

    let mut req_text: HashMap<String, String> = HashMap::new();
    for (i, r) in reqs.iter().enumerate() {
        let id = r.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let text = r.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if id.is_empty() { errors.push(format!("requirements[{}].id 为空", i)); continue; }
        if text.is_empty() { errors.push(format!("requirements[{}] ({}) 缺少 text", i, id)); }
        if req_text.insert(id.clone(), text).is_some() { errors.push(format!("requirement id 重复：{}", id)); }
    }

    let mut check_ids: HashSet<String> = HashSet::new();
    let mut covered: HashSet<String> = HashSet::new();
    let mut counts = json!({"requirements": req_text.len(), "checks": 0, "passed": 0, "failed": 0, "blocked": 0, "skipped": 0, "evidence": 0});
    let mut failures: Vec<Value> = Vec::new();
    let mut evidence_count: usize = 0;
    let mut declared = "";

    if let Some(d) = obj.get("verdict") {
        let t = d.as_str().unwrap_or("").to_ascii_uppercase();
        match t.as_str() {
            "PASS" | "FAIL" | "BLOCKED" => declared = match t.as_str() { "PASS" => "PASS", "FAIL" => "FAIL", _ => "BLOCKED" },
            _ => errors.push(format!("verdict 必须为 PASS/FAIL/BLOCKED，实际为 {:?}", d)),
        }
    }

    for (i, c) in checks.iter().enumerate() {
        let id = c.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if id.is_empty() { errors.push(format!("checks[{}].id 为空", i)); }
        else if !check_ids.insert(id.clone()) { errors.push(format!("check id 重复：{}", id)); }
        let raw_result = c.get("result").and_then(|v| v.as_str()).unwrap_or("");
        let bucket = status_bucket(raw_result).to_string();
        if bucket == "invalid" { errors.push(format!("check {} 的 result 非法：{}", if id.is_empty() { format!("checks[{}]", i) } else { id.clone() }, raw_result)); }
        let rid_list: Vec<String> = c.get("requirementIds").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.trim().to_string())).collect()).unwrap_or_default();
        if rid_list.is_empty() { errors.push(format!("check {} 缺少 requirementIds", if id.is_empty() { i.to_string() } else { id.clone() })); }
        for rid in &rid_list {
            if req_text.contains_key(rid) { covered.insert(rid.clone()); }
            else { errors.push(format!("check {} 引用了不存在的 requirement：{}", id, rid)); }
        }
        let evidence: Vec<String> = c.get("evidence").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.trim().to_string())).collect()).unwrap_or_default();
        if c.get("evidence").is_some() && c.get("evidence").and_then(|v| v.as_array()).is_none() { errors.push(format!("check {} 的 evidence 必须是路径数组", id)); }
        if bucket == "passed" && evidence.is_empty() {
            errors.push(format!("check {} 结果为 passed 但没有 evidence（必须给出可复核的证据文件）", id));
        }
        let mut has_fresh = false;
        for ev in &evidence {
            evidence_count += 1;
            match valid_evidence(workspace, ev) {
                Err(e) => errors.push(format!("check {} 的 {}", id, e)),
                Ok(()) => {
                    if let Some(min) = min_mtime_ms {
                        // at least one evidence file per passed check must have been written this round
                        if let Ok(md) = fs::metadata(Path::new(workspace).join(ev)) {
                            if md.modified().map(ms_of).unwrap_or(0) + 1000 >= min { has_fresh = true; }
                        }
                    } else { has_fresh = true; }
                }
            }
        }
        if bucket == "passed" && !evidence.is_empty() && min_mtime_ms.is_some() && !has_fresh {
            errors.push(format!("check {} 的 evidence 全部早于本轮开始时间（至少一份需在本轮新生成）", id));
        }
        match bucket.as_str() {
            "passed" => { /* counted below */ }
            "failed" | "blocked" | "skipped" => {
                failures.push(json!({
                    "id": id, "title": c.get("title").cloned().unwrap_or(Value::Null),
                    "result": bucket, "detail": c.get("detail").cloned().unwrap_or(Value::Null),
                    "requirementIds": rid_list,
                    "requirements": rid_list.iter().map(|r| json!({"id": r, "text": req_text.get(r).cloned().unwrap_or_default()})).collect::<Vec<_>>(),
                    "evidence": evidence,
                }));
            }
            _ => {}
        }
        counts["checks"] = json!(counts["checks"].as_i64().unwrap_or(0) + 1);
        let key_ok = match bucket.as_str() { "passed" | "failed" | "blocked" | "skipped" => true, _ => false };
        if key_ok { counts[&bucket] = json!(counts[&bucket].as_i64().unwrap_or(0) + 1); }
    }

    for rid in req_text.keys() {
        if !covered.contains(rid) {
            errors.push(format!("必须验收项 {} 没有被任何 check 覆盖", rid));
            failures.push(json!({"id": rid, "title": "", "result": "uncovered", "detail": "",
                                 "requirementIds": [rid], "requirements": [{"id": rid, "text": req_text.get(rid).cloned().unwrap_or_default()}], "evidence": []}));
        }
    }
    counts["evidence"] = json!(evidence_count);

    let n_failed = counts["failed"].as_i64().unwrap_or(0);
    let n_blocked = counts["blocked"].as_i64().unwrap_or(0);
    let n_skipped = counts["skipped"].as_i64().unwrap_or(0);
    let n_passed = counts["passed"].as_i64().unwrap_or(0);
    let mut verdict = if n_failed > 0 { "FAIL" } else if n_skipped > 0 { "FAIL" } else if n_blocked > 0 { "BLOCKED" } else { "PASS" };
    if !declared.is_empty() && declared != verdict {
        errors.push(format!("报告声明 verdict={} 与 checks 计算结果 {} 不一致", declared, verdict));
    }
    let valid = errors.is_empty();
    if !valid { verdict = "INVALID"; }
    let pass = valid && verdict == "PASS";
    let summary = obj.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_string();

    json!({
        "exists": true, "valid": valid, "pass": pass, "verdict": verdict,
        "mtime": mtime, "errors": errors, "counts": counts, "failures": failures,
        "summary": summary, "report": report,
    })
}

fn report_state(workspace: &str, min_mtime_ms: Option<i64>) -> Value {
    let path = Path::new(workspace).join(REPORT_REL);
    if !path.exists() {
        return json!({"exists": false, "path": REPORT_REL, "gate": Value::Null});
    }
    let mtime = fs::metadata(&path).ok().and_then(|m| m.modified().ok()).map(ms_of).unwrap_or(0);
    json!({"exists": true, "path": REPORT_REL, "mtime": mtime, "gate": evaluate_report(workspace, min_mtime_ms)})
}

/// Gate used by the Tester loop. Precedence:
///   1. verification/report.json exists -> structured gate (must be fresh);
///   2. puck.verify.json exists but no report -> FAIL (missing report);
///   3. neither -> legacy VERDICT text heuristic (backward compatible).
pub fn gate_after_tester(workspace: &str, started_at_ms: i64, text_pass: bool, text_explicit: bool) -> Value {
    gate_after_tester_ex(workspace, started_at_ms, text_pass, text_explicit, false, false)
}

/// Frontend tasks need a real browser E2E: profile must start >=1 real service and the
/// report must include a real browser screenshot (.png/.jpg/.webp) + a Playwright/Chromium
/// script under verification/e2e. Pure script profiles / unit tests alone fail.
fn browser_e2e_problems(workspace: &str, report_gate: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let ws = Path::new(workspace);
    let profile = load_profile(workspace).ok().flatten();
    // Remote (deploy-gate) mode: the page runs in the human-confirmed test environment;
    // local `services` are intentionally empty. URL/commit checks live in the remote gate.
    let is_remote = profile.as_ref().map(|p| p.remote.is_some()).unwrap_or(false);
    let services = profile.as_ref().map(|p| p.services.len()).unwrap_or(0);
    if !is_remote && services == 0 {
        out.push("前端任务必须用真实服务 + 浏览器验收：puck.verify.json 的 services 不能为空（请先分析仓库，启动前端 dev server / mock/BFF 及所需后端服务）".to_string());
    }
    // 1:1 real page: the frontend must be served by the repo's own dev/build/start server
    // (cwd under repos/<name>); a self-made verification/e2e harness page with stub
    // components is NOT acceptable as frontend E2E.
    let repo_services = profile.as_ref().map(|p| p.services.iter().filter(|svc| {
        let c = svc.cwd.trim().trim_start_matches("./");
        let cmd = svc.command.to_lowercase();
        (c == "repos" || c.starts_with("repos/")) && !cmd.contains("verification/e2e") && !cmd.contains("harness")
    }).count()).unwrap_or(0);
    if !is_remote && services > 0 && repo_services == 0 {
        out.push("前端任务 E2E 必须尽量 1:1 还原真实平台页面：puck.verify.json.services 必须启动仓库自身的真实前端应用（cwd 指向 repos/<name> + 仓库自己的 dev/build/start 命令，例如 npm run dev / node tools/devserver.js），不能用 verification/e2e 下自建 harness + stub 组件壳代替真实页面；只能 mock 后端接口/数据，不能 mock 页面结构/样式。".to_string());
    }
    if is_remote {
        if let Some(p) = &profile {
            if let Some(r) = &p.remote {
                if r.base_url.trim().is_empty() { out.push("remote 模式缺少 baseUrl".to_string()); }
            }
        }
    }
    let report_path = ws.join(REPORT_REL);
    let report: Value = fs::read_to_string(&report_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let mut has_image = false;
    if let Some(checks) = report.get("checks").and_then(|v| v.as_array()) {
        for c in checks {
            if c.get("result").and_then(|v| v.as_str()) != Some("passed") { continue; }
            if let Some(evs) = c.get("evidence").and_then(|v| v.as_array()) {
                for e in evs.iter().filter_map(|x| x.as_str()) {
                    let l = e.to_lowercase();
                    if [".png", ".jpg", ".jpeg", ".webp"].iter().any(|ext| l.ends_with(ext)) { has_image = true; }
                }
            }
        }
    }
    if !has_image {
        out.push("前端任务缺少真实浏览器截图证据：verification/report.json 的 passed check 必须引用 verification/ 下本轮新生成的 .png/.jpg 截图（Playwright 真实页面操作）".to_string());
    }
    let e2e_dir = ws.join("verification").join("e2e");
    let mut has_browser_script = false;
    if let Ok(rd) = fs::read_dir(&e2e_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() { continue; }
            let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("").to_lowercase();
            if !(name.ends_with(".js") || name.ends_with(".cjs") || name.ends_with(".mjs") || name.ends_with(".ts") || name.ends_with(".sh")) { continue; }
            if let Ok(t) = fs::read_to_string(&p) {
                let l = t.to_lowercase();
                if l.contains("playwright") || l.contains("chromium") || l.contains("puppeteer") { has_browser_script = true; }
            }
        }
    }
    if !has_browser_script {
        out.push("前端任务缺少真实浏览器脚本：verification/e2e/ 下需要有 Playwright/Chromium 脚本（不能只有 curl/go test/node 单测脚本）".to_string());
    }
    let _ = report_gate;
    out
}

/// `require_e2e = true` (dev / standard workflows): no `puck.verify.json` + no
/// `verification/report.json` means E2E was NOT executed → fail closed; free-text
/// VERDICT / unit tests alone must not pass the Tester gate.
pub fn gate_after_tester_ex(workspace: &str, started_at_ms: i64, text_pass: bool, text_explicit: bool, require_e2e: bool, require_browser_e2e: bool) -> Value {
    let report = Path::new(workspace).join(REPORT_REL);
    if report.exists() {
        let mut g = evaluate_report(workspace, Some(started_at_ms));
        g["source"] = json!("report");
        if g.get("pass").and_then(|v| v.as_bool()).unwrap_or(false) && require_browser_e2e {
            let problems = browser_e2e_problems(workspace, &g);
            if !problems.is_empty() {
                let mut fail = gate_errors("FAIL", problems);
                fail["source"] = json!("e2e-browser-missing");
                return fail;
            }
        }
        return g;
    }
    if find_profile_path(workspace).is_some() {
        let errs = vec!["检测到 puck.verify.json，但 Tester 未提交 verification/report.json".to_string()];
        let mut g = gate_errors("FAIL", errs);
        g["source"] = json!("missing-report");
        return g;
    }
    if require_e2e {
        let errs = vec!["dev/standard 工作流要求 E2E 验收：未找到 puck.verify.json 与 verification/report.json；只读源码 / 跑 go test / 写 acceptance.md 不算 E2E，不得 PASS。请创建 puck.verify.json（可纯测试脚本 profile）并运行 ./puck-verify test 生成 report.json。".to_string()];
        let mut g = gate_errors("FAIL", errs);
        g["source"] = json!("e2e-missing");
        g["summary"] = json!("E2E 未执行（缺少 puck.verify.json / verification/report.json）");
        return g;
    }
    json!({
        "exists": false, "valid": true, "pass": text_pass, "verdict": if text_pass { "PASS" } else { "FAIL" },
        "source": "verdict-text", "explicit": text_explicit, "errors": [], "counts": Value::Null,
        "failures": [], "summary": "", "report": Value::Null
    })
}

fn norm_url(u: &str) -> String { u.trim().trim_end_matches('/').to_string() }

fn parse_deploy(task: &Value) -> Option<Value> {
    let from_col = task.get("e2e_deploy").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Value>(t).ok());
    if from_col.as_ref().map(|v| v.is_object()).unwrap_or(false) { return from_col; }
    task.get("e2e_deploy").cloned().filter(|v| v.is_object())
}

/// Tester precheck (deploy mode, non-E2E): explicit VERDICT + precheck/environment/deploy docs.
/// Does NOT require puck.verify.json, report.json or a local run.
pub fn gate_after_tester_pre(workspace: &str, started_at_ms: i64, text_pass: bool, text_explicit: bool) -> Value {
    let ws = Path::new(workspace);
    let mut errs: Vec<String> = vec![];
    if !text_explicit { errs.push("Tester 未给出明确的 VERDICT（fail closed）".to_string()); }
    let files = [
        ("verification/precheck.md", "预验收记录（单测/集成/静态/契约结果、逐 AC 预检、未覆盖项）"),
        ("verification/e2e/ENVIRONMENT.md", "环境分析（为什么走 deploy、要部署哪些服务/依赖）"),
        ("verification/e2e/DEPLOY_REQUEST.md", "部署请求（逐 repo branch/HEAD、测试环境要求、E2E 场景、测试数据/清理）"),
    ];
    for (rel, desc) in files {
        let p = ws.join(rel);
        match fs::read_to_string(&p) {
            Ok(t) if t.trim().chars().count() >= 30 => {}
            Ok(t) if !t.trim().is_empty() => errs.push(format!("{} 内容过短，请写清{}", rel, desc)),
            _ => errs.push(format!("缺少 {}（{}）", rel, desc)),
        }
    }
    let pass = text_pass && errs.is_empty();
    json!({
        "exists": true, "valid": true, "pass": pass, "verdict": if pass { "PASS" } else { "FAIL" },
        "source": "precheck", "explicit": text_explicit, "errors": errs, "counts": Value::Null,
        "failures": [], "summary": "", "report": Value::Null
    })
}

pub fn precheck_feedback(gate: &Value, started_at_ms: i64) -> String {
    let _ = started_at_ms;
    let pass = gate.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
    if pass { return "VERDICT: PASS\nTester 预验收（非 E2E）通过：预验收记录、环境分析、部署请求已就绪，进入部署门。".into(); }
    let mut lines = vec!["VERDICT: FAIL".to_string(), "Tester 预验收（非 E2E）未通过：".to_string()];
    if let Some(arr) = gate.get("errors").and_then(|v| v.as_array()) { for e in arr.iter().filter_map(|x| x.as_str()).take(20) { lines.push(format!("- {}", e)); } }
    lines.push("请补齐后重新运行 Tester 预验收。".into());
    lines.join("\n")
}

/// Full remote Tester gate (deploy mode): v2 attested gate + deploy/commit/URL checks.
pub fn gate_after_tester_remote(conn: &rusqlite::Connection, task: &Value, workspace: &str, started_at_ms: i64, text_pass: bool, text_explicit: bool) -> Value {
    let tid = task_id(task);
    let require_browser = crate::deliverables::task_touches_frontend(conn, &tid);
    let mut g = gate_after_tester_attested(conn, &tid, workspace, started_at_ms, text_pass, text_explicit, true, require_browser);
    if g.get("pass").and_then(|v| v.as_bool()).unwrap_or(false) != true { return g; }
    let errs = remote_e2e_problems_v2(conn, workspace, task);
    if errs.is_empty() { return g; }
    let mut fail = gate_errors("FAIL", errs);
    fail["source"] = json!("e2e-remote-mismatch");
    fail["summary"] = json!("远程验收环境或部署 commit 与本次交付不一致");
    fail
}

fn remote_e2e_problems_v2(conn: &rusqlite::Connection, workspace: &str, task: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let deploy = match parse_deploy(task) { Some(d) => d, None => return vec!["未找到部署门确认信息（e2e_deploy）：请先在部署门确认测试环境 URL 与逐 repo commit".to_string()] };
    let want_url = norm_url(&s(&deploy, "url"));
    if want_url.is_empty() { out.push("部署门确认缺少测试环境 URL".to_string()); }
    let deploy_commits: Vec<Value> = deploy.get("commits").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    // allowedHosts from project snapshot
    let snap = crate::projects::snapshot_of_task(task);
    let allowed: Vec<String> = snap.pointer("/e2eConfig/deploy/allowedHosts").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_lowercase())).collect()).unwrap_or_default();
    if !allowed.is_empty() && !want_url.is_empty() {
        let host = want_url.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("").split(':').next().unwrap_or("").to_lowercase();
        let ok = allowed.iter().any(|h| { let hh = h.trim().trim_start_matches("*.").to_string(); host == h.trim() || host == hh || host.ends_with(&format!(".{}", hh)) });
        if !ok { out.push(format!("测试环境 URL 的 host（{}）不在项目 allowedHosts 白名单（{}）内", host, allowed.join(", "))); }
    }
    if let Some(p) = load_profile(workspace).ok().flatten() {
        if let Some(r) = &p.remote {
            let remote_url = norm_url(&r.base_url);
            if !want_url.is_empty() && remote_url != want_url { out.push(format!("puck.verify.json remote.baseUrl（{}）必须等于部署门确认的 URL（{}）", remote_url, want_url)); }
            if !deploy_commits.is_empty() {
                for c in &deploy_commits {
                    let repo = s(c, "repo"); let commit = s(c, "commit");
                    if repo.is_empty() { continue; }
                    if let Some(rc) = r.commits.iter().find(|x| s(x, "repo") == repo) {
                        let a = s(rc, "commit");
                        if !(a == commit || a.starts_with(&commit) || commit.starts_with(&a)) { out.push(format!("puck.verify.json remote.commits[{}] 与部署门确认的 commit 不一致", repo)); }
                    }
                }
            }
        } else { out.push("puck.verify.json 缺少 remote 配置：远程 E2E 必须用 remote 模式指向部署门确认的测试环境".to_string()); }
    } else { out.push("缺少 puck.verify.json（remote 模式）".to_string()); }
    let report: Value = fs::read_to_string(Path::new(workspace).join(REPORT_REL)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let rep_url = norm_url(report.pointer("/environment/baseUrl").and_then(|v| v.as_str()).unwrap_or(""));
    if !want_url.is_empty() && rep_url != want_url { out.push(format!("report.json environment.baseUrl（{}）必须等于部署门确认的 URL（{}）", if rep_url.is_empty() { "缺失" } else { &rep_url }, want_url)); }
    let mode = report.pointer("/environment/mode").and_then(|v| v.as_str()).unwrap_or("");
    if mode != "remote" { out.push("report.json environment.mode 必须为 \"remote\"（远程测试环境验收）".to_string()); }
    // deploy commits must cover every verified runtime branch and match its HEAD (short/full sha).
    let branches = crate::deliverables::git_branches_for_task(conn, &task_id(task));
    for b in &branches {
        let repo = s(b, "repo"); let head = s(b, "head"); let branch = s(b, "branch");
        if head.is_empty() { continue; }
        let dep = deploy_commits.iter().find(|c| s(c, "repo") == repo || (repo.is_empty() && deploy_commits.len() == 1));
        match dep {
            None => out.push(format!("交付分支 {} / {}（HEAD {}）未在部署门确认的 commits 中：请确认已部署该仓库并填写 repo+commit", if repo.is_empty() { "(workspace)" } else { &repo }, branch, &head.chars().take(8).collect::<String>())),
            Some(c) => {
                let dc = s(c, "commit");
                if !(head == dc || head.starts_with(&dc) || dc.starts_with(&head)) { out.push(format!("部署 commit 与交付 HEAD 不一致：{} 交付 HEAD={}，部署确认={}（测试环境不是最新代码，请重新部署）", if repo.is_empty() { "(workspace)" } else { &repo }, &head.chars().take(12).collect::<String>(), &dc.chars().take(12).collect::<String>())); }
            }
        }
    }
    out
}

/// Human/Builder-facing gate summary; starts with a real `VERDICT: PASS|FAIL` line
/// so existing UI badges keep working.
/// Whether this workflow's Tester stage must do real E2E (dev / standard / diagnose / legacy).
pub fn require_e2e_workflow(wfid: &str) -> bool { wfid.is_empty() || wfid == "standard" || wfid == "dev" || wfid == "diagnose" }

/// Whether a workflow lets the user waive the E2E gate. Only the diagnose lane is
/// non-waivable among the E2E workflows: its regression acceptance always runs real
/// E2E after a confirmed fix. Workflows that never require E2E (review/doc/answer/
/// ops_write) have nothing to waive.
pub fn e2e_waiver_allowed(wfid: &str) -> bool { matches!(wfid, "" | "standard" | "dev") }

/// True when the user explicitly waived the dev/standard E2E gate for this task
/// (recorded on tasks.e2e_waived with the user's wording + timestamp).
pub fn task_e2e_waived(task: &Value) -> bool {
    task.get("e2e_waived").and_then(|v| v.as_i64()).unwrap_or(0) != 0
}

/// E2E is required only when the workflow asks for it AND the user did not waive it.
/// `diagnose` ignores `e2e_waived`: its E2E gate cannot be waived.
pub fn task_requires_e2e(task: &Value) -> bool {
    let wfid = task.get("workflow").and_then(|v| v.as_str()).unwrap_or("");
    require_e2e_workflow(wfid) && (!task_e2e_waived(task) || !e2e_waiver_allowed(wfid))
}

/// Natural-language E2E waiver intent (the user may answer an
/// escalation with e.g. "这个任务不需要e2e", "豁免 E2E", "E2E 不用做，直接交付").
/// Deliberately conservative: requires an E2E/端到端 mention plus a waive/negation token,
/// and rejects double-negations such as "不要跳过 e2e".
pub fn is_e2e_waiver_text(text: &str) -> bool {
    let lower_raw = text.to_lowercase();
    // Task codes (PUCK-6 / T-1234 / PUCK-9-1 …) are addressing noise, not extra instructions.
    let lower = regex::Regex::new(r"(?i)\b[a-z]{1,8}[-_]?\d+(?:[-_]\d+)?\b").map(|re| re.replace_all(&lower_raw, " ").to_string()).unwrap_or(lower_raw);
    // A question / conditional request is not an explicit waiver; nor is a message that
    // mixes the waiver with an additional change request (e.g. "不需要E2E，但请补 region-b 数据").
    if lower.contains('?') || lower.contains('？') || lower.contains("吗") { return false; }
    for extra in ["但", "不过", "另外", "请补", "补充", "修改", "还要", "还需", "仍需", "同时", "并且", "然后", "记得", "需要补", "请继续", "继续修", "重新做"] {
        if lower.contains(extra) { return false; }
    }
    let compact: String = lower.chars().filter(|c| {
        !c.is_whitespace() && !matches!(c, '，' | ',' | '。' | '.' | '；' | ';' | '！' | '!' | '、' | ':' | '：' | '（' | '）' | '(' | ')' | '"' | '“' | '”' | '`' | '*' | '~' | '～')
    }).collect();
    let mentions_e2e = compact.contains("e2e") || compact.contains("端到端");
    if !mentions_e2e { return false; }
    // Ignore only E2E-related/waiver filler English tokens; other ASCII words mean the
    // message is about something else (e.g. "E2E 不需要 mock" is not "no E2E").
    let mut ascii_rest: String = compact.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    for w in ["e2e", "waived", "waive", "skip", "okay", "needed", "required", "none", "not", "ok", "no"] {
        ascii_rest = ascii_rest.replace(w, "");
    }
    if !ascii_rest.is_empty() { return false; }
    // Double negation / explicit rejection of a waiver is NOT a waiver.
    for neg in ["不要跳过", "不能跳过", "别跳过", "不豁免", "不能豁免", "不要豁免", "不能不做", "不要免", "不能免", "必须做", "还是要做", "还是得做", "需要补", "请补"] {
        if compact.contains(neg) { return false; }
    }
    for w in ["豁免", "跳过", "免掉", "免除", "免测", "免做", "不做", "不要求", "不需要", "不用", "无需", "不要", "别做", "不必", "可省", "省略", "不适用", "不涉及", "不是必须", "不必须"] {
        if compact.contains(w) { return true; }
    }
    false
}

/// Tester gate for a task whose E2E requirement was explicitly waived by the user.
/// A real report (if one exists) still governs; otherwise the Tester's text verdict is
/// honoured without demanding puck.verify.json / verification/report.json.
pub fn gate_after_tester_waived(workspace: &str, started_at_ms: i64, text_pass: bool, text_explicit: bool) -> Value {
    let report = Path::new(workspace).join(REPORT_REL);
    let fresh_report = report.exists() && fs::metadata(&report).ok().and_then(|m| m.modified().ok()).map(ms_of).map(|m| m + 1000 >= started_at_ms).unwrap_or(true);
    if fresh_report {
        let mut g = evaluate_report(workspace, Some(started_at_ms));
        g["source"] = json!("report");
        g["waived"] = json!(true);
        return g;
    }
    json!({
        "exists": false, "valid": true, "pass": text_pass, "verdict": if text_pass { "PASS" } else { "FAIL" },
        "source": "verdict-text", "explicit": text_explicit, "errors": [], "counts": Value::Null,
        "failures": [], "summary": "", "report": Value::Null, "waived": true
    })
}

/// AI environment analysis record required for E2E: which services/dependencies are
/// needed, how to start them, how test data is isolated. Written by Tester after
/// `./puck-verify scan` (or after reading repos).
pub fn env_plan_problems(workspace: &str) -> Vec<String> {
    let p = Path::new(workspace).join("verification").join("e2e").join("ENVIRONMENT.md");
    match fs::read_to_string(&p) {
        Ok(t) if t.trim().chars().count() >= 40 => vec![],
        Ok(t) if !t.trim().is_empty() => vec!["verification/e2e/ENVIRONMENT.md 太短：请写清仓库分析、需要启动哪些服务/依赖、如何启动、测试数据与隔离方案".to_string()],
        _ => vec!["缺少环境分析记录 verification/e2e/ENVIRONMENT.md：先运行 `./puck-verify scan` 分析仓库，再写清需要启动哪些服务/依赖、启动方式、测试数据与隔离方案（AI 自行决定 env，不是只写脚本）".to_string()],
    }
}

/// Platform-attested interaction proof: the Tester round must have a passed
/// `./puck-verify test` run started in this round, and report.json must link to
/// that run (environment.envId + run log in checks[].evidence). A Tester-written
/// report without an actual platform-run test cannot pass the gate.
pub fn fresh_run_problems(conn: &rusqlite::Connection, task_id: &str, workspace: &str, min_started_at: i64) -> Vec<String> {
    let runs = q(conn, "SELECT * FROM verify_runs WHERE task_id=? AND started_at>=? ORDER BY started_at DESC", &[&task_id, &min_started_at]);
    let Some(latest) = runs.first() else {
        return vec!["本轮还没有通过 `./puck-verify test` 实际执行的 E2E 测试记录（verify_runs 为空）；只写 report/手工单独跑脚本不算 Tester 交互验证——请先 ./puck-verify up，再运行 ./puck-verify test 直到 exit 0".to_string()];
    };
    let run_id = s(latest, "id");
    let status = s(latest, "status");
    if status != "passed" {
        return vec![format!("本轮最近一次 E2E 测试运行未通过（run={} status={}）；请修复/重跑 ./puck-verify test 直到 passed，再写 report.json", run_id, status)];
    }
    let env_id = s(latest, "env_id");
    let log_path = s(latest, "log_path");
    let mut out: Vec<String> = vec![];
    let report: Value = fs::read_to_string(Path::new(workspace).join(REPORT_REL)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let env_in_report = report.pointer("/environment/envId").and_then(|v| v.as_str()).unwrap_or("");
    if env_in_report != env_id {
        out.push(format!("report.json environment.envId（{}）必须等于本轮通过测试的环境 {}；请把 report.environment 指向本轮真实跑过的环境", if env_in_report.is_empty() { "缺失" } else { env_in_report }, env_id));
    }
    let run_in_report = report.pointer("/environment/runId").and_then(|v| v.as_str()).unwrap_or("");
    if !run_in_report.is_empty() && run_in_report != run_id {
        out.push(format!("report.json environment.runId={} 与本轮通过的测试 {} 不一致", run_in_report, run_id));
    }
    let ev_has_run = report.get("checks").and_then(|v| v.as_array()).map(|arr| arr.iter().any(|c| c.get("evidence").and_then(|v| v.as_array()).map(|evs| evs.iter().any(|e| { let x = e.as_str().unwrap_or(""); x == log_path || x == run_id })).unwrap_or(false))).unwrap_or(false);
    if !ev_has_run {
        out.push(format!("report.json 的 checks[].evidence 必须引用本轮通过的测试日志 {}（或 runId {}）——证明报告结论来自本次真实运行", log_path, run_id));
    }
    if !Path::new(workspace).join(&log_path).is_file() {
        out.push(format!("本轮测试日志文件不存在：{}", log_path));
    }
    out
}

/// Apply E2E attestation on top of a passing report gate. Keeps non-passing gates untouched.
pub fn apply_e2e_attestation(gate: Value, conn: &rusqlite::Connection, task_id: &str, workspace: &str, min_started_at: i64) -> Value {
    if gate.get("pass").and_then(|v| v.as_bool()).unwrap_or(false) != true { return gate; }
    let mut errs = env_plan_problems(workspace);
    errs.extend(fresh_run_problems(conn, task_id, workspace, min_started_at));
    if errs.is_empty() { return gate; }
    let mut fail = gate_errors("FAIL", errs);
    fail["source"] = json!("e2e-attestation-missing");
    fail["summary"] = json!("E2E 交互验证未被平台实跑记录证明（需 ENVIRONMENT.md + 本轮 passed 的 ./puck-verify test）");
    fail
}

/// Tester gate used by the stage engine: report gate + (for dev/standard) E2E plan +
/// platform-attested fresh test run + frontend browser checks.
pub fn gate_after_tester_attested(conn: &rusqlite::Connection, task_id: &str, workspace: &str, started_at_ms: i64, text_pass: bool, text_explicit: bool, require_e2e: bool, require_browser_e2e: bool) -> Value {
    let g = gate_after_tester_ex(workspace, started_at_ms, text_pass, text_explicit, require_e2e, require_browser_e2e);
    if require_e2e { apply_e2e_attestation(g, conn, task_id, workspace, started_at_ms) } else { g }
}

pub fn gate_feedback(gate: &Value) -> String {
    let pass = gate.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
    let verdict = s(gate, "verdict");
    let mut lines: Vec<String> = vec![format!("VERDICT: {}", if pass { "PASS" } else { "FAIL" })];
    let counts = gate.get("counts");
    if pass {
        let nreq = counts.and_then(|c| c.get("requirements")).and_then(|v| v.as_i64()).unwrap_or(0);
        let n = counts.and_then(|c| c.get("checks")).and_then(|v| v.as_i64()).unwrap_or(0);
        let ev = counts.and_then(|c| c.get("evidence")).and_then(|v| v.as_i64()).unwrap_or(0);
        lines.push(format!("Tester 端到端验收：PASS（{} 条验收项 / {} 个检查点全部通过，{} 份证据）", nreq, n, ev));
        let sm = s(gate, "summary");
        if !sm.is_empty() { lines.push(sm); }
    } else {
        if verdict == "BLOCKED" { lines.push("Tester 端到端验收：BLOCKED（环境或外部依赖阻塞，未完成验证）".into()); }
        else { lines.push("Tester 端到端验收：FAIL".into()); }
        if let Some(errs) = gate.get("errors").and_then(|v| v.as_array()) {
            if !errs.is_empty() {
                lines.push("报告/门禁问题：".into());
                for e in errs.iter().filter_map(|x| x.as_str()).take(20) { lines.push(format!("- {}", e)); }
            }
        }
        if let Some(fs) = gate.get("failures").and_then(|v| v.as_array()) {
            if !fs.is_empty() {
                lines.push("未通过项：".into());
                for f in fs.iter().take(30) {
                    let id = s(f, "id"); let title = s(f, "title"); let res = s(f, "result"); let detail = s(f, "detail");
                    let mut line = format!("- [{}] {}", id, if title.is_empty() { "(无标题)" } else { &title });
                    line.push_str(&format!(" → {}", res));
                    lines.push(line);
                    if !detail.is_empty() { lines.push(format!("  {}", detail)); }
                    if let Some(reqs) = f.get("requirements").and_then(|v| v.as_array()) {
                        for r in reqs.iter().take(3) { lines.push(format!("  验收项 {}：{}", s(r, "id"), s(r, "text"))); }
                    }
                    if let Some(evs) = f.get("evidence").and_then(|v| v.as_array()) {
                        let list: Vec<String> = evs.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect();
                        if !list.is_empty() { lines.push(format!("  证据：{}", list.join(", "))); }
                    }
                }
            }
        }
        lines.push("请修复后重新执行验证并更新 verification/report.json。".into());
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// DB row helpers
// ---------------------------------------------------------------------------

fn env_public(row: &Value) -> Value {
    let ports = parse_json_field(row.get("ports")).unwrap_or_else(|| json!({}));
    let services = parse_json_field(row.get("services")).unwrap_or_else(|| json!([]));
    let err = s(row, "error");
    json!({
        "id": s(row, "id"), "taskId": s(row, "task_id"), "profilePath": s(row, "profile_path"), "root": s(row, "root"),
        "status": s(row, "status"), "baseUrl": s(row, "base_url"), "ports": ports, "services": services,
        "compose": parse_json_field(row.get("compose")).filter(|v| !v.is_null()),
        "remote": parse_json_field(row.get("remote")).filter(|v| !v.is_null()),
        "error": if err.is_empty() { Value::Null } else { json!(err) },
        "createdAt": row.get("created_at").cloned().unwrap_or(Value::Null),
        "updatedAt": row.get("updated_at").cloned().unwrap_or(Value::Null),
        "stoppedAt": row.get("stopped_at").cloned().unwrap_or(Value::Null)
    })
}

fn run_public(row: &Value) -> Value {
    let err = s(row, "error");
    json!({
        "id": s(row, "id"), "taskId": s(row, "task_id"), "envId": s(row, "env_id"), "status": s(row, "status"),
        "command": s(row, "command"), "logPath": s(row, "log_path"),
        "exitCode": row.get("exit_code").cloned().unwrap_or(Value::Null),
        "error": if err.is_empty() { Value::Null } else { json!(err) },
        "startedAt": row.get("started_at").cloned().unwrap_or(Value::Null),
        "endedAt": row.get("ended_at").cloned().unwrap_or(Value::Null)
    })
}

pub fn task_verify_state(state: &AppState, id_or_code: &str) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
    let tid = task_id(&task);
    let ws = s(&task, "workspace");
    let envs: Vec<Value> = q(&conn, "SELECT * FROM verify_envs WHERE task_id=? ORDER BY created_at DESC LIMIT 20", &[&tid]).iter().map(env_public).collect();
    let runs: Vec<Value> = q(&conn, "SELECT * FROM verify_runs WHERE task_id=? ORDER BY started_at DESC LIMIT 20", &[&tid]).iter().map(run_public).collect();
    // Same freshness rule as the pipeline gate: a report older than the latest Tester round is stale.
    let last_tester_at: Option<i64> = q1(&conn, "SELECT started_at FROM runs WHERE task_id=? AND role='tester' ORDER BY started_at DESC LIMIT 1", &[&tid]).and_then(|r| r.get("started_at").and_then(|v| v.as_i64()));
    let mut report = report_state(&ws, last_tester_at);
    let wfid = s(&task, "workflow");
    let wf_requires_e2e = require_e2e_workflow(&wfid);
    // diagnose cannot be waived: an old `e2e_waived` row is ignored for it.
    let waived = task_e2e_waived(&task) && e2e_waiver_allowed(&wfid);
    let require_e2e = task_requires_e2e(&task);
    if require_e2e && has_profile(&ws) {
        if let Some(lt) = last_tester_at {
            if let Some(gate) = report.get("gate").cloned() {
                if gate.is_object() { report["gate"] = apply_e2e_attestation(gate, &conn, &tid, &ws, lt); }
            }
        }
    }
    if waived {
        if let Some(g) = report.get_mut("gate").and_then(|v| v.as_object_mut()) {
            g.insert("waived".into(), json!(true));
        }
    }
    let waiver_reason = task.get("e2e_waiver_reason").cloned().unwrap_or(Value::Null);
    let waived_at = task.get("e2e_waived_at").cloned().unwrap_or(Value::Null);
    drop(conn);
    // Archived tasks are read-only records: their workspace may have had `repos/` reclaimed,
    // and a plain GET must never write tooling back into that frozen workspace.
    if s(&task, "status") != "archived" && !ws.trim().is_empty() { let gid = { let g = s(&task, "group_id"); if g.is_empty() { "default".to_string() } else { g } }; write_workspace_tooling(&ws, &task_code(&task), &state.cfg.public_base_url, &gid); }
    let active = envs.iter().find(|e| matches!(s(e, "status").as_str(), "ready" | "starting" | "degraded")).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "taskId": tid, "taskCode": task_code(&task), "workspace": ws,
        "profile": profile_state(&ws),
        "envs": envs, "runs": runs, "activeEnv": active,
        "lastTesterRunAt": last_tester_at,
        "report": report,
        "e2e": {
            "required": wf_requires_e2e,
            "waived": waived,
            "waiverReason": waiver_reason,
            "waivedAt": waived_at
        },
    }))
}

// Active verify-run process groups (run_id -> pid). Used by stop_env to cancel an in-flight test.
fn run_pid_map() -> &'static StdMutex<HashMap<String, u32>> {
    static M: OnceLock<StdMutex<HashMap<String, u32>>> = OnceLock::new();
    M.get_or_init(|| StdMutex::new(HashMap::new()))
}
fn run_pid_set(id: &str, pid: u32) { if let Ok(mut m) = run_pid_map().lock() { m.insert(id.to_string(), pid); } }
fn run_pid_clear(id: &str) { if let Ok(mut m) = run_pid_map().lock() { m.remove(id); } }
fn run_pid_of(id: &str) -> Option<u32> { run_pid_map().lock().ok().and_then(|m| m.get(id).copied()) }

// ---------------------------------------------------------------------------
// Environment lifecycle
// ---------------------------------------------------------------------------

fn parse_services(row: &Value) -> Vec<Value> {
    parse_json_field(row.get("services")).and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn parse_ports(row: &Value) -> HashMap<String, u16> {
    let mut out = HashMap::new();
    if let Some(o) = parse_json_field(row.get("ports")).and_then(|v| v.as_object().cloned()) {
        for (k, v) in o { if let Some(n) = v.as_u64() { if n > 0 && n <= 65535 { out.insert(k, n as u16); } } }
    }
    out
}

fn env_row(conn: &rusqlite::Connection, env_id: &str) -> Option<Value> { q1(conn, "SELECT * FROM verify_envs WHERE id=?", &[&env_id]) }

fn update_service(state: &AppState, env_id: &str, name: &str, patch: &Value) {
    let conn = state.db.lock().unwrap();
    let Some(row) = env_row(&conn, env_id) else { return; };
    let mut svcs = parse_json_field(row.get("services")).unwrap_or_else(|| json!([]));
    if let Some(arr) = svcs.as_array_mut() {
        for svc in arr.iter_mut() {
            if svc.get("name").and_then(|v| v.as_str()) == Some(name) {
                if let (Some(o), Some(p)) = (svc.as_object_mut(), patch.as_object()) {
                    for (k, v) in p { o.insert(k.clone(), v.clone()); }
                }
            }
        }
    }
    let _ = conn.execute("UPDATE verify_envs SET services=?, updated_at=? WHERE id=?", rusqlite::params![svcs.to_string(), now_ms(), env_id]);
}

fn set_env_status(conn: &rusqlite::Connection, env_id: &str, status: &str, error: Option<&str>) {
    let _ = conn.execute("UPDATE verify_envs SET status=?, error=?, updated_at=? WHERE id=?",
        rusqlite::params![status, error, now_ms(), env_id]);
}

async fn terminate_pids(pids: &[u32]) {
    enum Sig { Term, Kill }
    for sig in [Sig::Term, Sig::Kill] {
        for pid in pids {
            if *pid == 0 { continue; }
            let flag = match sig { Sig::Term => "TERM", Sig::Kill => "KILL" };
            let script = format!("kill -{} -- -{} 2>/dev/null || kill -{} {} 2>/dev/null || true", flag, pid, flag, pid);
            let _ = Command::new("bash").arg("-c").arg(script).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
        }
        if matches!(sig, Sig::Term) { tokio::time::sleep(Duration::from_millis(300)).await; }
    }
}

async fn terminate_env_pids(state: &AppState, env_id: &str) -> Vec<u32> {
    let pids: Vec<u32> = {
        let conn = state.db.lock().unwrap();
        match env_row(&conn, env_id) {
            Some(row) => parse_services(&row).iter().filter_map(|sv| sv.get("pid").and_then(|v| v.as_u64()).map(|n| n as u32)).collect(),
            None => vec![],
        }
    };
    terminate_pids(&pids).await;
    pids
}

static START_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn start_env(state: &AppState, id_or_code: &str) -> Result<Value, String> {
    // Serialize environment starts: two quick clicks / CLI calls must not create competing envs.
    let _start_guard = START_LOCK.lock().await;
    let (tid, ws) = {
        let conn = state.db.lock().unwrap();
        let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
        if s(&task, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不可再启动验证环境或继续执行".into()); }
        (task_id(&task), s(&task, "workspace"))
    };
    if ws.trim().is_empty() { return Err("任务工作区尚未创建，无法启动验证环境".into()); }
    let prof = load_profile(&ws)?.ok_or_else(|| "未找到 puck.verify.json；请先在任务工作区根目录（当前目录）编写验证配置".to_string())?;
    { let conn = state.db.lock().unwrap();
      if q1(&conn, "SELECT id FROM verify_envs WHERE task_id=? AND status='starting' LIMIT 1", &[&tid]).is_some() {
          return Err("已有验证环境正在启动，请等待其就绪/失败，或先停止该环境".into());
      }
    }

    // Stop previous environments of this task first (best effort), to avoid orphan processes / port clashes.
    let old_ids: Vec<String> = { let conn = state.db.lock().unwrap(); q(&conn, "SELECT id FROM verify_envs WHERE task_id=? AND status IN ('starting','ready','degraded')", &[&tid]).iter().map(|r| s(r, "id")).collect() };
    for old in old_ids { let _ = stop_env(state, id_or_code, &old).await; }

    // Remote E2E (deploy gate): the environment already exists at a human-confirmed URL.
    // No local processes/ports; create a ready env row so runs/logs/report attestation work
    // exactly like local ones (PUCK_VERIFY_BASE_URL points at the remote URL).
    if let Some(rc) = &prof.remote {
        let env_id = new_id("venv");
        let ts = now_ms();
        let remote_meta = json!({"mode": "remote", "baseUrl": rc.base_url, "commits": rc.commits});
        {
            let conn = state.db.lock().unwrap();
            conn.execute("INSERT INTO verify_envs(id, task_id, profile_path, root, status, base_url, ports, services, remote, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params![env_id, tid, prof.rel, prof.root_rel, "ready", rc.base_url, "{}", "[]", remote_meta.to_string(), ts, ts]).map_err(|e| e.to_string())?;
            add_event(&conn, &tid, "verify_env_ready", &format!("远程验收环境就绪（{}）", rc.base_url), Some(json!({"envId": env_id, "baseUrl": rc.base_url, "driver": "remote"})));
            touch_task(&conn, &tid);
        }
        let row = { let conn = state.db.lock().unwrap(); env_row(&conn, &env_id).ok_or("验证环境记录创建失败")? };
        return Ok(env_public(&row));
    }

    let mut ports: HashMap<String, u16> = HashMap::new();
    for svc in &prof.services {
        let p = match svc.port {
            Some(p) => p,
            None => {
                let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| format!("分配空闲端口失败：{}", e))?;
                let p = l.local_addr().map_err(|e| e.to_string())?.port();
                drop(l);
                p
            }
        };
        ports.insert(svc.name.clone(), p);
    }
    let base_name = base_service_name(&prof, &ports);
    let base_url = base_name.as_ref().and_then(|n| ports.get(n)).map(|p| service_url(*p)).unwrap_or_default();
    let env_id = new_id("venv");
    let ts = now_ms();
    let overlay_for_meta = make_env_overlay(&prof, &ports, base_name.as_deref(), &env_id, &ws);
    // Compose stack metadata is persisted on the env row so down/logs/startup cleanup can
    // tear down Docker containers + volumes even after the platform restarts.
    let compose_meta: Option<Value> = prof.compose.as_ref().map(|cfg| {
        let project = compose_project_name(cfg, &ports, base_name.as_deref(), &env_id);
        let mut em = serde_json::Map::new();
        for (k, v) in &overlay_for_meta { em.insert(k.clone(), Value::String(v.clone())); }
        json!({"file": cfg.file, "project": project, "cwd": prof.root.to_string_lossy().to_string(), "env": Value::Object(em)})
    });
    let ports_json: Value = Value::Object(ports.iter().map(|(k, v)| (k.clone(), json!(v))).collect());
    let driver = if prof.compose.is_some() { "compose" } else { "process" };
    let services_json: Vec<Value> = prof.services.iter().map(|sv| json!({
        "name": sv.name, "port": ports.get(&sv.name).copied().unwrap_or(0), "pid": Value::Null,
        "status": "pending", "command": if prof.compose.is_some() { "docker compose".to_string() } else { sv.command.clone() },
        "driver": driver, "cwd": sv.cwd,
        "log": format!("verification/evidence/envs/{}/{}.log", env_id, sv.name),
        "exitCode": Value::Null, "readyAt": Value::Null
    })).collect();
    {
        let conn = state.db.lock().unwrap();
        conn.execute("INSERT INTO verify_envs(id, task_id, profile_path, root, status, base_url, ports, services, compose, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![env_id, tid, prof.rel, prof.root_rel, "starting", base_url, ports_json.to_string(), Value::Array(services_json).to_string(), compose_meta.map(|v| v.to_string()), ts, ts]).map_err(|e| e.to_string())?;
    }
    let st = state.clone(); let eid = env_id.clone();
    tokio::spawn(async move {
        if let Err(e) = run_start_env(&st, &eid).await {
            fail_env(&st, &eid, &e).await;
        }
    });
    let conn = state.db.lock().unwrap();
    let row = env_row(&conn, &env_id).ok_or("验证环境记录创建失败")?;
    Ok(env_public(&row))
}

async fn fail_env(state: &AppState, env_id: &str, err: &str) {
    {
        let conn = state.db.lock().unwrap();
        if let Some(row) = env_row(&conn, env_id) {
            let st = s(&row, "status");
            if st == "stopped" || st == "interrupted" { return; }
        }
    }
    let pids = terminate_env_pids(state, env_id).await;
    let _ = pids;
    let conn = state.db.lock().unwrap();
    set_env_status(&conn, env_id, "failed", Some(err));
    let _ = conn.execute("UPDATE verify_envs SET stopped_at=COALESCE(stopped_at, ?) WHERE id=?", rusqlite::params![now_ms(), env_id]);
    let row = env_row(&conn, env_id);
    if let Some(row) = row {
        let mut svcs = parse_json_field(row.get("services")).unwrap_or_else(|| json!([]));
        if let Some(arr) = svcs.as_array_mut() {
            for sv in arr { if sv.get("status").and_then(|v| v.as_str()) != Some("ready") { sv["status"] = json!("failed"); } }
        }
        let _ = conn.execute("UPDATE verify_envs SET services=? WHERE id=?", rusqlite::params![svcs.to_string(), env_id]);
        add_event(&conn, &s(&row, "task_id"), "verify_env_failed", &format!("验证环境启动失败：{}", err.chars().take(300).collect::<String>()), Some(json!({"envId": env_id})));
    }
}

async fn http_ready(url: &str) -> bool {
    match reqwest::Client::builder().timeout(Duration::from_millis(1500)).no_proxy().build() {
        Ok(c) => match c.get(url).send().await {
            Ok(r) => r.status().as_u16() < 500,
            Err(_) => false,
        },
        Err(_) => false,
    }
}

fn ready_url(spec: &str, port: u16) -> String {
    if spec.starts_with("http://") || spec.starts_with("https://") { spec.to_string() }
    else if spec.starts_with('/') { format!("http://127.0.0.1:{}{}", port, spec) }
    else { format!("http://127.0.0.1:{}/{}", port, spec) }
}

async fn wait_ready(child: &mut Child, port: u16, ready: Option<&str>, timeout_sec: u64) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_sec.max(1));
    let mut last_note = String::new();
    loop {
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("服务进程提前退出（exit {}）", st.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into())));
        }
        let ok = match ready {
            Some(spec) if !spec.trim().is_empty() => http_ready(&ready_url(spec, port)).await,
            _ => matches!(tokio::time::timeout(Duration::from_millis(600), tokio::net::TcpStream::connect(("127.0.0.1", port))).await, Ok(Ok(_))),
        };
        if ok { return Ok(()); }
        if tokio::time::Instant::now() >= deadline {
            last_note = match ready { Some(spec) => format!("就绪检查超时：{}", ready_url(spec, port)), None => format!("端口 {} 未就绪", port) };
            return Err(format!("{}（{} 秒）", last_note, timeout_sec));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn current_env_status(state: &AppState, env_id: &str) -> String {
    let conn = state.db.lock().unwrap();
    env_row(&conn, env_id).map(|r| s(&r, "status")).unwrap_or_default()
}

async fn abort_children(children: &mut Vec<Child>) {
    let pids: Vec<u32> = children.iter().filter_map(|c| c.id()).collect();
    terminate_pids(&pids).await;
    for c in children.iter_mut() { let _ = c.start_kill(); }
    for c in children.iter_mut() { let _ = tokio::time::timeout(Duration::from_secs(2), c.wait()).await; }
}

// ---------------------------------------------------------------------------
// Docker Compose closed-loop environments
// ---------------------------------------------------------------------------

fn shq(s: &str) -> String { format!("'{}'", s.replace('\'', "'\\''")) }

fn compose_project_name(cfg: &ComposeCfg, ports: &HashMap<String, u16>, base: Option<&str>, env_id: &str) -> String {
    let raw = cfg.project.as_deref().unwrap_or("puck-e2e");
    let expanded = expand(raw, ports, base, env_id);
    let full = if raw.contains("{{envId}}") { expanded } else { format!("{}-{}", expanded, env_id) };
    let mut out: String = full.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' }).collect();
    while out.starts_with('-') { out.remove(0); }
    if out.is_empty() { out = format!("puck-{}", env_id); }
    out
}

fn compose_meta_from_row(row: &Value) -> Option<Value> {
    parse_json_field(row.get("compose")).filter(|v| v.is_object())
}

fn compose_meta_env(meta: &Value) -> Vec<(String, String)> {
    meta.get("env").and_then(|v| v.as_object()).map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|x| (k.clone(), x.to_string()))).collect()).unwrap_or_default()
}

fn compose_cmd(meta: &Value, sub: &str) -> String {
    let project = s(meta, "project");
    let file = s(meta, "file");
    format!("docker compose -p {} -f {} {}", shq(&project), shq(&file), sub)
}

fn compose_log_rel(env_id: &str) -> String { format!("verification/evidence/envs/{}/compose.log", env_id) }

fn compose_service_logs(meta: &Value, service: &str, tail: usize) -> String {
    let cwd = s(meta, "cwd");
    let project = s(meta, "project");
    let file = s(meta, "file");
    let mut cmd = StdCommand::new("docker");
    cmd.args(["compose", "-p", &project, "-f", &file, "logs", "--no-color", "--tail", &tail.to_string(), service]);
    if !cwd.is_empty() { cmd.current_dir(&cwd); }
    for (k, v) in compose_meta_env(meta) { cmd.env(k, v); }
    match cmd.output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        Ok(o) => format!("docker compose logs 失败：{}\n{}", o.status, String::from_utf8_lossy(&o.stderr)),
        Err(e) => format!("docker compose logs 执行失败：{}", e),
    }
}

async fn compose_down_meta(meta: &Value, log_abs: &Path) {
    let cwd = s(meta, "cwd");
    let cmd = compose_cmd(meta, "down -v --remove-orphans");
    append_log(log_abs, &format!("\n----- compose down -----\n$ {}\n", cmd));
    let _ = run_shell(&cmd, Path::new(&cwd), &compose_meta_env(meta), log_abs, 90, None).await;
}

/// Tear down the compose stack recorded on this env (used by stop_env / startup cleanup / failure).
pub async fn compose_down_for_env(state: &AppState, env_id: &str) {
    let row = { let conn = state.db.lock().unwrap(); env_row(&conn, env_id) };
    let Some(row) = row else { return; };
    let Some(meta) = compose_meta_from_row(&row) else { return; };
    let ws = { let conn = state.db.lock().unwrap(); get_task(&conn, &s(&row, "task_id")).map(|t| s(&t, "workspace")).unwrap_or_default() };
    let log_abs = if ws.is_empty() { std::env::temp_dir().join("puck-compose-down.log") } else { Path::new(&ws).join(compose_log_rel(env_id)) };
    compose_down_meta(&meta, &log_abs).await;
}

async fn wait_ready_compose(state: &AppState, env_id: &str, port: u16, ready: Option<&str>, timeout_sec: u64) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_sec.max(1));
    loop {
        let st = current_env_status(state, env_id);
        if st != "starting" { return Err(format!("验证环境状态变为 {}（启动被取消或失败）", if st.is_empty() { "unknown".into() } else { st })); }
        let ok = match ready {
            Some(spec) if !spec.trim().is_empty() => http_ready(&ready_url(spec, port)).await,
            _ => matches!(tokio::time::timeout(Duration::from_millis(600), tokio::net::TcpStream::connect(("127.0.0.1", port))).await, Ok(Ok(_))),
        };
        if ok { return Ok(()); }
        if tokio::time::Instant::now() >= deadline {
            let note = match ready { Some(spec) => format!("就绪检查超时：{}", ready_url(spec, port)), None => format!("端口 {} 未就绪", port) };
            return Err(format!("{}（{} 秒）", note, timeout_sec));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn run_start_compose(state: &AppState, env_id: &str, tid: &str, ws: &str, prof: &Profile, ports: &HashMap<String, u16>, base: Option<&str>, overlay: &[(String, String)]) -> Result<(), String> {
    let cfg = prof.compose.as_ref().ok_or("内部错误：缺少 compose 配置")?;
    let row = { let conn = state.db.lock().unwrap(); env_row(&conn, env_id).ok_or("验证环境记录不存在")? };
    let meta = compose_meta_from_row(&row).ok_or("验证环境缺少 compose 元数据")?;
    let env_dir = Path::new(ws).join("verification").join("evidence").join("envs").join(env_id);
    fs::create_dir_all(&env_dir).map_err(|e| format!("创建环境日志目录失败：{}", e))?;
    let log_abs = Path::new(ws).join(compose_log_rel(env_id));
    let _ = fs::write(&log_abs, format!("===== puck-compose env {} =====\nproject={}\nfile={}\n\n", env_id, s(&meta, "project"), s(&meta, "file")));

    // Run `docker compose up -d`; stdout/stderr go to compose.log (also copied to evidence).
    let up_cmd = compose_cmd(&meta, "up -d --remove-orphans");
    append_log(&log_abs, &format!("$ {}\n", up_cmd));
    let cwd_str = s(&meta, "cwd");
    let cwd = Path::new(&cwd_str);
    match run_shell(&up_cmd, cwd, &compose_meta_env(&meta), &log_abs, cfg.up_timeout_sec, None).await {
        Ok(Some(0)) => {}
        Ok(Some(code)) => {
            let tail = read_tail_lines(&log_abs, 25);
            let _ = compose_down_meta(&meta, &log_abs).await;
            return Err(format!("docker compose up 失败（exit {}）\n--- compose 日志尾部 ---\n{}", code, tail));
        }
        Ok(None) => { let _ = compose_down_meta(&meta, &log_abs).await; return Err("docker compose up 被信号终止".into()); }
        Err(e) => { let _ = compose_down_meta(&meta, &log_abs).await; return Err(format!("docker compose up 失败：{}", e)); }
    }

    for svc in &prof.services { update_service(state, env_id, &svc.name, &json!({"status": "starting"})); }

    for svc in &prof.services {
        let port = *ports.get(&svc.name).unwrap_or(&0);
        let ready_spec = svc.ready.as_deref().map(|r| expand(r, ports, Some(&svc.name), env_id));
        match wait_ready_compose(state, env_id, port, ready_spec.as_deref(), svc.ready_timeout_sec).await {
            Ok(()) => {
                update_service(state, env_id, &svc.name, &json!({"status": "ready", "readyAt": now_ms()}));
                let logs = compose_service_logs(&meta, &svc.name, 300);
                if !logs.is_empty() {
                    let _ = fs::write(env_dir.join(format!("{}.log", svc.name)), logs);
                }
            }
            Err(e) => {
                let tail = compose_service_logs(&meta, &svc.name, 40);
                let msg = format!("服务 {} 未就绪：{}{}", svc.name, e, if tail.trim().is_empty() { String::new() } else { format!("\n--- compose 服务日志尾部 ---\n{}", tail) });
                let _ = compose_down_meta(&meta, &log_abs).await;
                return Err(msg);
            }
        }
    }

    let applied = { let conn = state.db.lock().unwrap();
        let n = conn.execute("UPDATE verify_envs SET status='ready', error=NULL, updated_at=? WHERE id=? AND status='starting'", rusqlite::params![now_ms(), env_id]).unwrap_or(0);
        if n > 0 { add_event(&conn, tid, "verify_env_ready", &format!("验证环境就绪（compose · {} 个服务）", prof.services.len()), Some(json!({"envId": env_id, "baseUrl": s(&row, "base_url"), "driver": "compose"}))); }
        n
    };
    if applied == 0 { compose_down_for_env(state, env_id).await; }
    Ok(())
}

async fn run_start_env(state: &AppState, env_id: &str) -> Result<(), String> {
    let row = { let conn = state.db.lock().unwrap(); env_row(&conn, env_id).ok_or("验证环境记录不存在")? };
    if s(&row, "status") != "starting" { return Ok(()); }
    let tid = s(&row, "task_id");
    let ws = { let conn = state.db.lock().unwrap(); get_task(&conn, &tid).map(|t| s(&t, "workspace")).ok_or("任务不存在")? };
    let prof = load_profile(&ws)?.ok_or("puck.verify.json 已不存在")?;
    let ports = parse_ports(&row);
    let base = base_service_name(&prof, &ports);
    let overlay = make_env_overlay(&prof, &ports, base.as_deref(), env_id, &ws);
    let env_dir = Path::new(&ws).join("verification").join("evidence").join("envs").join(env_id);
    fs::create_dir_all(&env_dir).map_err(|e| format!("创建环境日志目录失败：{}", e))?;

    if prof.compose.is_some() {
        return run_start_compose(state, env_id, &tid, &ws, &prof, &ports, base.as_deref(), &overlay).await;
    }

    let mut children: Vec<Child> = Vec::new();
    for svc in &prof.services {
        // stop_env may race with startup: re-check before spawning every service.
        if current_env_status(state, env_id) != "starting" { abort_children(&mut children).await; return Ok(()); }
        let port = *ports.get(&svc.name).ok_or_else(|| format!("服务 {} 没有分配端口", svc.name))?;
        let log_rel = format!("verification/evidence/envs/{}/{}.log", env_id, svc.name);
        let log_abs = Path::new(&ws).join(&log_rel);
        let file = OpenOptions::new().create(true).write(true).truncate(true).open(&log_abs).map_err(|e| format!("创建服务日志失败：{}", e))?;
        let out = file.try_clone().map_err(|e| e.to_string())?;
        let errf = file.try_clone().map_err(|e| e.to_string())?;
        let cwd = prof.root.join(&svc.cwd);
        let rendered = expand(&svc.command, &ports, Some(&svc.name), env_id);
        let mut cmd = Command::new("bash");
        cmd.arg("-c").arg(&rendered).current_dir(&cwd)
            .stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(errf))
            .process_group(0).kill_on_drop(false);
        for (k, v) in &overlay { cmd.env(k, v); }
        cmd.env(&svc.port_env, port.to_string());
        cmd.env("PUCK_VERIFY_PORT", port.to_string());
        let child = cmd.spawn().map_err(|e| format!("启动服务 {} 失败：{}", svc.name, e))?;
        let pid = child.id().unwrap_or(0);
        update_service(state, env_id, &svc.name, &json!({"pid": pid, "status": "starting"}));
        children.push(child);
    }

    if current_env_status(state, env_id) != "starting" { abort_children(&mut children).await; return Ok(()); }
    // Wait for all services to become ready (all were spawned first so they can depend on each other).
    for (i, svc) in prof.services.iter().enumerate() {
        let port = *ports.get(&svc.name).unwrap_or(&0);
        let ready_spec = svc.ready.as_deref().map(|r| expand(r, &ports, Some(&svc.name), env_id));
        match wait_ready(&mut children[i], port, ready_spec.as_deref(), svc.ready_timeout_sec).await {
            Ok(()) => update_service(state, env_id, &svc.name, &json!({"status": "ready", "readyAt": now_ms()})),
            Err(e) => {
                let log_rel = format!("verification/evidence/envs/{}/{}.log", env_id, svc.name);
                let tail = read_tail_lines(&Path::new(&ws).join(&log_rel), 12);
                let msg = format!("服务 {} 未就绪：{}{}", svc.name, e, if tail.is_empty() { String::new() } else { format!("\n--- 日志尾部 ---\n{}", tail) });
                // Terminate every child started by this environment.
                let pids: Vec<u32> = children.iter().filter_map(|c| c.id()).collect();
                terminate_pids(&pids).await;
                for c in children.iter_mut() { let _ = c.start_kill(); }
                for c in children.iter_mut() { let _ = tokio::time::timeout(Duration::from_secs(2), c.wait()).await; }
                return Err(msg);
            }
        }
    }

    // Conditional update: if stop_env won the race while we were waiting, never flip to ready.
    let applied = { let conn = state.db.lock().unwrap();
        let n = conn.execute("UPDATE verify_envs SET status='ready', error=NULL, updated_at=? WHERE id=? AND status='starting'", rusqlite::params![now_ms(), env_id]).unwrap_or(0);
        if n > 0 { add_event(&conn, &tid, "verify_env_ready", &format!("验证环境就绪（{} 个服务）", prof.services.len()), Some(json!({"envId": env_id, "baseUrl": s(&row, "base_url")}))); }
        n
    };
    if applied == 0 { abort_children(&mut children).await; return Ok(()); }

    for (i, child) in children.into_iter().enumerate() {
        let name = prof.services[i].name.clone();
        let st = state.clone(); let eid = env_id.to_string(); let ttid = tid.clone();
        tokio::spawn(async move { monitor_child(st, eid, ttid, name, child).await; });
    }
    Ok(())
}

async fn monitor_child(state: AppState, env_id: String, tid: String, name: String, mut child: Child) {
    let code = match child.wait().await { Ok(st) => st.code(), Err(_) => None };
    let conn = state.db.lock().unwrap();
    let Some(row) = env_row(&conn, &env_id) else { return; };
    let mut svcs = parse_json_field(row.get("services")).unwrap_or_else(|| json!([]));
    if let Some(arr) = svcs.as_array_mut() {
        for sv in arr.iter_mut() {
            if sv.get("name").and_then(|v| v.as_str()) == Some(name.as_str()) {
                sv["status"] = json!("exited");
                sv["exitCode"] = code.map(|c| json!(c)).unwrap_or(Value::Null);
            }
        }
    }
    let _ = conn.execute("UPDATE verify_envs SET services=?, updated_at=? WHERE id=?", rusqlite::params![svcs.to_string(), now_ms(), env_id]);
    let status = s(&row, "status");
    if status == "ready" {
        let err = format!("服务 {} 已退出（exit {}）", name, code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()));
        let _ = conn.execute("UPDATE verify_envs SET status='degraded', error=?, updated_at=? WHERE id=?", rusqlite::params![err, now_ms(), env_id]);
        add_event(&conn, &tid, "verify_env_degraded", &format!("验证环境降级：{}", err), Some(json!({"envId": env_id, "service": name})));
    }
}

pub async fn stop_env(state: &AppState, id_or_code: &str, env_id: &str) -> Result<Value, String> {
    let (tid, row) = {
        let conn = state.db.lock().unwrap();
        let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
        let tid = task_id(&task);
        let row = q1(&conn, "SELECT * FROM verify_envs WHERE id=? AND task_id=?", &[&env_id, &tid]).ok_or("验证环境不存在")?;
        (tid, row)
    };
    let st = s(&row, "status");
    if st == "stopped" { return Ok(env_public(&row)); }
    let mut pids: Vec<u32> = parse_services(&row).iter().filter_map(|sv| sv.get("pid").and_then(|v| v.as_u64()).map(|n| n as u32)).collect();
    // Stop also cancels any in-flight seed/test process group for this environment.
    { let conn = state.db.lock().unwrap();
      for r in q(&conn, "SELECT id FROM verify_runs WHERE env_id=? AND status='running'", &[&env_id]) {
          if let Some(p) = run_pid_of(&s(&r, "id")) { pids.push(p); }
      }
    }
    pids.sort_unstable(); pids.dedup();
    terminate_pids(&pids).await;
    if compose_meta_from_row(&row).is_some() { compose_down_for_env(state, env_id).await; }

    let (fresh_pids, out) = {
        let conn = state.db.lock().unwrap();
        let _ = conn.execute("UPDATE verify_envs SET status='stopped', stopped_at=?, error=NULL, updated_at=? WHERE id=?", rusqlite::params![now_ms(), now_ms(), env_id]);
        let fresh = env_row(&conn, env_id).unwrap_or(row.clone());
        let mut svcs = parse_json_field(fresh.get("services")).unwrap_or_else(|| json!([]));
        if let Some(arr) = svcs.as_array_mut() {
            for sv in arr { let stt = sv.get("status").and_then(|v| v.as_str()).unwrap_or(""); if stt != "exited" { sv["status"] = json!("stopped"); } }
        }
        let _ = conn.execute("UPDATE verify_envs SET services=? WHERE id=?", rusqlite::params![svcs.to_string(), env_id]);
        add_event(&conn, &tid, "verify_env_stopped", &format!("验证环境已停止（{}）", env_id), Some(json!({"envId": env_id})));
        let fresh_pids: Vec<u32> = parse_services(&fresh).iter().filter_map(|sv| sv.get("pid").and_then(|v| v.as_u64()).map(|n| n as u32)).collect();
        let out = env_row(&conn, env_id).map(|r| env_public(&r)).unwrap_or_else(|| json!({}));
        (fresh_pids, out)
    };
    // Stop raced with startup: the PID snapshot before the status write may be empty while a
    // service was just spawned. Re-read after marking stopped and terminate those pids too.
    if !fresh_pids.is_empty() { terminate_pids(&fresh_pids).await; }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Test runs
// ---------------------------------------------------------------------------

pub fn start_run(state: &AppState, id_or_code: &str, body: &Value) -> Result<Value, String> {
    let (tid, ws) = {
        let conn = state.db.lock().unwrap();
        let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
        if s(&task, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不可再运行 E2E 测试或继续执行".into()); }
        (task_id(&task), s(&task, "workspace"))
    };
    let prof = load_profile(&ws)?.ok_or_else(|| "未找到 puck.verify.json，无法运行 E2E 测试".to_string())?;
    let test = prof.test.clone().ok_or("puck.verify.json 未配置 test 命令")?;
    let env_id = body.get("envId").and_then(|v| v.as_str()).filter(|x| !x.trim().is_empty()).map(|x| x.to_string());
    let env = {
        let conn = state.db.lock().unwrap();
        let e = if let Some(eid) = &env_id {
            q1(&conn, "SELECT * FROM verify_envs WHERE id=? AND task_id=?", &[&eid, &tid])
        } else {
            q1(&conn, "SELECT * FROM verify_envs WHERE task_id=? AND status='ready' ORDER BY created_at DESC LIMIT 1", &[&tid])
        };
        e.ok_or_else(|| "没有可用的验证环境，请先运行 ./puck-verify up 启动环境".to_string())?
    };
    if s(&env, "status") != "ready" {
        return Err(format!("验证环境 {} 当前状态为 {}，请重新 ./puck-verify up", s(&env, "id"), s(&env, "status")));
    }
    let eid = s(&env, "id");
    let run_id = new_id("vrun");
    let log_rel = format!("verification/evidence/runs/{}.log", run_id);
    let abs = Path::new(&ws).join(&log_rel);
    if let Some(parent) = abs.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    { let conn = state.db.lock().unwrap();
      conn.execute("INSERT INTO verify_runs(id, task_id, env_id, status, command, log_path, started_at) VALUES(?,?,?,?,?,?,?)",
        rusqlite::params![run_id, tid, eid, "running", test, log_rel, now_ms()]).map_err(|e| e.to_string())?;
      add_event(&conn, &tid, "verify_run_started", &format!("开始 E2E 测试（{}）", run_id), Some(json!({"runId": run_id, "envId": eid})));
      touch_task(&conn, &tid);
    }
    let st = state.clone(); let rid = run_id.clone();
    tokio::spawn(async move { if let Err(e) = execute_run(&st, &rid).await { finish_run_error(&st, &rid, &e); } });
    let conn = state.db.lock().unwrap();
    let row = q1(&conn, "SELECT * FROM verify_runs WHERE id=?", &[&run_id]).unwrap_or(Value::Null);
    Ok(run_public(&row))
}

fn append_log(path: &Path, text: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) { let _ = f.write_all(text.as_bytes()); }
}

async fn run_shell(line: &str, cwd: &Path, overlay: &[(String, String)], log: &Path, timeout_sec: u64, run_id: Option<&str>) -> Result<Option<i32>, String> {
    let file = OpenOptions::new().create(true).append(true).open(log).map_err(|e| format!("打开日志失败：{}", e))?;
    let out = file.try_clone().map_err(|e| e.to_string())?;
    let err = file.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new("bash");
    cmd.arg("-c").arg(line).current_dir(cwd).stdin(Stdio::null())
        .stdout(Stdio::from(out)).stderr(Stdio::from(err)).process_group(0).kill_on_drop(false);
    for (k, v) in overlay { cmd.env(k, v); }
    let mut child = cmd.spawn().map_err(|e| format!("启动命令失败：{}", e))?;
    let pid = child.id();
    if let (Some(rid), Some(p)) = (run_id, pid) { run_pid_set(rid, p); }
    let waited = tokio::time::timeout(Duration::from_secs(timeout_sec.max(1)), child.wait()).await;
    let res = match waited {
        Ok(Ok(status)) => Ok(status.code()),
        Ok(Err(e)) => Err(format!("等待命令失败：{}", e)),
        Err(_) => {
            if let Some(p) = pid { terminate_pids(&[p]).await; }
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            Err(format!("命令超时（{} 秒），已终止进程组", timeout_sec))
        }
    };
    if let Some(rid) = run_id { run_pid_clear(rid); }
    res
}

async fn execute_run(state: &AppState, run_id: &str) -> Result<(), String> {
    let row2 = { let conn = state.db.lock().unwrap(); q1(&conn, "SELECT * FROM verify_runs WHERE id=?", &[&run_id]).ok_or("verify_run 不存在")? };
    let (ws, prof) = {
        let ws = { let conn = state.db.lock().unwrap(); let task = get_task(&conn, &s(&row2, "task_id")).ok_or("任务不存在")?; s(&task, "workspace") };
        let p = load_profile(&ws)?.ok_or("puck.verify.json 已不存在")?;
        (ws, p)
    };
    let tid = s(&row2, "task_id");
    let eid = s(&row2, "env_id");
    let log_rel = s(&row2, "log_path");
    let log_abs = Path::new(&ws).join(&log_rel);
    let env_rowv = { let conn = state.db.lock().unwrap(); env_row(&conn, &eid).ok_or("验证环境不存在")? };
    let ports = parse_ports(&env_rowv);
    let base = base_service_name(&prof, &ports);
    let mut overlay = make_env_overlay(&prof, &ports, base.as_deref(), &eid, &ws);
    // seed/test also get the base service's port under its portEnv and PORT (plus global PUCK_VERIFY_PORT).
    if let Some(b) = &base {
        if let Some(port) = ports.get(b) {
            if let Some(sv) = prof.services.iter().find(|x| &x.name == b) { overlay.push((sv.port_env.clone(), port.to_string())); }
            overlay.push(("PORT".into(), port.to_string()));
            overlay.push(("PUCK_VERIFY_PORT".into(), port.to_string()));
        }
    }
    let ts = now_ms();
    append_log(&log_abs, &format!("\n===== Puck E2E run {} =====\n{} env={} {}\n", run_id, ts, eid, if let Some(b) = &base { service_url(*ports.get(b).unwrap_or(&0)) } else { String::new() }));

    let mut status = "passed".to_string();
    let mut exit_code: Option<i32> = None;
    let mut err: Option<String> = None;
    let mut aborted = false;

    if let Some(seed) = &prof.seed {
        let line = expand(seed, &ports, base.as_deref(), &eid);
        append_log(&log_abs, &format!("\n----- seed -----\n$ {}\n", line));
        match run_shell(&line, &prof.root, &overlay, &log_abs, prof.seed_timeout_sec, Some(run_id)).await {
            Ok(Some(0)) => {}
            Ok(code) => { status = "failed".into(); exit_code = code; err = Some(format!("seed 命令失败（exit {}）", code.map(|c| c.to_string()).unwrap_or_else(|| "signal".into()))); aborted = true; }
            Err(e) => { status = if e.contains("超时") { "timeout".into() } else { "failed".into() }; err = Some(format!("seed 命令：{}", e)); aborted = true; }
        }
    }

    if !aborted {
        if let Some(test) = &prof.test {
            let line = expand(test, &ports, base.as_deref(), &eid);
            append_log(&log_abs, &format!("\n----- test -----\n$ {}\n", line));
            match run_shell(&line, &prof.root, &overlay, &log_abs, prof.test_timeout_sec, Some(run_id)).await {
                Ok(Some(0)) => { status = "passed".into(); exit_code = Some(0); }
                Ok(code) => { status = "failed".into(); exit_code = code; }
                Err(e) => { status = if e.contains("超时") { "timeout".into() } else { "failed".into() }; err = Some(e); }
            }
        } else {
            status = "failed".into(); err = Some("puck.verify.json 未配置 test 命令".into());
        }
    }

    let ended = now_ms();
    let summary_text = match (status.as_str(), exit_code, &err) {
        ("passed", _, _) => format!("E2E 测试通过（{}）", run_id),
        (_, _, Some(e)) => format!("E2E 测试{}：{}（{}）", if status == "timeout" { "超时" } else { "失败" }, e, run_id),
        (_, c, _) => format!("E2E 测试失败（exit {}，{}）", c.map(|x| x.to_string()).unwrap_or_else(|| "signal".into()), run_id),
    };
    { let conn = state.db.lock().unwrap();
      let _ = conn.execute("UPDATE verify_runs SET status=?, exit_code=?, error=?, ended_at=? WHERE id=?",
          rusqlite::params![status, exit_code, err, ended, run_id]);
      add_event(&conn, &tid, "verify_run_result", &summary_text, Some(json!({"runId": run_id, "status": status, "exitCode": exit_code, "logPath": log_rel})));
      touch_task(&conn, &tid);
    }
    let _ = crate::pipeline::sync_artifacts(state, &tid);
    Ok(())
}

fn finish_run_error(state: &AppState, run_id: &str, e: &str) {
    let conn = state.db.lock().unwrap();
    if let Some(row) = q1(&conn, "SELECT * FROM verify_runs WHERE id=?", &[&run_id]) {
        let _ = conn.execute("UPDATE verify_runs SET status='failed', error=?, ended_at=? WHERE id=?", rusqlite::params![e, now_ms(), run_id]);
        add_event(&conn, &s(&row, "task_id"), "verify_run_result", &format!("E2E 测试异常：{}", e), Some(json!({"runId": run_id, "status": "failed"})));
    }
}

pub fn get_run(state: &AppState, id_or_code: &str, run_id: &str) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
    let row = q1(&conn, "SELECT * FROM verify_runs WHERE id=? AND task_id=?", &[&run_id, &task_id(&task)]).ok_or("verify_run 不存在")?;
    let mut v = run_public(&row);
    let path = Path::new(&s(&task, "workspace")).join(&s(&row, "log_path"));
    v["logTail"] = json!(read_tail_lines(&path, 120));
    Ok(v)
}

pub fn get_env(state: &AppState, id_or_code: &str, env_id: &str) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
    let row = q1(&conn, "SELECT * FROM verify_envs WHERE id=? AND task_id=?", &[&env_id, &task_id(&task)]).ok_or("验证环境不存在")?;
    Ok(env_public(&row))
}

pub fn env_logs(state: &AppState, id_or_code: &str, env_id: &str, service: Option<&str>, tail: usize) -> Result<Value, String> {
    let env = get_env(state, id_or_code, env_id)?;
    let workspace = {
        let conn = state.db.lock().unwrap();
        let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
        s(&task, "workspace")
    };
    let svcs = env.get("services").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let compose_meta = env.get("compose").filter(|v| v.is_object()).cloned();
    let mut logs = Vec::new();
    for sv in svcs {
        let name = s(&sv, "name");
        if let Some(want) = service { if !want.is_empty() && want != name { continue; } }
        let rel = s(&sv, "log");
        let file_content = read_tail_lines(&Path::new(&workspace).join(&rel), tail.min(2000));
        let content = if let Some(meta) = &compose_meta {
            let live = compose_service_logs(meta, &name, tail.min(2000));
            if live.trim().is_empty() { file_content } else { live }
        } else { file_content };
        logs.push(json!({"service": name, "path": rel, "content": content}));
    }
    if logs.is_empty() { return Err("没有匹配的服务日志".into()); }
    Ok(json!({"envId": env_id, "logs": logs}))
}

pub fn run_log(state: &AppState, id_or_code: &str, run_id: &str, tail: usize) -> Result<Value, String> {
    let run = get_run(state, id_or_code, run_id)?;
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, id_or_code).ok_or("任务不存在")?;
    drop(conn);
    let path = Path::new(&s(&task, "workspace")).join(s(&run, "logPath"));
    Ok(json!({"runId": run_id, "path": s(&run, "logPath"), "content": read_tail_lines(&path, tail.min(2000))}))
}

/// Stop all in-flight verify environments at platform startup (process groups cannot survive a restart).
pub async fn on_startup(state: &AppState) {
    let envs: Vec<(String, Vec<u32>, bool)> = {
        let conn = state.db.lock().unwrap();
        q(&conn, "SELECT * FROM verify_envs WHERE status IN ('starting','ready','degraded')", &[]).iter().map(|r| {
            let pids = parse_services(r).iter().filter_map(|s| s.get("pid").and_then(|v| v.as_u64()).map(|n| n as u32)).collect();
            (s(r, "id"), pids, compose_meta_from_row(r).is_some())
        }).collect()
    };
    for (id, pids, is_compose) in envs {
        terminate_pids(&pids).await;
        if is_compose { compose_down_for_env(state, &id).await; }
        let conn = state.db.lock().unwrap();
        let _ = conn.execute("UPDATE verify_envs SET status='interrupted', error='平台重启，环境已清理', stopped_at=?, updated_at=? WHERE id=?", rusqlite::params![now_ms(), now_ms(), id]);
        if let Some(row) = env_row(&conn, &id) {
            let mut svcs = parse_json_field(row.get("services")).unwrap_or_else(|| json!([]));
            if let Some(arr) = svcs.as_array_mut() {
                for sv in arr { let st = sv.get("status").and_then(|v| v.as_str()).unwrap_or(""); if st != "exited" { sv["status"] = json!("interrupted"); } }
            }
            let _ = conn.execute("UPDATE verify_envs SET services=? WHERE id=?", rusqlite::params![svcs.to_string(), id]);
        }
    }
    let conn = state.db.lock().unwrap();
    let _ = conn.execute("UPDATE verify_runs SET status='failed', error='平台重启中断', ended_at=? WHERE status='running'", rusqlite::params![now_ms()]);
}

// ---------------------------------------------------------------------------
// Workspace tooling: ./puck-verify CLI + handbook
// ---------------------------------------------------------------------------

const VERIFY_CLI_PY: &str = r###"#!/usr/bin/env python3
# puck-verify — Puck E2E 验证 CLI（由平台生成；任务 __CODE__）
import json, os, sys, time, urllib.request, urllib.error, urllib.parse

BASE = "__BASE__"
CODE = "__CODE__"
GROUP = "__GROUP__"
HERE = os.path.dirname(os.path.abspath(__file__))
STATE_DIR = os.path.join(HERE, ".puck-verify")
STATE_FILE = os.path.join(STATE_DIR, "env.json")
TASK = BASE + "/api/tasks/" + CODE + "/verify"
JSON_OUT = "--json" in sys.argv
ARGS = [a for a in sys.argv[1:] if a != "--json"]

HELP = """puck-verify — Puck 端到端验证工具
用法:
  ./puck-verify scan              扫描仓库环境线索（语言/框架/启动脚本/mock/docker）→ verification/e2e/ENVIRONMENT.scan.json
  ./puck-verify profile           查看 puck.verify.json 是否找到、services/compose / test
  ./puck-verify up                启动一个隔离验证环境（随机端口、独立日志；支持 Docker Compose 闭环），等待就绪
  ./puck-verify status            查看最近环境 / 测试运行 / 当前报告门禁
  ./puck-verify logs [service]    查看验证环境服务日志（--tail N 默认 200）
  ./puck-verify test              运行 seed + test（无环境会自动先 up），轮询到结束
  ./puck-verify report            校验 verification/report.json 并显示门禁结果
  ./puck-verify down              停止当前验证环境
  全局: --json                    输出原始 JSON
说明: profile = 工作区根的 puck.verify.json；报告 = verification/report.json；
      浏览器依赖：NODE_PATH 已指向预装 playwright-core（CommonJS require('playwright-core')）。
"""

def die(msg, code=1):
    print("puck-verify: " + str(msg), file=sys.stderr)
    sys.exit(code)

def api(path, method="GET", body=None, timeout=60):
    url = TASK + path
    if GROUP:
        url += ("&" if "?" in url else "?") + "group=" + urllib.parse.quote(GROUP)
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(url, data=data, method=method, headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read().decode("utf-8")
            return json.loads(raw) if raw else {}
    except urllib.error.HTTPError as e:
        try:
            d = json.loads(e.read().decode("utf-8"))
            msg = d.get("error") or d.get("message") or str(e)
        except Exception:
            msg = str(e)
        die("HTTP %s: %s" % (e.code, msg))
    except Exception as e:
        die("请求失败（%s）：%s" % (url, e))

def env_of(resp):
    return (resp or {}).get("env") or resp

def run_of(resp):
    return (resp or {}).get("run") or resp

def read_state():
    try:
        with open(STATE_FILE, "r") as f: return json.load(f)
    except Exception:
        return {}

def write_state(d):
    os.makedirs(STATE_DIR, exist_ok=True)
    tmp = STATE_FILE + ".tmp"
    with open(tmp, "w") as f: json.dump(d, f)
    os.replace(tmp, STATE_FILE)

def drop_state():
    try: os.remove(STATE_FILE)
    except Exception: pass

def task_state():
    return api("")

def env_from_state_or_active():
    st = read_state()
    if st.get("envId"):
        try:
            e = env_of(api("/env/" + st["envId"]))
            if e.get("status") in ("ready", "starting", "degraded"): return e
        except SystemExit: pass
    ts = task_state()
    ae = ts.get("activeEnv") or None
    if ae: return ae
    return None

def print_profile(p):
    if not p or not p.get("found"):
        print("未找到工作区根目录的 puck.verify.json（当前目录）。")
        print("如果交付里有可运行服务/UI：请在当前目录编写 puck.verify.json（services[].cwd 可指向 repos/<name>，+ test）。")
        return
    if p.get("error"):
        print("puck.verify.json 无效：" + str(p["error"])); return
    print("profile: %s (root=%s)" % (p.get("path"), p.get("root") or "."))
    print("  baseService: %s" % (p.get("baseService") or "(first)"))
    for sv in p.get("services") or []:
        print("  - %s: port=%s ready=%s cwd=%s\n      %s" % (sv.get("name"), sv.get("port") or "auto", sv.get("ready") or "(tcp)", sv.get("cwd"), sv.get("command")))
    if p.get("compose"):
        cp = p["compose"]
        print("  compose: file=%s project=%s (docker compose up -d)" % (cp.get("file"), cp.get("project") or "puck-e2e"))
    if p.get("remote"):
        rm = p["remote"]
        print("  remote: baseUrl=%s commits=%s (远程测试环境；不启动本地服务)" % (rm.get("baseUrl"), ",".join("%s=%s" % (c.get("repo") or "?", str(c.get("commit") or "")[:12]) for c in (rm.get("commits") or []))))
    print("  seed: %s" % (p.get("seed") or "(无)"))
    print("  test: %s" % (p.get("test") or "(未配置)"))

def summarize_env(e):
    if not e: return "  (无验证环境)"
    print("env %s  %s  %s" % (e.get("id"), e.get("status"), e.get("baseUrl") or ""))
    for sv in e.get("services") or []:
        print("  - %-14s %-9s port=%s pid=%s" % (sv.get("name"), sv.get("status"), sv.get("port"), sv.get("pid")))
    if e.get("error"): print("  error: " + str(e.get("error")))

def summarize_run(r):
    print("run %s  %s  exit=%s  %s" % (r.get("id"), r.get("status"), r.get("exitCode"), r.get("command") or ""))
    if r.get("error"): print("  error: " + str(r.get("error")))
    print("  log: " + str(r.get("logPath") or ""))

def print_gate_from_state(ts):
    report = (ts or {}).get("report") or {}
    gate = report.get("gate")
    if not gate:
        print("尚未提交 verification/report.json")
        return None
    lt = (ts or {}).get("lastTesterRunAt")
    if report.get("mtime") and lt and report["mtime"] < lt:
        print("  ⚠ 报告早于最近一次 Tester 运行（本轮未重写）：管道门禁会判为无效，请更新 verification/report.json")
    print("VERDICT: %s   pass=%s valid=%s" % (gate.get("verdict"), gate.get("pass"), gate.get("valid")))
    c = gate.get("counts") or {}
    if c: print("counts: requirements=%s checks=%s passed=%s failed=%s blocked=%s skipped=%s evidence=%s" % (c.get("requirements"), c.get("checks"), c.get("passed"), c.get("failed"), c.get("blocked"), c.get("skipped"), c.get("evidence")))
    for e in (gate.get("errors") or [])[:30]: print("  ! " + str(e))
    rep = gate.get("report") or {}
    for ck in (rep.get("checks") or []):
        ev = ck.get("evidence") or []
        print("  [%s] %s %s%s" % (ck.get("result"), ck.get("id"), ck.get("title") or "", ("  evidence=" + ", ".join(ev)) if ev else ""))
    if gate.get("summary"): print("summary: " + str(gate.get("summary")))
    return gate

def _scan_workspace():
    root = HERE
    candidates = []
    repos_dir = os.path.join(root, "repos")
    if os.path.isdir(repos_dir):
        for name in sorted(os.listdir(repos_dir)):
            d = os.path.join(repos_dir, name)
            if os.path.isdir(d) and not name.startswith("."): candidates.append((name, d))
    if not candidates: candidates = [("workspace", root)]
    out = {"workspace": root, "generatedAt": int(time.time()), "repos": [], "host": {}}
    for name, d in candidates:
        info = {"name": name, "path": os.path.relpath(d, root), "kind": [], "hints": []}
        pj = os.path.join(d, "package.json")
        if os.path.isfile(pj):
            info["kind"].append("node")
            try:
                p = json.load(open(pj)) or {}
            except Exception:
                p = {}
            deps = dict(p.get("dependencies") or {}); deps.update(p.get("devDependencies") or {})
            scripts = p.get("scripts") or {}
            fw = [k for k in ("vue", "react", "next", "vite", "webpack", "nuxt") if k in deps]
            pick = {k: str(v)[:100] for k, v in scripts.items() if k in ("dev", "start", "build", "serve", "test", "test:e2e", "e2e") or "dev" in k}
            if pick: info["hints"].append("node scripts: " + ", ".join("%s=%s" % (k, v) for k, v in pick.items()))
            info["hints"].append("frameworks: " + (", ".join(fw) if fw else "node"))
            if os.path.isdir(os.path.join(d, "node_modules")): info["hints"].append("node_modules present")
            else: info["hints"].append("node_modules missing → may need install/build first (npm ci / npm install)")
            for mk in ("tools/devserver.js", "tools/devserver.cjs", "mock", ".e2e-director", "vite.config.js", "vite.config.ts", "webpack.config.js", "Dockerfile"):
                if os.path.exists(os.path.join(d, mk)): info["hints"].append("found " + mk)
        gm = os.path.join(d, "go.mod")
        if os.path.isfile(gm):
            info["kind"].append("go")
            try: info["hints"].append("go module: " + open(gm, errors="replace").readline().strip())
            except Exception: pass
            if os.path.isfile(os.path.join(d, "main.go")): info["hints"].append("main.go present (service entry)")
            for mk in ("Makefile", "Dockerfile", "docker-compose.yml", "compose.yaml", "tests/integration", "LOCAL.md"):
                if os.path.exists(os.path.join(d, mk)): info["hints"].append("found " + mk)
        for comp in ("docker-compose.yml", "docker-compose.yaml", "compose.yaml", "compose.yml"):
            if os.path.isfile(os.path.join(d, comp)): info["hints"].append("compose file: " + comp)
        for rd in ("README.md", "LOCAL.md"):
            rp = os.path.join(d, rd)
            if os.path.isfile(rp):
                try: txt = open(rp, errors="replace").read()[:8000].lower()
                except Exception: txt = ""
                keys = [k for k in ("docker compose", "docker-compose", "mysql", "redis", "etcd", "kube-apiserver", "kubeconfig", "npm run", "go run", "enable_moke", "mock", "devserver") if k in txt]
                if keys: info["hints"].append(rd + " mentions: " + ", ".join(keys[:8]))
        if not info["kind"]: info["kind"].append("unknown")
        out["repos"].append(info)
    import shutil, subprocess
    for tool in ("node", "npm", "go", "python3", "docker"):
        out["host"][tool] = shutil.which(tool) or None
    if out["host"].get("docker"):
        try:
            r = subprocess.run(["docker", "info", "--format", "{{.ServerVersion}}"], capture_output=True, text=True, timeout=4)
            out["host"]["dockerDaemon"] = r.stdout.strip() if r.returncode == 0 else ("unavailable: " + r.stderr.strip()[:160])
        except Exception as e:
            out["host"]["dockerDaemon"] = "unavailable: " + str(e)[:160]
    return out

def cmd_scan():
    data = _scan_workspace()
    outdir = os.path.join(HERE, "verification", "e2e")
    try: os.makedirs(outdir, exist_ok=True)
    except Exception: pass
    outp = os.path.join(outdir, "ENVIRONMENT.scan.json")
    try:
        with open(outp, "w") as f: json.dump(data, f, ensure_ascii=False, indent=2)
    except Exception as e:
        print("write scan failed: " + str(e), file=sys.stderr)
    if JSON_OUT:
        print(json.dumps(data, ensure_ascii=False)); return 0
    print("环境扫描（AI 自行判断需要启动哪些服务；结果：%s）" % os.path.relpath(outp, HERE))
    print("host: " + ", ".join("%s=%s" % (k, v) for k, v in data["host"].items()))
    for r in data["repos"]:
        print("\n## %s (%s) [%s]" % (r["name"], r["path"], ", ".join(r["kind"])))
        for h in r["hints"][:16]: print("  - " + h)
    print("\n下一步：结合源码/README 判断真实服务与依赖（Docker Compose 可闭环数据库/etcd/apiserver 等）；写 verification/e2e/ENVIRONMENT.md（环境方案）与 puck.verify.json，再 ./puck-verify up && ./puck-verify test。")
    return 0

def cmd_profile():
    ts = task_state()
    if JSON_OUT: print(json.dumps(ts.get("profile") or {}, ensure_ascii=False)); return 0
    print_profile(ts.get("profile")); return 0

def ready_budget():
    """Total wait budget: sum of per-service readyTimeoutSec (+ slack), capped at 1900s."""
    try:
        p = (task_state().get("profile") or {})
        return min(1900.0, max(30.0, sum(float(x.get("readyTimeoutSec") or 30) for x in (p.get("services") or [])) + 15.0))
    except Exception:
        return 180.0

def wait_env(env_id, timeout=180.0):
    deadline = time.time() + timeout
    last = ""
    while time.time() < deadline:
        e = env_of(api("/env/" + env_id))
        st = e.get("status")
        if st != last:
            print("· env %s %s" % (env_id, st), file=sys.stderr); last = st
        if st == "ready": return e
        if st in ("failed", "stopped", "interrupted"):
            die("环境 %s 启动失败：%s" % (env_id, e.get("error") or st))
        time.sleep(0.4)
    die("等待验证环境就绪超时（%ss）" % int(timeout))

def ensure_env():
    e = env_from_state_or_active()
    if e and e.get("status") == "ready": return e
    if e and e.get("status") == "starting":
        e = wait_env(e["id"], ready_budget())
    else:
        env = env_of(api("/env", "POST", {}))
        e = wait_env(env["id"], ready_budget())
    write_state({"envId": e["id"], "baseUrl": e.get("baseUrl"), "ports": e.get("ports")})
    return e

def cmd_up():
    env = env_of(api("/env", "POST", {}))
    e = wait_env(env["id"], ready_budget())
    write_state({"envId": e["id"], "baseUrl": e.get("baseUrl"), "ports": e.get("ports")})
    if JSON_OUT:
        print(json.dumps(e, ensure_ascii=False))
    else:
        print("环境已就绪：")
        summarize_env(e)
        print("baseUrl: %s" % (e.get("baseUrl") or "(无 baseService)"))
    return 0

def cmd_status():
    ts = task_state()
    if JSON_OUT: print(json.dumps(ts, ensure_ascii=False)); return 0
    print_profile(ts.get("profile"))
    print("最近验证环境:")
    for e in (ts.get("envs") or [])[:5]: summarize_env(e)
    print("最近 E2E 测试运行:")
    for r in (ts.get("runs") or [])[:5]: summarize_run(r)
    print("当前报告门禁:"); print_gate_from_state(ts)
    return 0

def cmd_logs():
    svc = None; tail = 200
    i = 1
    while i < len(ARGS):
        a = ARGS[i]
        if a == "--tail" and i + 1 < len(ARGS): tail = int(ARGS[i+1]); i += 2; continue
        if a.startswith("--tail="): tail = int(a.split("=",1)[1]); i += 1; continue
        if not a.startswith("-") and svc is None: svc = a; i += 1; continue
        i += 1
    e = env_from_state_or_active()
    if not e: die("没有验证环境；先运行 ./puck-verify up")
    q = "/env/" + e["id"] + "/logs?tail=" + str(tail) + (("&service=" + svc) if svc else "")
    r = api(q)
    if JSON_OUT: print(json.dumps(r, ensure_ascii=False)); return 0
    for item in r.get("logs") or []:
        print("===== %s  (%s) =====" % (item.get("service"), item.get("path")))
        print(item.get("content") or "")
    return 0

def cmd_test():
    e = ensure_env()
    run = run_of(api("/run", "POST", {"envId": e["id"]}))
    rid = run["id"]
    print("· run %s started" % rid, file=sys.stderr)
    while True:
        run = run_of(api("/run/" + rid))
        if run.get("status") != "running": break
        time.sleep(0.5)
    ts = task_state()
    if JSON_OUT:
        print(json.dumps({"run": run, "report": (ts.get("report") or {})}, ensure_ascii=False))
    else:
        print("run: %s  status=%s  exit=%s" % (rid, run.get("status"), run.get("exitCode")))
        if run.get("logTail"): print("--- log tail ---\n" + run["logTail"])
        print_gate_from_state(ts)
    return 0 if run.get("status") == "passed" else 1

def cmd_report():
    ts = task_state()
    if JSON_OUT:
        print(json.dumps((ts.get("report") or {}), ensure_ascii=False))
        g = ((ts.get("report") or {}).get("gate") or {})
        return 0 if g.get("pass") else 1
    g = print_gate_from_state(ts)
    return 0 if (g and g.get("pass")) else 1

def cmd_down():
    e = env_from_state_or_active()
    if not e: print("没有运行中的验证环境"); return 0
    r = env_of(api("/env/" + e["id"] + "/stop", "POST", {}))
    drop_state()
    if JSON_OUT: print(json.dumps(r, ensure_ascii=False)); return 0
    print("已停止 " + str(e.get("id"))); return 0

def main():
    if not ARGS or ARGS[0] in ("help", "-h", "--help"):
        print(HELP); return 0
    c = ARGS[0]
    if c == "scan": return cmd_scan()
    if c == "profile": return cmd_profile()
    if c == "up": return cmd_up()
    if c == "status": return cmd_status()
    if c == "logs": return cmd_logs()
    if c == "test": return cmd_test()
    if c == "report": return cmd_report()
    if c == "down": return cmd_down()
    die("未知命令 %s（./puck-verify help 查看用法）" % c)

if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
"###;

const VERIFY_GUIDE: &str = r###"# Puck E2E 验证手册（v2 · 真实交互验证，由平台生成）

## 0. 项目 E2E 模式（先看任务所属项目）

- **`e2e_mode = local`**：本手册的本地 `services` / `compose` 流程；Tester 单阶段在本地拉起真实前端+后端+项目配置的 DB 做真实 E2E。
- **`e2e_mode = deploy`**（共享测试环境系统）：
  1. `Tester 预验收（本地 / 非 E2E）`：不跑 `puck-verify`，只做单测/集成/静态检查，产出 `verification/precheck.md`、`verification/e2e/ENVIRONMENT.md`、`verification/e2e/DEPLOY_REQUEST.md`（部署清单：逐 repo branch/HEAD、E2E 场景、数据/清理）。
  2. `部署到测试环境（你）`：人工把交付 commit 部署到专用测试环境，确认 URL + 逐 repo commit + 测试账号/数据范围（任务详情「部署门」卡片或工作台回复）；**Tester 不自动部署、不搭整套全栈**。
  3. `Tester E2E 验收（指定测试环境）`：用 **remote profile**（见下）对确认的测试环境做真实浏览器/API 交互；`report.environment` 必须 `mode=remote`、`envId`、`baseUrl`、`runId`、`deployment.commits`；平台校验 URL 与部署 commit 等于交付 HEAD，不一致会回到部署门重新确认。
- 部署门/工作台回复格式：`已部署 <URL> repo=<sha> repo2=<sha> ...；测试账号：…`；也可在任务详情「部署门」卡片填写。

### remote profile（deploy 模式 E2E 阶段使用）

```json
{
  "version": 1,
  "remote": {"baseUrl": "https://<确认的测试环境>", "commits": [{"repo": "web", "commit": "<sha>"}]},
  "test": "bash verification/e2e/run.sh",
  "testTimeoutSec": 900
}
```
- `remote` 与 `services` / `compose` 互斥、`services` 必须为空；`./puck-verify up` 不启动任何本地进程，只创建 ready 的远程环境并注入 `PUCK_VERIFY_BASE_URL`/`PUCK_VERIFY_MODE=remote`；`test` 正常记录 run 日志；`down` 只标记 stopped。
- 先 `./puck-verify up`，再 `./puck-verify test`（必须 exit 0），写 report（environment 含 mode/url/runId/deployment.commits），再 `./puck-verify report`。
- 测试环境账号/凭据只用于浏览器登录，不写进 evidence 或报告；测试数据用 `puck-<taskCode>-` 前缀并清理。

## 1. Tester 的目标

每条验收项（AC）都要有**从真实入口（浏览器 / HTTP API / CLI）操作真实运行的页面或服务**得到的证据；读源码、只跑单测、只写 acceptance.md 都不算 E2E。

Tester 必须实际运行 `./puck-verify test` 并 exit 0：平台会记录本轮 `verify_run`，门禁要求报告引用这次真实运行；**只写 report.json 不会通过**。

至少需要产物：
- `verification/e2e/ENVIRONMENT.md` — AI 自己做的环境分析（要起哪些服务/依赖/怎么起/测试数据与隔离）
- `puck.verify.json` — 环境契约（真实服务或 Docker Compose 闭环）
- `verification/e2e/*` — 可重跑的 Playwright / API 交互脚本
- `verification/report.json` — AC → TC → 证据
- 本轮 `verification/evidence/runs/<runId>.log`（平台自动生成）与截图/日志等证据

## 1. 先做环境分析（AI 自己判断）

`./puck-verify scan`：扫描工作区与 `repos/*` 的语言/框架/启动脚本/mock/devserver/Dockerfile/compose/README 关键词与本机 docker 状态，结果写入 `verification/e2e/ENVIRONMENT.scan.json`。

然后结合源码、README、Makefile、package.json 等**自行判断该怎么搭环境、要搭哪些环境**：
- **前端**：用仓库**自身**的 dev/build/start 启动真实前端应用（例如先把 `npm ci` + `npm run build` 跑通，再托管真实 `public/assets`）；**只能用 mock 替代外部/后端接口，不能自建 harness + stub 组件 + 自定义 CSS 假页面**。
- **后端**：尽量跑真实服务 + 真实数据库/etcd/apiserver 等依赖；没有现成测试环境时优先 Docker Compose 闭环。
- **测试数据**：只用测试数据、临时 volume/随机端口，不连线上/生产；不写入真实 token/kubeconfig。结束 `down`/teardown 清理。
- 写 `verification/e2e/ENVIRONMENT.md`（≥40 字）：仓库/入口、需要哪些服务及依赖、启动方式、seed/测试数据、隔离与清理方案、起不来的真实阻塞（缺镜像/缺配置/外部依赖）。

## 2. puck.verify.json

普通 host 进程（已有可执行服务）：
```json
{
  "version": 1,
  "baseService": "web",
  "services": [
    {"name": "web", "cwd": "repos/my-web", "command": "npm start", "portEnv": "PORT",
     "ready": "/health", "readyTimeoutSec": 90}
  ],
  "seed": "node verification/e2e/seed.cjs",
  "test": "node verification/e2e/e2e.cjs",
  "testTimeoutSec": 600
}
```

Docker Compose 闭环（推荐用于 DB/etcd/apiserver/后端等服务）：
```json
{
  "version": 1,
  "baseService": "web",
  "compose": {"file": "verification/e2e/docker-compose.e2e.yml", "project": "puck-e2e"},
  "services": [
    {"name": "web", "port": 0, "ready": "/health", "readyTimeoutSec": 120}
  ],
  "seed": "node verification/e2e/seed.cjs",
  "test": "node verification/e2e/e2e.cjs",
  "testTimeoutSec": 900
}
```
- compose 模式下 `services[].command` 可省略：平台执行 `docker compose -p <project>-<envId> -f <file> up -d --remove-orphans`，其中 `<envId>` 自动追加保证隔离；`puck.verify.json` 所在的 profile 目录是 compose 的 cwd。
- compose 文件里用平台分配的随机端口：`${PUCK_VERIFY_PORT_WEB}`（`PUCK_VERIFY_PORT_<SERVICE名字大写>`，例如 `web` → `PUCK_VERIFY_PORT_WEB`）。示例：
```yaml
services:
  mysql:
    image: mysql:8.0
    environment: {MYSQL_ROOT_PASSWORD: test, MYSQL_DATABASE: e2e}
    ports: ["127.0.0.1:${PUCK_VERIFY_PORT_MYSQL}:3306"]
  web:
    image: puck-e2e-web:local
    environment: {DB_HOST: mysql, DB_PORT: "3306"}
    depends_on: [mysql]
    ports: ["127.0.0.1:${PUCK_VERIFY_PORT_WEB}:80"]
```
- `services[]` 仍用于声明**平台需要等待就绪的端口**与 `baseService`；`ready` 可以是 `/path` 或完整 URL；compose 服务可以在 `services` 里声明（name 对应 compose service）。纯 compose 也可以不写 services，但 `baseService`/`ready` 就无从等待，需自行在 test 里等待。
- 平台提供环境变量：`PUCK_VERIFY_BASE_URL`、`PUCK_VERIFY_ENV_ID`、`PUCK_VERIFY_PORT_<NAME>`、`PUCK_VERIFY_PROFILE_DIR`、`PUCK_VERIFY_ARTIFACTS_DIR`；`seed`/`test` 在宿主机工作区执行（已注入 `NODE_PATH` → playwright-core）。
- 生命周期：`./puck-verify up` 启动（等全部 ready）；`./puck-verify logs [service]`；`./puck-verify down` 会 `docker compose down -v --remove-orphans` 清理容器与临时卷；环境启动失败会带 compose 日志尾部；平台重启也会清理。
- 镜像/依赖起不来（如 Docker daemon 不可用、无法拉取镜像、缺测试配置）：如实写 blocked，不要用 mock 伪装后端。

## 3. 写真实交互测试并运行

- 浏览器：`require('playwright-core')`（NODE_PATH 已注入；CommonJS）；真实打开 `PUCK_VERIFY_BASE_URL` 对应页面，点击/输入/切换/提交，截图保存到 `verification/evidence/*.png`，断言页面文案/DOM/请求/结果；可同时抓请求日志与 console/pageerror。
- API/CLI：对真实服务发真实 HTTP 请求或执行真实 CLI，断言状态码/响应/DB 结果，把响应/日志落 `verification/evidence/`。
- 只 mock 外部依赖（第三方、不可达后端）；不 mock 前端页面/组件/样式；真实缺陷记 `failed`，环境阻塞记 `blocked`。
- 流程：`./puck-verify up` → 写/改 `verification/e2e/*` → `./puck-verify test`（执行 seed + test，生成 `verification/evidence/runs/<runId>.log`；`--json` 看结果）→ 写 `verification/report.json` → `./puck-verify report` → `./puck-verify down`。
- 每次改代码/报告后要重跑 `./puck-verify test`，旧 run 不能给本轮报告作证。

## 4. verification/report.json

```json
{
  "schemaVersion": 1,
  "verdict": "PASS",
  "summary": "验收摘要",
  "environment": {"envId": "venv_...", "baseUrl": "http://127.0.0.1:41234", "runId": "vrun_..."},
  "requirements": [{"id": "AC-1", "text": "可观察的验收标准"}],
  "checks": [{
    "id": "TC-1", "requirementIds": ["AC-1"], "title": "浏览器验证 xxx",
    "result": "passed", "detail": "实际观察结果",
    "evidence": ["verification/evidence/home.png", "verification/evidence/runs/vrun_....log"]
  }]
}
```

硬性规则（平台会重算，不采信自由文本 VERDICT）：
- 每个 requirement 至少被一个 check 覆盖；`passed` 必须引用 `verification/` 下真实非空文件（`report.json`/`acceptance.md` 不算）且至少一份本轮新生成；所有 check passed 才 PASS；`skipped` 不算通过；`blocked` 直接按环境阻塞处理。
- **平台实跑证明**：本轮必须有一次 `status=passed` 的 `./puck-verify test` 运行；`report.environment.envId` 必须等于该 run 的 envId（建议同时写 `runId`）；`checks[].evidence` 必须包含该 run 的日志 `verification/evidence/runs/<runId>.log`（或 runId）。没有 run / run 未通过 / 报告不引用 → `FAIL（e2e-attestation-missing）`。
- **环境分析**：`verification/e2e/ENVIRONMENT.md` 必须存在且非空（≥40 字）。
- **前端任务**：`puck.verify.json.services` 至少有一个 `cwd` 在 `repos/<name>` 下、命令是仓库自身的 dev/build/start（不能是 `verification/e2e` 自建 harness）；`verification/e2e/` 必须有 Playwright/Chromium 脚本；passed check 必须引用本轮 `.png/.jpg/.webp` 真实截图；`baseUrl` 用普通浏览器直接打开必须能看到可交互的真实页面（1:1 真实平台，不是空白壳）。
- 报告必须在本轮 Tester run 开始后重写（mtime 检查）；旧报告会被判无效。

## 5. 命令

`./puck-verify scan | profile | up | status | logs [svc] | test | report | down`（全局 `--json`）。

Playwright 最小示例：
```js
const { chromium } = require('playwright-core');
(async () => {
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage();
  const errs = [];
  page.on('console', m => { if (m.type() === 'error') errs.push(m.text()); });
  await page.goto(process.env.PUCK_VERIFY_BASE_URL + '/#/...');
  await page.getByText('保留 Header 大小写').click();
  await page.screenshot({ path: 'verification/evidence/home.png', fullPage: true });
  await browser.close();
  if (errs.length) throw new Error(errs.join('\n'));
})().catch(e => { console.error(e); process.exit(1); });
```

## 6. 边界

- 只写 `verification/**` 与 `puck.verify.json`；不要修改交付源码（Builder 负责修）。
- 测试数据隔离，不碰生产/线上；用临时容器/volume/测试账号。
- 环境探索/搭环境失败要写清依赖与日志并记 `blocked`，不要编造 PASS 或用单测冒充 E2E。
"###;

pub fn write_workspace_tooling(workspace: &str, code: &str, base: &str, group: &str) {
    let ws = Path::new(workspace);
    let base = base.trim_end_matches('/');
    let script = VERIFY_CLI_PY.replace("__BASE__", base).replace("__CODE__", code).replace("__GROUP__", group);
    let p = ws.join("puck-verify");
    let same = fs::read_to_string(&p).map(|old| old == script).unwrap_or(false);
    if !same {
        // atomic replace: a GET may regenerate while a Tester is executing the script.
        let tmp = ws.join(format!(".puck-verify-cli-{}.tmp", new_id("t")));
        if fs::write(&tmp, &script).is_ok() {
            #[cfg(unix)]
            { use std::os::unix::fs::PermissionsExt; let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)); }
            let _ = fs::rename(&tmp, &p);
        } else { let _ = fs::write(&p, &script); }
    }
    #[cfg(unix)]
    { use std::os::unix::fs::PermissionsExt; let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755)); }
    let guide_dir = ws.join(".puck-verify");
    let _ = fs::create_dir_all(&guide_dir);
    let gp = guide_dir.join("GUIDE.md");
    let same_guide = fs::read_to_string(&gp).map(|old| old == VERIFY_GUIDE).unwrap_or(false);
    if !same_guide { let _ = fs::write(&gp, VERIFY_GUIDE); }
    let _ = fs::create_dir_all(ws.join("verification"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("puck_verify_{}_{}", tag, new_id("t")));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("verification").join("evidence")).unwrap();
        p
    }

    fn write_ev(ws: &Path, rel: &str) {
        let p = ws.join(rel);
        if let Some(par) = p.parent() { fs::create_dir_all(par).unwrap(); }
        fs::write(p, b"evidence").unwrap();
    }

    fn sample_report() -> Value {
        json!({
            "schemaVersion": 1, "verdict": "PASS", "summary": "ok",
            "requirements": [{"id": "AC-1", "text": "能打开首页"}],
            "checks": [{
                "id": "TC-1", "requirementIds": ["AC-1"], "title": "首页可访问",
                "result": "passed", "detail": "loads", "evidence": ["verification/evidence/a.png"]
            }]
        })
    }

    #[test]
    fn profile_parsing_and_placeholders() {
        let ws = temp_ws("profile");
        let prof = json!({
            "version": 1,
            "services": [
                {"name": "web", "command": "node s.js --port {{port}}", "ready": "/health", "readyTimeoutSec": 5},
                {"name": "api", "cwd": "api", "command": "run {{url:web}}"}
            ],
            "baseService": "web", "env": {"A": "1"}, "seed": "seed", "test": "node t.cjs"
        });
        fs::write(ws.join("puck.verify.json"), prof.to_string()).unwrap();
        let p = load_profile(&ws.to_string_lossy()).unwrap().unwrap();
        assert_eq!(p.services.len(), 2);
        assert_eq!(p.services[0].ready.as_deref(), Some("/health"));
        assert_eq!(p.test.as_deref(), Some("node t.cjs"));
        assert_eq!(p.root, ws);
        let mut ports = HashMap::new();
        ports.insert("web".to_string(), 41000u16);
        ports.insert("api".to_string(), 41001u16);
        assert_eq!(expand("{{url}}", &ports, Some("web"), "venv1"), "http://127.0.0.1:41000");
        assert_eq!(expand("p={{port:api}} url={{url:web}} id={{envId}}", &ports, Some("web"), "venv1"), "p=41001 url=http://127.0.0.1:41000 id=venv1");
        assert!(profile_state(&ws.to_string_lossy()).get("found").and_then(|v| v.as_bool()).unwrap());
    }

    #[test]
    fn invalid_profile_is_reported() {
        let ws = temp_ws("badprofile");
        fs::write(ws.join("puck.verify.json"), json!({"version": 1, "services": [{"name": "bad name", "command": "x"}]}).to_string()).unwrap();
        assert!(load_profile(&ws.to_string_lossy()).is_err());
        let p = profile_state(&ws.to_string_lossy());
        assert!(p.get("error").is_some());
    }

    #[test]
    fn report_valid_pass_and_stale_check() {
        let ws = temp_ws("reportok");
        write_ev(&ws, "verification/evidence/a.png");
        fs::write(ws.join(REPORT_REL), sample_report().to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), None);
        assert_eq!(g["pass"], json!(true));
        assert_eq!(g["valid"], json!(true));
        assert_eq!(g["counts"]["checks"], json!(1));
        let mtime = g["mtime"].as_i64().unwrap();
        let g2 = evaluate_report(&ws.to_string_lossy(), Some(mtime + 5000));
        assert_eq!(g2["pass"], json!(false));
        assert!(g2["errors"].as_array().unwrap().iter().any(|e| e.as_str().unwrap_or("").contains("本轮更新")));
    }

    #[test]
    fn report_rejects_missing_evidence_and_uncovered_requirement() {
        let ws = temp_ws("reportbad");
        fs::write(ws.join(REPORT_REL), sample_report().to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), None);
        assert_eq!(g["pass"], json!(false));
        assert!(g["errors"].as_array().unwrap().iter().any(|e| e.as_str().unwrap_or("").contains("不存在")));

        write_ev(&ws, "verification/evidence/a.png");
        let mut r = sample_report();
        r["requirements"].as_array_mut().unwrap().push(json!({"id": "AC-2", "text": "第二条"}));
        fs::write(ws.join(REPORT_REL), r.to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), None);
        assert_eq!(g["valid"], json!(false));
        assert!(g["errors"].as_array().unwrap().iter().any(|e| e.as_str().unwrap_or("").contains("没有被任何 check 覆盖")));
    }

    #[test]
    fn report_skipped_is_not_pass() {
        let ws = temp_ws("reportskip");
        write_ev(&ws, "verification/evidence/a.png");
        let mut r = sample_report();
        r["checks"][0]["result"] = json!("skipped");
        r.as_object_mut().unwrap().remove("verdict");
        fs::write(ws.join(REPORT_REL), r.to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), None);
        assert_eq!(g["pass"], json!(false));
        assert_eq!(g["verdict"], json!("FAIL"));
        assert_eq!(g["counts"]["skipped"], json!(1));
    }

    #[test]
    fn report_verdict_mismatch_cannot_pass() {
        let ws = temp_ws("reportmismatch");
        write_ev(&ws, "verification/evidence/a.png");
        let mut r = sample_report();
        r["verdict"] = json!("FAIL");
        fs::write(ws.join(REPORT_REL), r.to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), None);
        assert_eq!(g["pass"], json!(false));
        assert_eq!(g["valid"], json!(false));
        assert_eq!(g["verdict"], json!("INVALID"));
    }

    #[test]
    fn profile_must_live_at_workspace_root() {
        let ws = temp_ws("profileloc");
        let sub = ws.join("repos").join("demo");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(PROFILE_NAME), json!({"version":1,"services":[]}).to_string()).unwrap();
        assert!(!has_profile(&ws.to_string_lossy()));
        assert!(load_profile(&ws.to_string_lossy()).unwrap().is_none());
        fs::write(ws.join(PROFILE_NAME), json!({"version":1,"services":[]}).to_string()).unwrap();
        assert!(has_profile(&ws.to_string_lossy()));
    }

    #[test]
    fn report_itself_is_not_evidence() {
        let ws = temp_ws("selfevidence");
        let mut r = sample_report();
        r["checks"][0]["evidence"] = json!(["verification/report.json"]);
        fs::write(ws.join(REPORT_REL), r.to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), None);
        assert_eq!(g["pass"], json!(false));
        assert!(g["errors"].as_array().unwrap().iter().any(|e| e.as_str().unwrap_or("").contains("不能当作执行证据")));
    }

    #[test]
    fn passed_check_needs_fresh_evidence() {
        let ws = temp_ws("freshevidence");
        write_ev(&ws, "verification/evidence/a.png");
        fs::write(ws.join(REPORT_REL), sample_report().to_string()).unwrap();
        let g = evaluate_report(&ws.to_string_lossy(), Some(now_ms() + 5000));
        assert_eq!(g["pass"], json!(false));
        assert!(g["errors"].as_array().unwrap().iter().any(|e| e.as_str().unwrap_or("").contains("本轮新生成")));
    }

    #[test]
    fn gate_after_tester_sources() {
        let ws = temp_ws("gate");
        let w = ws.to_string_lossy().to_string();
        // neither report nor profile -> legacy verdict text (only when E2E not required)
        assert_eq!(gate_after_tester(&w, 0, true, true)["source"], json!("verdict-text"));
        // dev/standard require E2E: missing profile + report fails closed
        let g0 = gate_after_tester_ex(&w, 0, true, true, true, false);
        assert_eq!(g0["pass"], json!(false));
        assert_eq!(g0["source"], json!("e2e-missing"));
        assert!(gate_feedback(&g0).contains("要求 E2E 验收"));
        // profile without report -> FAIL missing-report
        fs::write(ws.join(PROFILE_NAME), json!({"version":1,"services":[],"test":"node t.cjs"}).to_string()).unwrap();
        let g = gate_after_tester(&w, 0, true, true);
        assert_eq!(g["pass"], json!(false));
        assert_eq!(g["source"], json!("missing-report"));
        // fresh report wins
        write_ev(&ws, "verification/evidence/a.png");
        fs::write(ws.join(REPORT_REL), sample_report().to_string()).unwrap();
        let g = gate_after_tester(&w, 0, false, true);
        assert_eq!(g["pass"], json!(true));
        assert_eq!(g["source"], json!("report"));
        assert!(gate_feedback(&g).starts_with("VERDICT: PASS"));
    }

    #[test]
    fn compose_profile_parses_and_validates_file() {
        let ws = temp_ws("compose");
        fs::write(ws.join("docker-compose.e2e.yml"), "services:\n  web:\n    image: x\n").unwrap();
        let prof = json!({
            "version": 1, "baseService": "web",
            "compose": {"file": "docker-compose.e2e.yml", "project": "puck-e2e", "env": {"A": "1"}, "upTimeoutSec": 120},
            "services": [{"name": "web", "port": 0, "ready": "/health", "readyTimeoutSec": 60}],
            "test": "node t.cjs"
        });
        fs::write(ws.join(PROFILE_NAME), prof.to_string()).unwrap();
        let p = load_profile(&ws.to_string_lossy()).unwrap().unwrap();
        let c = p.compose.as_ref().unwrap();
        assert_eq!(c.file, "docker-compose.e2e.yml");
        assert_eq!(c.up_timeout_sec, 120);
        assert_eq!(c.env, vec![("A".to_string(), "1".to_string())]);
        assert_eq!(p.services[0].command, "");
        let pj = profile_json(&p);
        assert_eq!(pj["compose"]["file"], json!("docker-compose.e2e.yml"));
        let mut ports = HashMap::new();
        ports.insert("web".to_string(), 41234u16);
        let base = base_service_name(&p, &ports);
        assert_eq!(compose_project_name(c, &ports, base.as_deref(), "venv_abc"), "puck-e2e-venv_abc");
        let p2 = ComposeCfg { file: "x.yml".into(), project: Some("puck-{{envId}}".into()), env: vec![], up_timeout_sec: 10 };
        assert_eq!(compose_project_name(&p2, &ports, base.as_deref(), "venv_abc"), "puck-venv_abc");
        let ov = make_env_overlay(&p, &ports, base.as_deref(), "venv_abc", &ws.to_string_lossy());
        assert!(ov.iter().any(|(k, v)| k == "A" && v == "1"));
        assert!(ov.iter().any(|(k, v)| k == "PUCK_VERIFY_PORT_WEB" && v == "41234"));
        // missing compose file fails validation
        fs::remove_file(ws.join("docker-compose.e2e.yml")).unwrap();
        assert!(load_profile(&ws.to_string_lossy()).is_err());
    }

    fn verify_test_conn() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE verify_runs (id TEXT PRIMARY KEY, task_id TEXT, env_id TEXT, status TEXT, command TEXT, log_path TEXT, exit_code INTEGER, error TEXT, started_at INTEGER, ended_at INTEGER);").unwrap();
        c
    }

    #[test]
    fn fresh_run_attestation_and_env_plan_are_required() {
        let ws = temp_ws("attest");
        let w = ws.to_string_lossy().to_string();
        let conn = verify_test_conn();
        let tid = "task_x";
        // no run -> problem
        let p = fresh_run_problems(&conn, tid, &w, 100);
        assert!(p.iter().any(|e| e.contains("还没有通过")));
        // failed latest run -> problem
        conn.execute("INSERT INTO verify_runs(id, task_id, env_id, status, log_path, started_at, ended_at) VALUES('vrun_fail',?,'venv_1','failed','verification/evidence/runs/vrun_fail.log',120,130)", [tid]).unwrap();
        let p = fresh_run_problems(&conn, tid, &w, 100);
        assert!(p.iter().any(|e| e.contains("最近一次") && e.contains("failed")));
        // passed run -> report must carry envId + reference run log
        conn.execute("INSERT INTO verify_runs(id, task_id, env_id, status, log_path, started_at, ended_at) VALUES('vrun_ok',?,'venv_2','passed','verification/evidence/runs/vrun_ok.log',150,160)", [tid]).unwrap();
        fs::create_dir_all(ws.join("verification/evidence/runs")).unwrap();
        fs::write(ws.join("verification/evidence/runs/vrun_ok.log"), "test passed").unwrap();
        let mut rep = sample_report();
        fs::write(ws.join(REPORT_REL), rep.to_string()).unwrap();
        let p = fresh_run_problems(&conn, tid, &w, 100);
        assert!(p.iter().any(|e| e.contains("environment.envId")));
        assert!(p.iter().any(|e| e.contains("checks[].evidence") && e.contains("vrun_ok.log")));
        rep["environment"] = json!({"envId": "venv_2", "runId": "vrun_ok"});
        rep["checks"][0]["evidence"] = json!(["verification/evidence/a.png", "verification/evidence/runs/vrun_ok.log"]);
        fs::write(ws.join(REPORT_REL), rep.to_string()).unwrap();
        assert!(fresh_run_problems(&conn, tid, &w, 100).is_empty());
        // wrong envId -> problem
        rep["environment"]["envId"] = json!("venv_old");
        fs::write(ws.join(REPORT_REL), rep.to_string()).unwrap();
        assert!(fresh_run_problems(&conn, tid, &w, 100).iter().any(|e| e.contains("venv_old")));
        // env plan missing -> problem, present -> ok
        assert!(env_plan_problems(&w).iter().any(|e| e.contains("ENVIRONMENT.md")));
        fs::create_dir_all(ws.join("verification/e2e")).unwrap();
        fs::write(ws.join("verification/e2e/ENVIRONMENT.md"), "环境分析：真实前端构建 + mock 接口，测试数据隔离，服务由 npm start 启动。").unwrap();
        assert!(env_plan_problems(&w).is_empty());
        // apply attestation only touches passing gates
        let g = json!({"pass": true, "source": "report"});
        let out = apply_e2e_attestation(g, &conn, tid, &w, 100);
        assert_eq!(out["pass"], json!(false));
        assert_eq!(out["source"], json!("e2e-attestation-missing"));
        let g2 = json!({"pass": false, "source": "report"});
        assert_eq!(apply_e2e_attestation(g2.clone(), &conn, tid, &w, 100), g2);
    }

    #[test]
    fn e2e_waiver_text_requires_e2e_mention_and_negation() {
        for yes in [
            "这个任务不需要e2e",
            "PUCK-6 这个任务不需要e2e",
            "T-1234：不用 E2E 了",
            "不需要 E2E",
            "E2E 不用做，直接交付",
            "豁免 E2E",
            "跳过 e2e 吧",
            "无需端到端验证",
            "本任务不涉及 E2E",
            "E2E 可以不做",
            "不用跑 e2e 了",
        ] {
            assert!(is_e2e_waiver_text(yes), "should be a waiver: {yes}");
        }
        for no in [
            "需要e2e",
            "请补 E2E 报告",
            "不要跳过 e2e",
            "不能豁免 e2e",
            "不涉及代码，请继续",
            "这个任务不需要修改代码",
            "e2e 必须做",
            "继续修订",
            "这个任务不需要e2e吗？",
            "E2E 不需要 mock",
            "不需要E2E，但请补 region-b 数据",
            "",
        ] {
            assert!(!is_e2e_waiver_text(no), "must not be a waiver: {no}");
        }
    }

    #[test]
    fn waived_task_gate_uses_text_verdict_and_ignores_leftover_profile() {
        let ws = temp_ws("waived");
        let w = ws.to_string_lossy().to_string();
        // A leftover puck.verify.json without a report must NOT block a waived task.
        fs::write(ws.join(PROFILE_NAME), json!({"version":1,"services":[],"test":"node t.cjs"}).to_string()).unwrap();
        let g = gate_after_tester_waived(&w, 0, true, true);
        assert_eq!(g["pass"], json!(true));
        assert_eq!(g["source"], json!("verdict-text"));
        assert_eq!(g["waived"], json!(true));
        let gfail = gate_after_tester_waived(&w, 0, false, true);
        assert_eq!(gfail["pass"], json!(false));
        // A real report still governs if present.
        write_ev(&ws, "verification/evidence/a.png");
        fs::write(ws.join(REPORT_REL), sample_report().to_string()).unwrap();
        let gr = gate_after_tester_waived(&w, 0, false, true);
        assert_eq!(gr["source"], json!("report"));
        assert_eq!(gr["waived"], json!(true));
        assert_eq!(gr["pass"], json!(true));
    }

    #[test]
    fn task_requires_e2e_honours_human_waiver() {
        let t = json!({"workflow": "standard", "e2e_waived": 0});
        assert!(task_requires_e2e(&t));
        let w = json!({"workflow": "standard", "e2e_waived": 1});
        assert!(!task_requires_e2e(&w));
        assert!(!task_requires_e2e(&json!({"workflow": "review"})));
        // dev still requires E2E and still honours the human waiver.
        assert!(require_e2e_workflow("dev"));
        assert!(e2e_waiver_allowed("dev"));
        assert!(!task_requires_e2e(&json!({"workflow": "dev", "e2e_waived": 1})));
    }

    #[test]
    fn diagnose_requires_e2e_and_cannot_be_waived() {
        assert!(require_e2e_workflow("diagnose"));
        assert!(!e2e_waiver_allowed("diagnose"));
        // standard / dev (and legacy empty workflow) remain waivable.
        assert!(e2e_waiver_allowed("standard"));
        assert!(e2e_waiver_allowed("dev"));
        assert!(e2e_waiver_allowed(""));
        assert!(!e2e_waiver_allowed("review"));
        // A stray e2e_waived flag on a diagnose task is ignored: E2E stays required.
        assert!(task_requires_e2e(&json!({"workflow": "diagnose"})));
        assert!(task_requires_e2e(&json!({"workflow": "diagnose", "e2e_waived": 0})));
        assert!(task_requires_e2e(&json!({"workflow": "diagnose", "e2e_waived": 1})));
        // Non-E2E workflows stay not required even with the flag.
        assert!(!task_requires_e2e(&json!({"workflow": "review", "e2e_waived": 1})));
        assert!(!task_requires_e2e(&json!({"workflow": "doc", "e2e_waived": 0})));
    }

    #[test]
    fn ops_write_does_not_require_e2e() {
        // ops_write defaults to Builder → Reviewer only; E2E / Tester are never required.
        assert!(!require_e2e_workflow("ops_write"));
        assert!(!e2e_waiver_allowed("ops_write"));
        assert!(!task_requires_e2e(&json!({"workflow": "ops_write"})));
        assert!(!task_requires_e2e(&json!({"workflow": "ops_write", "e2e_waived": 0})));
        assert!(!task_requires_e2e(&json!({"workflow": "ops_write", "e2e_waived": 1})));
        // The E2E-requiring lanes are unchanged.
        for wf in ["", "standard", "dev", "diagnose"] {
            assert!(require_e2e_workflow(wf), "{wf:?} still requires E2E");
        }
    }


    #[test]
    fn remote_profile_parses_and_serializes() {
        let ws = temp_ws("remote_profile");
        let prof = json!({
            "version": 1,
            "remote": {"baseUrl": "https://staging.example.com/", "commits": [{"repo": "web", "commit": "abcdef1"}]},
            "test": "node t.cjs"
        });
        fs::write(ws.join(PROFILE_NAME), prof.to_string()).unwrap();
        let p = load_profile(&ws.to_string_lossy()).unwrap().unwrap();
        let r = p.remote.as_ref().expect("remote config");
        assert_eq!(r.base_url, "https://staging.example.com");
        assert_eq!(r.commits.len(), 1);
        let pj = profile_json(&p);
        assert_eq!(pj["remote"]["baseUrl"], json!("https://staging.example.com"));
        let ov = make_env_overlay(&p, &HashMap::new(), None, "venv_r", &ws.to_string_lossy());
        assert!(ov.iter().any(|(k, v)| k == "PUCK_VERIFY_BASE_URL" && v == "https://staging.example.com"));
        assert!(ov.iter().any(|(k, v)| k == "PUCK_VERIFY_MODE" && v == "remote"));
        // remote + services are mutually exclusive; non-http remote URL rejected
        fs::write(ws.join(PROFILE_NAME), json!({"version":1,"remote":{"baseUrl":"https://x.test"},"services":[{"name":"web","command":"node s.js"}],"test":"node t.cjs"}).to_string()).unwrap();
        assert!(load_profile(&ws.to_string_lossy()).is_err());
        fs::write(ws.join(PROFILE_NAME), json!({"version":1,"remote":{"baseUrl":"ftp://x"},"test":"node t.cjs"}).to_string()).unwrap();
        assert!(load_profile(&ws.to_string_lossy()).is_err());
    }

    #[test]
    fn precheck_gate_requires_docs_and_explicit_verdict() {
        let ws = temp_ws("precheck");
        fs::create_dir_all(ws.join("verification/e2e")).unwrap();
        let g = gate_after_tester_pre(&ws.to_string_lossy(), 1, true, true);
        assert_eq!(g["pass"], json!(false));
        assert!(g["errors"].as_array().unwrap().iter().any(|e| e.as_str().unwrap_or("").contains("precheck.md")));
        fs::write(ws.join("verification/precheck.md"), "预验收：单测与集成测试执行记录、逐 AC 预检、待测试环境验证项，详见日志。").unwrap();
        fs::write(ws.join("verification/e2e/ENVIRONMENT.md"), "环境分析：deploy 模式，需要部署 web、api、worker 到专用测试环境，依赖由测试环境提供。").unwrap();
        fs::write(ws.join("verification/e2e/DEPLOY_REQUEST.md"), "部署请求：web feature/x @ abc1234；api feature/x @ def5678；验证开关与 CR。").unwrap();
        let g = gate_after_tester_pre(&ws.to_string_lossy(), 1, true, true);
        assert_eq!(g["pass"], json!(true), "errors: {}", g["errors"]);
        assert_eq!(g["source"], json!("precheck"));
        // missing explicit VERDICT fails closed
        let g = gate_after_tester_pre(&ws.to_string_lossy(), 1, true, false);
        assert_eq!(g["pass"], json!(false));
        // docs present but text FAIL
        let g = gate_after_tester_pre(&ws.to_string_lossy(), 1, false, true);
        assert_eq!(g["pass"], json!(false));
    }

    #[test]
    fn remote_gate_checks_url_commits_and_report_mode() {
        let ws = temp_ws("remote_gate");
        fs::create_dir_all(ws.join("verification/e2e")).unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE task_deliverables (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, stage_seq INTEGER DEFAULT 0, type TEXT, label TEXT, required INTEGER DEFAULT 1, status TEXT DEFAULT 'pending', value TEXT, url TEXT, external_id TEXT, title TEXT, detail TEXT, evidence TEXT, attempt_no INTEGER DEFAULT 0, run_id TEXT, checked_at INTEGER, created_at INTEGER);").unwrap();
        conn.execute("INSERT INTO task_deliverables(id,task_id,stage_seq,type,status,value,evidence,created_at) VALUES('d1','t1',1,'git_branch','verified',?,'',1)", rusqlite::params![json!([{"repo":"web","branch":"feature/x","head":"abcdef1234567890"},{"repo":"api","branch":"feature/x","head":"1234567890abcdef"}]).to_string()]).unwrap();
        let commit = "abcdef1234567890";
        fs::write(ws.join(PROFILE_NAME), json!({"version":1,"remote":{"baseUrl":"https://staging.example.com","commits":[{"repo":"web","commit":commit},{"repo":"api","commit":"1234567890abcdef"}]},"test":"node t.cjs"}).to_string()).unwrap();
        let mut report = sample_report();
        report["environment"] = json!({"mode":"remote","baseUrl":"https://staging.example.com","deployment":{"commits":[{"repo":"web","commit":commit},{"repo":"api","commit":"1234567890abcdef"}]}});
        fs::write(ws.join(REPORT_REL), report.to_string()).unwrap();
        let task = json!({
            "id":"t1",
            "e2e_deploy": json!({"url":"https://staging.example.com","commits":[{"repo":"web","commit":commit},{"repo":"api","commit":"1234567890abcdef"}]}).to_string(),
            "project_snapshot": json!({"e2eConfig":{"deploy":{"allowedHosts":["staging.example.com"]}}}).to_string()
        });
        let errs = remote_e2e_problems_v2(&conn, &ws.to_string_lossy(), &task);
        assert!(errs.is_empty(), "expected clean, got: {:?}", errs);
        // stale deployed commit → mismatch
        let mut stale = task.clone(); stale["e2e_deploy"] = json!({"url":"https://staging.example.com","commits":[{"repo":"web","commit":"deadbeef"},{"repo":"api","commit":"1234567890abcdef"}]});
        let errs = remote_e2e_problems_v2(&conn, &ws.to_string_lossy(), &stale);
        assert!(errs.iter().any(|e| e.contains("不一致") || e.contains("未在部署门确认")), "got: {:?}", errs);
        // report baseUrl mismatch
        report["environment"]["baseUrl"] = json!("https://other.test");
        fs::write(ws.join(REPORT_REL), report.to_string()).unwrap();
        let errs = remote_e2e_problems_v2(&conn, &ws.to_string_lossy(), &task);
        assert!(errs.iter().any(|e| e.contains("baseUrl")), "got: {:?}", errs);
        // report mode must be remote
        report["environment"]["baseUrl"] = json!("https://staging.example.com");
        report["environment"]["mode"] = json!("local");
        fs::write(ws.join(REPORT_REL), report.to_string()).unwrap();
        let errs = remote_e2e_problems_v2(&conn, &ws.to_string_lossy(), &task);
        assert!(errs.iter().any(|e| e.contains("mode")), "got: {:?}", errs);
        // disallowed host
        let mut badhost = task.clone(); badhost["e2e_deploy"] = json!({"url":"https://prod.example.com","commits":[]});
        let errs = remote_e2e_problems_v2(&conn, &ws.to_string_lossy(), &badhost);
        assert!(errs.iter().any(|e| e.contains("白名单")), "got: {:?}", errs);
    }
}
