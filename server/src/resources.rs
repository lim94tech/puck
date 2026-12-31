use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::db::{ensure_main_session, get_settings, new_id, now_ms, q, q1, update_settings};
use crate::prompts::{default_instructions, role_desc, role_label, role_title, AGENT_ROLES};

pub const DEFAULT_GROUP_ID: &str = "default";

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn parse_obj(v: Option<&Value>) -> Map<String, Value> {
    match v { Some(Value::String(t)) => serde_json::from_str::<Value>(t).ok().and_then(|x| x.as_object().cloned()).unwrap_or_default(), Some(Value::Object(m)) => m.clone(), _ => Map::new() }
}

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------
pub fn list_groups(conn: &rusqlite::Connection) -> Vec<Value> {
    q(conn, "SELECT g.*, (SELECT COUNT(*) FROM tasks t WHERE t.group_id=g.id AND COALESCE(t.schedule_id,'')='') AS taskCount, (SELECT COUNT(*) FROM tasks t WHERE t.group_id=g.id AND COALESCE(t.schedule_id,'')='' AND t.status NOT IN ('done','cancelled','archived')) AS activeCount, (SELECT id FROM sessions s WHERE s.kind='main' AND s.group_id=g.id AND s.status='active' ORDER BY s.created_at DESC LIMIT 1) AS mainSessionId FROM groups g ORDER BY g.created_at, g.name", &[])
        .into_iter().map(decorate_group).collect()
}

/// Attach the public logo URL derived from the stored file name. The file name changes on
/// every upload, so the URL doubles as a cache-buster without touching other group fields.
pub fn decorate_group(mut g: Value) -> Value {
    let logo = g.get("logo").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|x| x.to_string());
    match (g.get("id").and_then(|v| v.as_str()), logo) {
        (Some(id), Some(logo)) => { g["logoUrl"] = json!(format!("/api/groups/{}/logo?v={}", urlencoding::encode(id), urlencoding::encode(&logo))); }
        _ => { g["logoUrl"] = Value::Null; }
    }
    let days = g.get("auto_archive_days").and_then(|v| v.as_i64()).filter(|d| (1..=365).contains(d)).unwrap_or(7);
    let retention = g.get("schedule_artifact_retention_days").and_then(|v| v.as_i64()).filter(|d| (0..=3650).contains(d)).unwrap_or(30);
    if let Some(o) = g.as_object_mut() {
        o.insert("autoArchiveDays".into(), json!(days));
        o.insert("scheduleArtifactRetentionDays".into(), json!(retention));
    }
    g
}

pub fn active_group_id(conn: &rusqlite::Connection, cfg: &Config) -> String {
    let st = get_settings(conn, cfg);
    if let Some(id) = st.get("activeGroupId").and_then(|v| v.as_str()) {
        if q1(conn, "SELECT id FROM groups WHERE id=?", &[&id]).is_some() { return id.to_string(); }
    }
    q1(conn, "SELECT id FROM groups ORDER BY created_at LIMIT 1", &[]).and_then(|g| g.get("id").and_then(|v| v.as_str()).map(|x| x.to_string())).unwrap_or_else(|| DEFAULT_GROUP_ID.to_string())
}

pub fn active_group(conn: &rusqlite::Connection, cfg: &Config) -> Option<Value> {
    q1(conn, "SELECT * FROM groups WHERE id=?", &[&active_group_id(conn, cfg)]).map(decorate_group)
}

pub fn set_active_group(conn: &rusqlite::Connection, cfg: &Config, id: &str) -> Result<Value, String> {
    let Some(g) = q1(conn, "SELECT * FROM groups WHERE id=?", &[&id]) else { return Err("工作空间不存在".into()) };
    let mut p = Map::new(); p.insert("activeGroupId".into(), json!(id));
    update_settings(conn, cfg, &p)?;
    Ok(decorate_group(g))
}

pub fn create_group(conn: &rusqlite::Connection, cfg: &Config, name: &str, description: &str) -> Result<Value, String> {
    let clean = name.trim().chars().take(40).collect::<String>();
    if clean.is_empty() { return Err("请填写工作空间名称".into()); }
    if q1(conn, "SELECT id FROM groups WHERE name=?", &[&clean]).is_some() { return Err("已存在同名工作空间".into()); }
    let id = new_id("grp"); let ts = now_ms();
    conn.execute("INSERT INTO groups(id, name, description, color, created_at, updated_at) VALUES(?,?,?,?,?,?)", rusqlite::params![id, clean, description.chars().take(200).collect::<String>(), "#c2542c", ts, ts]).map_err(|e| e.to_string())?;
    seed_group_defaults(conn, cfg, &id);
    ensure_main_session(conn, cfg, &id);
    crate::db::ensure_group_task_prefixes(conn);
    q1(conn, "SELECT * FROM groups WHERE id=?", &[&id]).map(decorate_group).ok_or("组创建失败".into())
}

/// Lowercase DNS-label-ish prefix. Accepts mixed case input for convenience and normalises it.
pub fn normalize_group_slug(raw: &str) -> Result<String, String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() { return Err("请填写工作空间前缀（slug）".into()); }
    if clean.chars().count() > 16 { return Err("工作空间前缀最多 16 位".into()); }
    if !clean.chars().next().map(|c| c.is_ascii_lowercase()).unwrap_or(false) { return Err("工作空间前缀需以小写字母开头".into()); }
    if !clean.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') { return Err("工作空间前缀只能包含小写字母、数字与连字符".into()); }
    if clean.ends_with('-') || clean.contains("--") { return Err("工作空间前缀不能以连字符结尾，也不能包含连续连字符".into()); }
    if clean == "t" { return Err("前缀 t 为历史任务编号保留，请换一个".into()); }
    Ok(clean)
}

/// Validate a slug and check it against every group (case-insensitively). `exclude_id`
/// allows a group to keep its current slug while updating other fields.
pub fn validate_group_slug(conn: &rusqlite::Connection, raw: &str, exclude_id: Option<&str>) -> Result<String, String> {
    let slug = normalize_group_slug(raw)?;
    let clash = q(conn, "SELECT id, slug, task_prefix FROM groups", &[]).into_iter().any(|g| {
        let gid = s(&g, "id");
        if exclude_id == Some(gid.as_str()) { return false; }
        let gs = s(&g, "slug").to_ascii_lowercase();
        let gp = s(&g, "task_prefix").to_ascii_lowercase();
        gs == slug || gp == slug
    });
    if clash { return Err(format!("前缀「{}」已被其他工作空间使用", slug)); }
    Ok(slug)
}

pub fn update_group(conn: &rusqlite::Connection, id: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    let Some(g) = q1(conn, "SELECT * FROM groups WHERE id=?", &[&id]) else { return Err("工作空间不存在".into()); };
    let name = patch.get("name").and_then(|v| v.as_str()).map(|x| x.trim().chars().take(40).collect::<String>()).unwrap_or_else(|| s(&g, "name"));
    if name.is_empty() { return Err("请填写工作空间名称".into()); }
    if q1(conn, "SELECT id FROM groups WHERE name=? AND id<>?", &[&name, &id]).is_some() { return Err("已存在同名工作空间".into()); }
    let desc = patch.get("description").and_then(|v| v.as_str()).map(|x| x.chars().take(200).collect::<String>()).unwrap_or_else(|| s(&g, "description"));
    let color = patch.get("color").and_then(|v| v.as_str()).map(|x| x.to_string()).or_else(|| g.get("color").and_then(|v| v.as_str()).map(|x| x.to_string()));
    let current_slug = { let x = s(&g, "slug").to_ascii_lowercase(); if x.is_empty() { s(&g, "task_prefix").to_ascii_lowercase() } else { x } };
    let slug = match patch.get("slug") {
        Some(v) => validate_group_slug(conn, v.as_str().unwrap_or(""), Some(id))?,
        None => current_slug,
    };
    let days = match patch.get("autoArchiveDays").or_else(|| patch.get("auto_archive_days")) {
        None => g.get("auto_archive_days").and_then(|v| v.as_i64()).filter(|d| (1..=365).contains(d)).unwrap_or(7),
        Some(v) => {
            let n = v.as_i64().or_else(|| v.as_str().and_then(|x| x.trim().parse::<i64>().ok()));
            match n {
                Some(n) if (1..=365).contains(&n) => n,
                _ => return Err("自动归档周期需为 1–365 的整数天".into()),
            }
        }
    };
    let retention_days = match patch.get("scheduleArtifactRetentionDays").or_else(|| patch.get("schedule_artifact_retention_days")) {
        None => g.get("schedule_artifact_retention_days").and_then(|v| v.as_i64()).filter(|d| (0..=3650).contains(d)).unwrap_or(30),
        Some(v) => {
            let n = v.as_i64().or_else(|| v.as_str().and_then(|x| x.trim().parse::<i64>().ok()));
            match n {
                Some(n) if (0..=3650).contains(&n) => n,
                _ => return Err("定时任务产物保留天数需为 0–3650 的整数天（0=不自动清理）".into()),
            }
        }
    };
    let code_prefix = slug.to_ascii_uppercase();
    conn.execute("UPDATE groups SET name=?, description=?, color=?, slug=?, task_prefix=?, auto_archive_days=?, schedule_artifact_retention_days=?, updated_at=? WHERE id=?",
        rusqlite::params![name, desc, color, slug, code_prefix, days, retention_days, now_ms(), id]).map_err(|e| e.to_string())?;
    q1(conn, "SELECT * FROM groups WHERE id=?", &[&id]).map(decorate_group).ok_or("工作空间不存在".into())
}

// ---------------------------------------------------------------------------
// Roles / instructions / executor
// ---------------------------------------------------------------------------
pub fn get_role_config(conn: &rusqlite::Connection, gid: &str, role: &str) -> Value {
    if let Some(r) = q1(conn, "SELECT * FROM role_configs WHERE group_id=? AND role=?", &[&gid, &role]) { return r; }
    json!({"group_id": gid, "role": role, "instructions": default_instructions(role), "executor": "dsh-acp", "model": Value::Null, "reasoning": Value::Null, "updated_at": Value::Null})
}

pub fn list_role_configs(conn: &rusqlite::Connection, gid: &str) -> Vec<Value> {
    for role in AGENT_ROLES {
        if q1(conn, "SELECT role FROM role_configs WHERE group_id=? AND role=?", &[&gid, &role]).is_none() {
            let _ = conn.execute("INSERT INTO role_configs(group_id, role, instructions, executor, model, updated_at) VALUES(?,?,?,?,?,?)",
                rusqlite::params![gid, role, default_instructions(role), "dsh-acp", Option::<String>::None, now_ms()]);
        }
    }
    let mut rows = q(conn, "SELECT * FROM role_configs WHERE group_id=?", &[&gid]);
    rows.sort_by_key(|r| AGENT_ROLES.iter().position(|x| *x == s(r, "role")).unwrap_or(9));
    rows.into_iter().map(|mut r| {
        let role = s(&r, "role");
        r["meta"] = json!({"label": role_label(&role), "title": role_title(&role), "desc": role_desc(&role)});
        r["defaultInstructions"] = json!(default_instructions(&role));
        r
    }).collect()
}

pub fn update_role_config(conn: &rusqlite::Connection, gid: &str, role: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    if !AGENT_ROLES.contains(&role) { return Err("未知角色".into()); }
    if q1(conn, "SELECT id FROM groups WHERE id=?", &[&gid]).is_none() { return Err("工作空间不存在".into()); }
    let cur = get_role_config(conn, gid, role);
    let instructions = patch.get("instructions").and_then(|v| v.as_str()).map(|x| x.to_string()).unwrap_or_else(|| s(&cur, "instructions"));
    if instructions.trim().is_empty() { return Err("角色指令不能为空".into()); }
    let executor = patch.get("executor").and_then(|v| v.as_str()).map(|x| x.to_string()).unwrap_or_else(|| { let e = s(&cur, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } });
    if !["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"].contains(&executor.as_str()) { return Err("不支持的执行器".into()); }
    let model: Option<String> = match patch.get("model") { Some(Value::String(x)) if !x.trim().is_empty() => Some(x.trim().to_string()), Some(_) => None, None => cur.get("model").and_then(|v| v.as_str()).map(|x| x.to_string()) };
    let reasoning: Option<String> = match patch.get("reasoning") { Some(Value::String(x)) if !x.trim().is_empty() => Some(x.trim().to_string()), Some(_) => None, None => cur.get("reasoning").and_then(|v| v.as_str()).map(|x| x.to_string()) };
    conn.execute("INSERT INTO role_configs(group_id, role, instructions, executor, model, reasoning, updated_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(group_id, role) DO UPDATE SET instructions=excluded.instructions, executor=excluded.executor, model=excluded.model, reasoning=excluded.reasoning, updated_at=excluded.updated_at",
        rusqlite::params![gid, role, instructions, executor, model, reasoning, now_ms()]).map_err(|e| e.to_string())?;
    Ok(q1(conn, "SELECT * FROM role_configs WHERE group_id=? AND role=?", &[&gid, &role]).unwrap_or(Value::Null))
}

pub fn reset_role_config(conn: &rusqlite::Connection, gid: &str, role: &str) -> Result<Value, String> {
    let mut p = Map::new(); p.insert("instructions".into(), json!(default_instructions(role))); p.insert("executor".into(), json!("dsh-acp")); p.insert("model".into(), json!("")); p.insert("reasoning".into(), json!(""));
    update_role_config(conn, gid, role, &p)
}

// ---------------------------------------------------------------------------
// MCP servers
// ---------------------------------------------------------------------------
pub fn list_mcp_servers(conn: &rusqlite::Connection, gid: &str, redact: bool) -> Vec<Value> {
    let mut rows = q(conn, "SELECT * FROM mcp_servers WHERE group_id=? ORDER BY CASE WHEN source='builtin' THEN 0 ELSE 1 END, created_at, name", &[&gid]);
    if redact { for r in rows.iter_mut() { redact_mcp_in_place(r); } }
    rows
}

pub fn redact_mcp(mut row: Value) -> Value { redact_mcp_in_place(&mut row); row }

fn redact_mcp_in_place(r: &mut Value) {
    if let Some(obj) = r.as_object_mut() {
        // `args` is stored as a JSON string in SQLite for backward compatibility, but the
        // API contract is an array so the UI can render a normal command line and edit it.
        let args = match obj.get("args") {
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect::<Vec<_>>(),
            Some(Value::String(t)) => serde_json::from_str::<Vec<String>>(t).unwrap_or_else(|_| t.split_whitespace().map(|x| x.to_string()).collect()),
            _ => Vec::new(),
        };
        obj.insert("args".into(), json!(args));
        let headers = parse_obj(obj.get("headers"));
        let env = parse_obj(obj.get("env"));
        let header_names: Vec<String> = headers.keys().cloned().collect();
        let env_names: Vec<String> = env.keys().cloned().collect();
        let h_masked: Map<String, Value> = headers.keys().map(|k| (k.clone(), json!("••••••••"))).collect();
        let e_masked: Map<String, Value> = env.keys().map(|k| (k.clone(), json!("••••••••"))).collect();
        obj.insert("headerNames".into(), json!(header_names));
        obj.insert("envNames".into(), json!(env_names));
        obj.insert("headerCount".into(), json!(headers.len()));
        obj.insert("envCount".into(), json!(env.len()));
        obj.insert("headers".into(), Value::Object(h_masked));
        obj.insert("env".into(), Value::Object(e_masked));
    }
}

fn clean_mcp(conn: &rusqlite::Connection, gid: &str, id: Option<&str>, patch: &Map<String, Value>) -> Result<Value, String> {
    let prev = match id { Some(i) => q1(conn, "SELECT * FROM mcp_servers WHERE id=? AND group_id=?", &[&i, &gid]), None => None };
    if let Some(p) = &prev {
        if s(p, "source") == "builtin" {
            // Built-in capabilities are provisioned by the platform: the UI may only toggle them.
            if !patch.keys().all(|k| k == "enabled") {
                return Err("平台内置 MCP 由平台统一维护，仅支持启用 / 停用".into());
            }
            let enabled = match patch.get("enabled") {
                Some(Value::Bool(b)) => *b,
                Some(Value::Number(n)) => n.as_i64().unwrap_or(1) != 0,
                _ => p.get("enabled").and_then(|v| v.as_i64()).unwrap_or(1) != 0,
            };
            conn.execute("UPDATE mcp_servers SET enabled=?, updated_at=? WHERE id=? AND group_id=?",
                rusqlite::params![if enabled { 1 } else { 0 }, now_ms(), s(p, "id"), gid]).map_err(|e| e.to_string())?;
            return Ok(redact_mcp(q1(conn, "SELECT * FROM mcp_servers WHERE id=?", &[&s(p, "id")]).unwrap_or(Value::Null)));
        }
    }
    let prev_headers = prev.as_ref().map(|p| parse_obj(p.get("headers"))).unwrap_or_default();
    let prev_env = prev.as_ref().map(|p| parse_obj(p.get("env"))).unwrap_or_default();
    let name = patch.get("name").and_then(|v| v.as_str()).map(|x| x.trim().chars().take(32).collect::<String>()).or_else(|| prev.as_ref().map(|p| s(p, "name"))).unwrap_or_default();
    if name.is_empty() { return Err("请填写 MCP 名称".into()); }
    let transport = patch.get("transport").and_then(|v| v.as_str()).or_else(|| prev.as_ref().map(|p| if s(p, "transport") == "stdio" { "stdio" } else { "http" })).unwrap_or("http").to_string();
    let mut headers = prev_headers.clone();
    if let Some(h) = patch.get("headers") {
        let mut map = Map::new();
        if let Some(m) = h.as_object() { for (k, v) in m { let val = v.as_str().unwrap_or(""); map.insert(k.clone(), json!(if val.contains('•') { prev_headers.get(k).cloned().unwrap_or(json!("")) } else { json!(val) })); } }
        headers = map;
    }
    let mut env = prev_env.clone();
    if let Some(e) = patch.get("env") {
        let mut map = Map::new();
        if let Some(m) = e.as_object() { for (k, v) in m { let val = v.as_str().unwrap_or(""); map.insert(k.clone(), json!(if val.contains('•') { prev_env.get(k).cloned().unwrap_or(json!("")) } else { json!(val) })); } }
        env = map;
    }
    let url = patch.get("url").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).or_else(|| prev.as_ref().map(|p| s(p, "url"))).unwrap_or_default();
    let command = patch.get("command").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).or_else(|| prev.as_ref().map(|p| s(p, "command"))).unwrap_or_default();
    if transport == "http" && !(url.starts_with("http://") || url.starts_with("https://")) { return Err("HTTP MCP 需要合法的 http(s) URL".into()); }
    if transport == "stdio" && command.is_empty() { return Err("stdio MCP 需要 command".into()); }
    let args: Vec<String> = match patch.get("args") {
        Some(Value::Array(a)) => a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect(),
        Some(Value::String(t)) => t.split_whitespace().map(|x| x.to_string()).collect(),
        _ => prev.as_ref().and_then(|p| p.get("args").and_then(|a| a.as_str())).and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()).unwrap_or_default(),
    };
    let enabled: i64 = match patch.get("enabled") { Some(Value::Bool(b)) => if *b { 1 } else { 0 }, Some(Value::Number(n)) => if n.as_i64().unwrap_or(0) != 0 { 1 } else { 0 }, _ => prev.as_ref().and_then(|p| p.get("enabled").and_then(|v| v.as_i64())).unwrap_or(1) };
    let description = patch.get("description").and_then(|v| v.as_str()).map(|x| x.chars().take(300).collect::<String>()).or_else(|| prev.as_ref().map(|p| s(p, "description"))).unwrap_or_default();
    let headers_str = if transport == "http" && !headers.is_empty() { Some(Value::Object(headers).to_string()) } else { None };
    let env_str = if transport == "stdio" && !env.is_empty() { Some(Value::Object(env).to_string()) } else { None };
    let args_str = if transport == "stdio" { Some(json!(args).to_string()) } else { None };
    let url_opt = if transport == "http" { Some(url.clone()) } else { None };
    let cmd_opt = if transport == "stdio" { Some(command.clone()) } else { None };
    if let Some(i) = id {
        if let Some(dup) = q1(conn, "SELECT id FROM mcp_servers WHERE group_id=? AND name=? AND id<>?", &[&gid, &name, &i]) { let _ = dup; return Err("同名 MCP 已存在".into()); }
        conn.execute("UPDATE mcp_servers SET name=?, description=?, transport=?, url=?, headers=?, command=?, args=?, env=?, enabled=?, updated_at=? WHERE id=? AND group_id=?",
            rusqlite::params![name, description, transport, url_opt, headers_str, cmd_opt, args_str, env_str, enabled, now_ms(), i, gid]).map_err(|e| e.to_string())?;
        Ok(redact_mcp(q1(conn, "SELECT * FROM mcp_servers WHERE id=?", &[&i]).unwrap_or(Value::Null)))
    } else {
        if q1(conn, "SELECT id FROM mcp_servers WHERE group_id=? AND name=?", &[&gid, &name]).is_some() { return Err("同名 MCP 已存在".into()); }
        let id = new_id("mcp"); let ts = now_ms();
        conn.execute("INSERT INTO mcp_servers(id, group_id, name, description, transport, url, headers, command, args, env, enabled, source, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, gid, name, description, transport, url_opt, headers_str, cmd_opt, args_str, env_str, enabled, "manual", ts, ts]).map_err(|e| e.to_string())?;
        Ok(redact_mcp(q1(conn, "SELECT * FROM mcp_servers WHERE id=?", &[&id]).unwrap_or(Value::Null)))
    }
}

pub fn create_mcp_server(conn: &rusqlite::Connection, gid: &str, patch: &Map<String, Value>) -> Result<Value, String> { clean_mcp(conn, gid, None, patch) }
pub fn update_mcp_server(conn: &rusqlite::Connection, gid: &str, id: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    if q1(conn, "SELECT id FROM mcp_servers WHERE id=? AND group_id=?", &[&id, &gid]).is_none() { return Err("MCP 不存在".into()); }
    clean_mcp(conn, gid, Some(id), patch)
}
pub fn delete_mcp_server(conn: &rusqlite::Connection, gid: &str, id: &str) -> Result<Value, String> {
    if let Some(row) = q1(conn, "SELECT * FROM mcp_servers WHERE id=? AND group_id=?", &[&id, &gid]) {
        if s(&row, "source") == "builtin" {
            return Err("平台内置 MCP 不能删除，只能停用".into());
        }
        conn.execute("DELETE FROM mcp_servers WHERE id=? AND group_id=?", rusqlite::params![id, gid]).map_err(|e| e.to_string())?;
    }
    Ok(json!({"ok": true}))
}

pub fn acp_mcp_servers(conn: &rusqlite::Connection, gid: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM mcp_servers WHERE group_id=? AND enabled=1 ORDER BY CASE WHEN source='builtin' THEN 0 ELSE 1 END, created_at", &[&gid]).into_iter().map(|r| {
        let raw_name = s(&r, "name"); let name: String = raw_name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(32).collect();
        let name = if name.is_empty() { "mcp".to_string() } else { name };
        if s(&r, "transport") == "stdio" {
            let env = parse_obj(r.get("env"));
            json!({"type":"stdio","name":name,"command":s(&r,"command"),"args": r.get("args").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()).unwrap_or_default(), "env": env.into_iter().map(|(k,v)| json!({"name":k,"value":v.as_str().unwrap_or("")})).collect::<Vec<_>>()})
        } else {
            let headers = parse_obj(r.get("headers"));
            json!({"type":"http","name":name,"url":s(&r,"url"),"headers": headers.into_iter().map(|(k,v)| json!({"name":k,"value":v.as_str().unwrap_or("")})).collect::<Vec<_>>()})
        }
    }).collect()
}

// ---------------------------------------------------------------------------
// Platform built-in MCP capabilities
// ---------------------------------------------------------------------------
/// A platform-managed MCP capability, seeded into every workspace by server startup.
/// The command is resolved from `command_env`, then `PATH`, then the known agent-node paths.
#[derive(Clone, Debug)]
struct BuiltinMcpSpec {
    name: &'static str,
    description: &'static str,
    command_env: &'static str,
    default_command: &'static str,
    args: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
}

const BUILTIN_MCP_SPECS: &[BuiltinMcpSpec] = &[
    BuiltinMcpSpec {
        name: "playwright",
        description: "Playwright 浏览器自动化：打开网页、点击、输入、截图、检查页面",
        command_env: "PUCK_PLAYWRIGHT_MCP_BIN",
        default_command: "playwright-mcp",
        // Server deployments usually have no Google Chrome: use Playwright's bundled Chromium.
        args: &["--browser", "chromium", "--headless", "--no-sandbox", "--isolated"],
        env: &[],
    },
    BuiltinMcpSpec {
        name: "drawio",
        description: "draw.io 图表：生成可编辑的 .drawio 文件，或在 draw.io 编辑器中打开图表链接",
        command_env: "PUCK_DRAWIO_MCP_BIN",
        default_command: "drawio-mcp",
        args: &[],
        // Headless server: return the editor URL instead of trying to open a local browser.
        env: &[("DRAWIO_BROWSER", "off")],
    },
];

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn resolve_builtin_command(spec: &BuiltinMcpSpec) -> Option<String> {
    if let Ok(p) = std::env::var(spec.command_env) {
        let p = p.trim();
        if !p.is_empty() { return Some(p.to_string()); }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(spec.default_command);
            if is_executable_file(&cand) { return Some(cand.to_string_lossy().to_string()); }
        }
    }
    [PathBuf::from("/usr/local/bin").join(spec.default_command)]
        .iter().find(|p| is_executable_file(p)).map(|p| p.to_string_lossy().to_string())
}

#[derive(Clone, Debug)]
struct ResolvedBuiltinMcp {
    name: &'static str,
    description: &'static str,
    command: Option<String>,
    default_command: &'static str,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

fn resolved_builtin_mcps(specs: &[BuiltinMcpSpec]) -> Vec<ResolvedBuiltinMcp> {
    specs.iter().map(|spec| ResolvedBuiltinMcp {
        name: spec.name,
        description: spec.description,
        command: resolve_builtin_command(spec),
        default_command: spec.default_command,
        args: spec.args.iter().map(|x| x.to_string()).collect(),
        env: spec.env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }).collect()
}

/// Ensure the platform built-in MCP servers exist for a workspace.
///
/// - Inserts missing built-ins (`source='builtin'`) and keeps them enabled when their
///   executable is available; seeds them disabled when it is not installed yet.
/// - Refreshes config of existing built-ins on startup while preserving the user's toggle.
/// - Adopts a pre-existing user/imported MCP with the same name, preserving enabled state.
pub fn ensure_builtin_mcps(conn: &rusqlite::Connection, gid: &str) -> usize {
    ensure_builtin_mcps_resolved(conn, gid, &resolved_builtin_mcps(BUILTIN_MCP_SPECS))
}

fn ensure_builtin_mcps_resolved(conn: &rusqlite::Connection, gid: &str, specs: &[ResolvedBuiltinMcp]) -> usize {
    let mut changed = 0;
    for spec in specs {
        let args_json = serde_json::to_string(&spec.args).unwrap_or_else(|_| "[]".into());
        let env_json = if spec.env.is_empty() { None } else {
            let map: Map<String, Value> = spec.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            Some(Value::Object(map).to_string())
        };
        let existing = q1(conn, "SELECT * FROM mcp_servers WHERE group_id=? AND name=? ORDER BY CASE WHEN source='builtin' THEN 0 ELSE 1 END, created_at LIMIT 1", &[&gid, &spec.name]);
        let ts = now_ms();
        if let Some(prev) = existing {
            let prev_id = s(&prev, "id");
            let prev_source = s(&prev, "source");
            let prev_enabled = prev.get("enabled").and_then(|v| v.as_i64()).unwrap_or(1) != 0;
            let prev_command = s(&prev, "command");
            let prev_args = s(&prev, "args");
            let prev_env = prev.get("env").and_then(|v| v.as_str()).map(|x| x.to_string());
            let prev_desc = s(&prev, "description");
            let prev_transport = s(&prev, "transport");
            let (command, enabled) = if prev_source == "builtin" {
                let cmd = match &spec.command {
                    Some(c) => c.clone(),
                    None => if prev_command.is_empty() { spec.default_command.to_string() } else { prev_command.clone() },
                };
                // Rows seeded while the binary was missing use the bare placeholder command;
                // once the binary appears, enable them once. A user-disabled row keeps the
                // resolved path and therefore stays disabled.
                let auto_enable = !prev_enabled && spec.command.is_some()
                    && (prev_command.is_empty() || prev_command == spec.default_command);
                (cmd, prev_enabled || auto_enable)
            } else {
                // Adopt a same-name user/imported entry without overriding their toggle.
                let cmd = match &spec.command {
                    Some(c) => c.clone(),
                    None => if prev_command.is_empty() { spec.default_command.to_string() } else { prev_command.clone() },
                };
                (cmd, prev_enabled)
            };
            let unchanged = prev_source == "builtin"
                && prev_transport == "stdio"
                && prev_command == command
                && prev_desc == spec.description
                && prev_args == args_json
                && prev_env == env_json
                && prev_enabled == enabled;
            if unchanged { continue; }
            let _ = conn.execute(
                "UPDATE mcp_servers SET description=?, transport='stdio', url=NULL, headers=NULL, command=?, args=?, env=?, enabled=?, source='builtin', updated_at=? WHERE id=? AND group_id=?",
                rusqlite::params![spec.description, command, args_json, env_json, if enabled { 1 } else { 0 }, ts, prev_id, gid],
            );
            changed += 1;
        } else {
            let command = spec.command.clone().unwrap_or_else(|| spec.default_command.to_string());
            let enabled = spec.command.is_some();
            let id = new_id("mcp");
            let _ = conn.execute(
                "INSERT INTO mcp_servers(id, group_id, name, description, transport, url, headers, command, args, env, enabled, source, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                rusqlite::params![id, gid, spec.name, spec.description, "stdio", Option::<String>::None, Option::<String>::None, command, args_json, env_json, if enabled { 1 } else { 0 }, "builtin", ts, ts],
            );
            changed += 1;
        }
    }
    changed
}

/// Resolve an MCP config for a connectivity probe without persisting anything.
/// Accepts the same shape as `create_mcp_server` / `update_mcp_server` plus an
/// optional `id`: masked secrets (`••`) fall back to the stored server's values,
/// exactly like `clean_mcp` does on save.
pub fn resolve_mcp_test_config(conn: &rusqlite::Connection, gid: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    let id = patch.get("id").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let prev = if let Some(i) = &id {
        Some(q1(conn, "SELECT * FROM mcp_servers WHERE id=? AND group_id=?", &[i, &gid]).ok_or_else(|| "MCP 不存在".to_string())?)
    } else { None };
    let prev_ref = prev.as_ref();
    let prev_s = |k: &str| prev_ref.map(|p| s(p, k)).unwrap_or_default();
    let prev_headers = prev_ref.map(|p| parse_obj(p.get("headers"))).unwrap_or_default();
    let prev_env = prev_ref.map(|p| parse_obj(p.get("env"))).unwrap_or_default();

    let name = patch.get("name").and_then(|v| v.as_str()).map(|x| x.trim().chars().take(32).collect::<String>()).filter(|x| !x.is_empty()).unwrap_or_else(|| prev_s("name"));
    let transport = patch.get("transport").and_then(|v| v.as_str()).map(|x| x.to_string())
        .or_else(|| prev_ref.map(|p| if s(p, "transport") == "stdio" { "stdio".to_string() } else { "http".to_string() }))
        .unwrap_or_else(|| "http".into());
    let mut headers = prev_headers.clone();
    if let Some(h) = patch.get("headers") {
        let mut map = Map::new();
        if let Some(m) = h.as_object() {
            for (k, v) in m {
                let val = v.as_str().unwrap_or("");
                map.insert(k.clone(), if val.contains('•') { prev_headers.get(k).cloned().unwrap_or(json!("")) } else { json!(val) });
            }
        }
        headers = map;
    }
    let mut env = prev_env.clone();
    if let Some(e) = patch.get("env") {
        let mut map = Map::new();
        if let Some(m) = e.as_object() {
            for (k, v) in m {
                let val = v.as_str().unwrap_or("");
                map.insert(k.clone(), if val.contains('•') { prev_env.get(k).cloned().unwrap_or(json!("")) } else { json!(val) });
            }
        }
        env = map;
    }
    let url = patch.get("url").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).unwrap_or_else(|| prev_s("url"));
    let command = patch.get("command").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).unwrap_or_else(|| prev_s("command"));
    if transport == "http" && !(url.starts_with("http://") || url.starts_with("https://")) { return Err("HTTP MCP 需要合法的 http(s) URL".into()); }
    if transport == "stdio" && command.is_empty() { return Err("stdio MCP 需要 command".into()); }
    let args: Vec<String> = match patch.get("args") {
        Some(Value::Array(a)) => a.iter().map(|x| x.as_str().unwrap_or("").to_string()).filter(|x| !x.is_empty()).collect(),
        Some(Value::String(t)) => t.split_whitespace().map(|x| x.to_string()).collect(),
        _ => prev_ref.and_then(|p| p.get("args").and_then(|a| a.as_str())).and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()).unwrap_or_default(),
    };
    Ok(json!({
        "id": id, "name": name, "transport": transport,
        "url": if transport == "http" { url } else { String::new() },
        "headers": headers,
        "command": if transport == "stdio" { command } else { String::new() },
        "args": args, "env": env,
    }))
}

pub fn import_runtime_mcp(conn: &rusqlite::Connection, cfg: &Config, gid: &str) -> Value {
    let mut imported = 0; let mut skipped = 0;
    let Ok(text) = fs::read_to_string(&cfg.runtime_mcp_config) else { return json!({"imported":0,"skipped":0,"file":cfg.runtime_mcp_config.to_string_lossy()}); };
    let Ok(cfgv) = serde_json::from_str::<Value>(&text) else { return json!({"imported":0,"skipped":0,"error":"parse error"}); };
    let servers = cfgv.get("mcpServers").and_then(|v| v.as_object()).cloned()
        .or_else(|| cfgv.get("mcp").and_then(|m| m.get("servers")).and_then(|v| v.as_object()).cloned()).unwrap_or_default();
    for (name, def) in servers {
        if q1(conn, "SELECT id FROM mcp_servers WHERE group_id=? AND name=?", &[&gid, &name]).is_some() { skipped += 1; continue; }
        if BUILTIN_MCP_SPECS.iter().any(|b| b.name == name) { skipped += 1; continue; }
        let typ = def.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let is_http = typ == "http" || typ == "streamable-http" || (def.get("command").is_none() && def.get("url").is_some());
        let transport = if is_http { "http" } else { "stdio" };
        let headers = def.get("headers").and_then(|v| v.as_object()).map(|m| Value::Object(m.clone()).to_string());
        let env = def.get("env").and_then(|v| v.as_object()).map(|m| Value::Object(m.clone()).to_string());
        let enabled = if name == "demo-docs" { 1 } else { 0 };
        let args_str = def.get("args").map(|v| v.to_string());
        let _ = conn.execute("INSERT INTO mcp_servers(id, group_id, name, description, transport, url, headers, command, args, env, enabled, source, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![new_id("mcp"), gid, name, format!("从本机 ~/.config/mcp/mcp.json 导入（{}）", transport),
                transport, if transport == "http" { def.get("url").and_then(|v| v.as_str()) } else { None }, if transport == "http" { headers } else { None },
                if transport == "stdio" { def.get("command").and_then(|v| v.as_str()) } else { None }, if transport == "stdio" { args_str } else { None }, if transport == "stdio" { env } else { None }, enabled, "runtime-import", now_ms(), now_ms()]);
        imported += 1;
    }
    json!({"imported": imported, "skipped": skipped, "file": cfg.runtime_mcp_config.to_string_lossy()})
}

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------
fn parse_frontmatter_desc(md: &str) -> String {
    if !md.starts_with("---") { return String::new(); }
    let parts: Vec<&str> = md.splitn(3, "---").collect();
    if parts.len() < 3 { return String::new(); }
    let fm = parts[1];
    for line in fm.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("description:") {
            let v = rest.trim().trim_matches(|c| c == '\'' || c == '"');
            if !v.is_empty() && v != ">" && v != "|" { return v.chars().take(500).collect(); }
        }
    }
    // folded block
    let mut in_desc = false; let mut out = String::new();
    for line in fm.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("description:") { if rest.trim() == ">" || rest.trim() == "|" { in_desc = true; continue; } }
        if in_desc { if line.starts_with(' ') || line.starts_with('\t') { if !out.is_empty() { out.push(' '); } out.push_str(t); } else { break; } }
    }
    out.chars().take(500).collect()
}

// ---------------------------------------------------------------------------
// Skill extra files (scripts / docs / templates …)
// ---------------------------------------------------------------------------
pub const MAX_SKILL_FILES: usize = 60;
pub const MAX_SKILL_FILE_BYTES: usize = 512 * 1024;
pub const MAX_SKILL_FILES_TOTAL_BYTES: usize = 2 * 1024 * 1024;

fn skill_file_error(msg: &str) -> String { msg.to_string() }

/// Normalize + validate a relative file path inside a skill directory.
/// Rejects absolute paths, traversal, empty segments, control chars, `.git`, SKILL.md.
pub fn normalize_skill_file_path(raw: &str) -> Result<String, String> {
    let mut p = raw.trim().replace('\\', "/");
    if p.ends_with('/') { return Err(skill_file_error("文件路径要写到具体文件名，不能是目录（例如 scripts/check.sh）")); }
    while let Some(rest) = p.strip_prefix("./") { p = rest.to_string(); }
    let p = p.to_string();
    if p.is_empty() { return Err(skill_file_error("文件路径不能为空")); }
    if p.starts_with('/') { return Err(skill_file_error("文件路径必须是 Skill 目录内的相对路径（不能以 / 开头）")); }
    if p.chars().count() > 160 { return Err(skill_file_error("文件路径过长（最多 160 字符）")); }
    if p.chars().any(|c| c.is_control()) { return Err(skill_file_error("文件路径不能包含控制字符")); }
    let segs: Vec<&str> = p.split('/').collect();
    for seg in &segs {
        let l = seg.to_lowercase();
        if seg.is_empty() { return Err(skill_file_error("文件路径不能包含空目录名")); }
        if *seg == "." || *seg == ".." { return Err(skill_file_error("文件路径不能包含 . 或 ..")); }
        if l == ".git" || l == "node_modules" { return Err(skill_file_error("文件路径不能写入 .git / node_modules")); }
    }
    if p.eq_ignore_ascii_case("SKILL.md") { return Err(skill_file_error("SKILL.md 请写入上方的主内容区域，不要作为附加文件")); }
    Ok(p)
}

/// Validate the API `files` field: array of {path, content}. Returns normalized entries.
pub fn normalize_skill_files(raw: &Value) -> Result<Vec<Value>, String> {
    let arr = raw.as_array().ok_or_else(|| "files 必须是文件数组 [{path, content}]".to_string())?;
    if arr.len() > MAX_SKILL_FILES { return Err(format!("附加文件最多 {} 个", MAX_SKILL_FILES)); }
    let mut out: Vec<Value> = vec![];
    let mut seen: HashSet<String> = HashSet::new();
    let mut total: usize = 0;
    for (i, item) in arr.iter().enumerate() {
        let raw_path = item.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let path = normalize_skill_file_path(raw_path).map_err(|e| format!("files[{}]: {}", i, e))?;
        let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let bytes = content.as_bytes().len();
        if bytes > MAX_SKILL_FILE_BYTES { return Err(format!("files[{}] {} 过大（单文件最多 {} KB）", i, path, MAX_SKILL_FILE_BYTES / 1024)); }
        total += bytes;
        if total > MAX_SKILL_FILES_TOTAL_BYTES { return Err(format!("附加文件总大小超过限制（最多 {} MB）", MAX_SKILL_FILES_TOTAL_BYTES / 1024 / 1024)); }
        let key = path.to_lowercase();
        if !seen.insert(key) { return Err(format!("files[{}]: 文件路径重复：{}", i, path)); }
        out.push(json!({"path": path, "content": content}));
    }
    Ok(out)
}

pub fn skill_files_from_col(raw: &str) -> Vec<Value> {
    serde_json::from_str::<Vec<Value>>(raw).unwrap_or_default()
}

/// Write extra skill files under `dest`, creating subdirectories. Any unsafe paths
/// already stored are skipped (validation happened at save time; this is defense in depth).
fn write_skill_extra_files(dest: &Path, files: &[Value]) {
    for f in files {
        let Ok(rel) = normalize_skill_file_path(&s(f, "path")) else { continue; };
        let path = dest.join(&rel);
        if let Some(parent) = path.parent() { let _ = fs::create_dir_all(parent); }
        let _ = fs::write(&path, s(f, "content"));
    }
}

pub fn list_skills(conn: &rusqlite::Connection, gid: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM skills WHERE group_id=? ORDER BY source, name", &[&gid]).into_iter().map(|mut r| {
        let len = r.get("content").and_then(|v| v.as_str()).map(|x| x.len()).unwrap_or(0);
        let files = skill_files_from_col(r.get("files").and_then(|v| v.as_str()).unwrap_or("[]"));
        if let Some(o) = r.as_object_mut() {
            o.insert("content".into(), Value::Null);
            o.insert("contentLength".into(), json!(len));
            o.insert("fileCount".into(), json!(files.len()));
            o.insert("files".into(), Value::Null); // list payload stays light; GET /api/skills/{id} returns the content
        }
        r
    }).collect()
}
pub fn get_skill(conn: &rusqlite::Connection, gid: &str, id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM skills WHERE id=? AND group_id=?", &[&id, &gid]).map(|mut r| {
        let files = skill_files_from_col(r.get("files").and_then(|v| v.as_str()).unwrap_or("[]"));
        if let Some(o) = r.as_object_mut() {
            o.insert("files".into(), Value::Array(files.clone()));
            o.insert("fileCount".into(), json!(files.len()));
        }
        r
    })
}

pub fn sync_runtime_skills(conn: &rusqlite::Connection, cfg: &Config, gid: &str) -> Value {
    let root = &cfg.runtime_skills_dir;
    let mut imported = 0; let mut updated = 0;
    if let Ok(rd) = fs::read_dir(root) {
        for ent in rd.flatten() {
            let path = ent.path();
            if !path.is_dir() { continue; }
            let md_path = path.join("SKILL.md");
            let Ok(md) = fs::read_to_string(&md_path) else { continue; };
            let name = ent.file_name().to_string_lossy().to_string();
            let desc = parse_frontmatter_desc(&md);
            let runtime_path = path.to_string_lossy().to_string();
            if let Some(prev) = q1(conn, "SELECT * FROM skills WHERE group_id=? AND name=?", &[&gid, &name]) {
                let _ = conn.execute("UPDATE skills SET description=?, content=?, runtime_path=?, updated_at=? WHERE id=?", rusqlite::params![desc, md, runtime_path, now_ms(), s(&prev, "id")]);
                updated += 1;
            } else {
                let _ = conn.execute("INSERT INTO skills(id, group_id, name, description, content, source, runtime_path, enabled, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
                    rusqlite::params![new_id("skill"), gid, name, desc, md, "runtime", runtime_path, 1, now_ms(), now_ms()]);
                imported += 1;
            }
        }
    }
    json!({"imported": imported, "updated": updated, "root": root.to_string_lossy()})
}

fn build_skill_md(name: &str, description: &str, content: &str) -> String {
    if content.trim_start().starts_with("---") { return content.to_string(); }
    format!("---\nname: {}\ndescription: {}\n---\n\n{}", name, description.replace('\n', " "), content)
}

pub fn create_skill(conn: &rusqlite::Connection, gid: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    let raw = patch.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
    let name: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(40).collect();
    if name.is_empty() { return Err("Skill 名称只能包含字母、数字、-、_".into()); }
    let content = patch.get("content").and_then(|v| v.as_str()).unwrap_or("");
    if content.trim().is_empty() { return Err("请填写 Skill 内容（SKILL.md 正文）".into()); }
    if q1(conn, "SELECT id FROM skills WHERE group_id=? AND name=?", &[&gid, &name]).is_some() { return Err("同名 Skill 已存在".into()); }
    let files = match patch.get("files") { Some(v) => normalize_skill_files(v)?, None => vec![] };
    let files_json = Value::Array(files).to_string();
    let desc = patch.get("description").and_then(|v| v.as_str()).unwrap_or("").chars().take(500).collect::<String>();
    let id = new_id("skill"); let ts = now_ms();
    conn.execute("INSERT INTO skills(id, group_id, name, description, content, source, runtime_path, enabled, created_at, updated_at, files) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, gid, name, desc, content, "custom", Option::<String>::None, 1, ts, ts, files_json]).map_err(|e| e.to_string())?;
    Ok(get_skill(conn, gid, &id).unwrap_or(Value::Null))
}

pub fn update_skill(conn: &rusqlite::Connection, gid: &str, id: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    let Some(prev) = q1(conn, "SELECT * FROM skills WHERE id=? AND group_id=?", &[&id, &gid]) else { return Err("Skill 不存在".into()); };
    let raw = patch.get("name").and_then(|v| v.as_str()).map(|x| x.trim().to_lowercase()).unwrap_or_else(|| s(&prev, "name"));
    let name: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(40).collect();
    if name.is_empty() { return Err("Skill 名称不能为空".into()); }
    if q1(conn, "SELECT id FROM skills WHERE group_id=? AND name=? AND id<>?", &[&gid, &name, &id]).is_some() { return Err("同名 Skill 已存在".into()); }
    let description = patch.get("description").and_then(|v| v.as_str()).map(|x| x.chars().take(500).collect::<String>()).unwrap_or_else(|| s(&prev, "description"));
    let content = patch.get("content").and_then(|v| v.as_str()).map(|x| x.to_string()).unwrap_or_else(|| s(&prev, "content"));
    let files_json = match patch.get("files") { Some(v) => Value::Array(normalize_skill_files(v)?).to_string(), None => s(&prev, "files") };
    let enabled: i64 = match patch.get("enabled") { Some(Value::Bool(b)) => if *b { 1 } else { 0 }, Some(Value::Number(n)) => if n.as_i64().unwrap_or(0) != 0 { 1 } else { 0 }, _ => prev.get("enabled").and_then(|v| v.as_i64()).unwrap_or(1) };
    conn.execute("UPDATE skills SET name=?, description=?, content=?, files=?, enabled=?, updated_at=? WHERE id=? AND group_id=?", rusqlite::params![name, description, content, files_json, enabled, now_ms(), id, gid]).map_err(|e| e.to_string())?;
    Ok(get_skill(conn, gid, id).unwrap_or(Value::Null))
}
pub fn delete_skill(conn: &rusqlite::Connection, gid: &str, id: &str) { let _ = conn.execute("DELETE FROM skills WHERE id=? AND group_id=?", rusqlite::params![id, gid]); }

fn copy_dir(src: &Path, dest: &Path) {
    let _ = fs::create_dir_all(dest);
    let Ok(rd) = fs::read_dir(src) else { return; };
    for ent in rd.flatten() {
        let n = ent.file_name(); let ns = n.to_string_lossy();
        if ns == ".git" || ns == "node_modules" { continue; }
        let p = ent.path(); let d = dest.join(&n);
        if p.is_dir() { copy_dir(&p, &d); } else { let _ = fs::copy(&p, &d); }
    }
}

pub fn materialize_skills(conn: &rusqlite::Connection, workspace: &str, gid: &str) -> (String, usize, Vec<String>) {
    let agents_home = Path::new(workspace).join(".agents-home");
    let roots = [agents_home.join("skills"), Path::new(workspace).join(".agents").join("skills")];
    for r in &roots { let _ = fs::remove_dir_all(r); }
    let rows = q(conn, "SELECT * FROM skills WHERE group_id=? AND enabled=1 ORDER BY name", &[&gid]);
    let mut names = vec![];
    for sk in &rows {
        let name = s(sk, "name");
        names.push(name.clone());
        for root in &roots {
            let dest = root.join(&name);
            let _ = fs::create_dir_all(&dest);
            let src = s(sk, "source"); let rp = s(sk, "runtime_path");
            if src == "runtime" && !rp.is_empty() && Path::new(&rp).exists() {
                copy_dir(Path::new(&rp), &dest);
            } else {
                let _ = fs::write(dest.join("SKILL.md"), build_skill_md(&name, &s(sk, "description"), &s(sk, "content")));
                let files = skill_files_from_col(&s(sk, "files"));
                write_skill_extra_files(&dest, &files);
            }
        }
    }
    (agents_home.to_string_lossy().to_string(), rows.len(), names)
}

// ---------------------------------------------------------------------------
// Repositories
// ---------------------------------------------------------------------------
pub fn list_repositories(conn: &rusqlite::Connection, gid: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM repositories WHERE group_id=? ORDER BY is_default DESC, created_at", &[&gid])
}
pub fn get_repository(conn: &rusqlite::Connection, gid: &str, id: &str) -> Option<Value> { q1(conn, "SELECT * FROM repositories WHERE id=? AND group_id=?", &[&id, &gid]) }

fn resolve_local_path(lp: &str) -> String {
    let t = lp.trim();
    if let Some(rest) = t.strip_prefix("~/") { return Path::new(&std::env::var("HOME").unwrap_or_default()).join(rest).to_string_lossy().to_string(); }
    Path::new(t).canonicalize().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| t.to_string())
}

pub fn create_repository(conn: &rusqlite::Connection, gid: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    let name = patch.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().chars().take(60).collect::<String>();
    if name.is_empty() { return Err("请填写代码库名称".into()); }
    if q1(conn, "SELECT id FROM repositories WHERE group_id=? AND name=?", &[&gid, &name]).is_some() { return Err("同名代码库已存在".into()); }
    let lp_raw = patch.get("localPath").or_else(|| patch.get("local_path")).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let url = patch.get("url").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if lp_raw.is_empty() && url.is_empty() { return Err("请填写 Git 地址或本机路径".into()); }
    let lp = if lp_raw.is_empty() { String::new() } else { resolve_local_path(&lp_raw) };
    if !lp.is_empty() && !Path::new(&lp).exists() { return Err(format!("本机路径不存在：{}", lp)); }
    let id = new_id("repo"); let ts = now_ms();
    conn.execute("INSERT INTO repositories(id, group_id, name, url, local_path, default_branch, description, is_default, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, gid, name, if url.is_empty() { None } else { Some(url) }, if lp.is_empty() { None } else { Some(lp) },
            patch.get("defaultBranch").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()),
            patch.get("description").and_then(|v| v.as_str()).unwrap_or("").chars().take(500).collect::<String>(),
            if patch.get("isDefault").and_then(|v| v.as_bool()).unwrap_or(false) { 1 } else { 0 }, ts, ts]).map_err(|e| e.to_string())?;
    Ok(get_repository(conn, gid, &id).unwrap_or(Value::Null))
}

pub fn update_repository(conn: &rusqlite::Connection, gid: &str, id: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    let Some(prev) = get_repository(conn, gid, id) else { return Err("代码库不存在".into()); };
    let name = patch.get("name").and_then(|v| v.as_str()).map(|x| x.trim().chars().take(60).collect::<String>()).unwrap_or_else(|| s(&prev, "name"));
    if name.is_empty() { return Err("请填写代码库名称".into()); }
    if q1(conn, "SELECT id FROM repositories WHERE group_id=? AND name=? AND id<>?", &[&gid, &name, &id]).is_some() { return Err("同名代码库已存在".into()); }
    let lp_raw = patch.get("localPath").or_else(|| patch.get("local_path")).and_then(|v| v.as_str()).map(|x| x.trim().to_string()).unwrap_or_else(|| s(&prev, "local_path"));
    let lp = if lp_raw.is_empty() { String::new() } else { resolve_local_path(&lp_raw) };
    if !lp.is_empty() && !Path::new(&lp).exists() { return Err(format!("本机路径不存在：{}", lp)); }
    let url = patch.get("url").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).unwrap_or_else(|| s(&prev, "url"));
    if lp.is_empty() && url.is_empty() { return Err("请填写 Git 地址或本机路径".into()); }
    let branch: Option<String> = match patch.get("defaultBranch") { Some(Value::String(x)) if !x.trim().is_empty() => Some(x.trim().to_string()), Some(_) => None, None => prev.get("default_branch").and_then(|v| v.as_str()).map(|x| x.to_string()) };
    let desc = patch.get("description").and_then(|v| v.as_str()).map(|x| x.chars().take(500).collect::<String>()).unwrap_or_else(|| s(&prev, "description"));
    let is_default = match patch.get("isDefault") { Some(Value::Bool(b)) => if *b { 1 } else { 0 }, _ => prev.get("is_default").and_then(|v| v.as_i64()).unwrap_or(0) };
    conn.execute("UPDATE repositories SET name=?, url=?, local_path=?, default_branch=?, description=?, is_default=?, updated_at=? WHERE id=? AND group_id=?",
        rusqlite::params![name, if url.is_empty() { None } else { Some(url) }, if lp.is_empty() { None } else { Some(lp) }, branch, desc, is_default, now_ms(), id, gid]).map_err(|e| e.to_string())?;
    Ok(get_repository(conn, gid, id).unwrap_or(Value::Null))
}
pub fn delete_repository(conn: &rusqlite::Connection, gid: &str, id: &str) { let _ = conn.execute("DELETE FROM repositories WHERE id=? AND group_id=?", rusqlite::params![id, gid]); }

fn slug_name(name: &str) -> String {
    let mut out = String::new(); let mut last_dash = false;
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            out.push(c); last_dash = c == '-';
        } else if !last_dash { out.push('-'); last_dash = true; }
    }
    out.trim_matches('-').replace("--", "-").chars().take(40).collect()
}
pub fn repo_dir_name(repo: &Value, used: &mut HashSet<String>) -> String {
    let base = { let slug = slug_name(&s(repo, "name")); if slug.is_empty() { format!("repo-{}", s(repo, "id").chars().rev().take(6).collect::<String>()) } else { slug } };
    let mut cand = base.clone(); let mut i = 2;
    while used.contains(&cand) { cand = format!("{}-{}", base, i); i += 1; }
    used.insert(cand.clone()); cand
}

pub fn resolve_repos_for_task(conn: &rusqlite::Connection, gid: &str, prompt: &str, repo_ids: Option<&Vec<String>>) -> Vec<Value> {
    let repos = list_repositories(conn, gid);
    if let Some(ids) = repo_ids {
        let set: HashSet<&String> = ids.iter().collect();
        return repos.into_iter().filter(|r| set.contains(&s(r, "id"))).collect();
    }
    repos.into_iter().filter(|r| {
        r.get("is_default").and_then(|v| v.as_i64()).unwrap_or(0) == 1
            || (!s(r, "name").is_empty() && prompt.contains(&s(r, "name")))
            || (!s(r, "url").is_empty() && prompt.contains(&s(r, "url")))
    }).collect()
}

/// Task repos with dir_name / workspace_path resolved from task.repo_dir_map.
pub fn resolve_task_repos(conn: &rusqlite::Connection, task: &Value) -> Vec<Value> {
    let gid = { let g = s(task, "group_id"); if g.is_empty() { "default".to_string() } else { g } };
    let ids: Vec<String> = task.get("repo_ids").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()).map(|a| a.to_vec()).unwrap_or_default();
    if ids.is_empty() { return vec![]; }
    let map: HashMap<String, String> = task.get("repo_dir_map").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<HashMap<String, String>>(t).ok()).unwrap_or_default();
    let repos = list_repositories(conn, &gid);
    let mut used = HashSet::new();
    let mut out = vec![];
    for r in repos {
        let id = s(&r, "id");
        if !ids.contains(&id) { continue; }
        let mut rv = r.clone();
        let dir = map.get(&id).cloned().unwrap_or_else(|| repo_dir_name(&r, &mut used));
        rv["dir_name"] = json!(dir);
        rv["workspace_path"] = json!(format!("repos/{}", dir));
        out.push(rv);
    }
    out
}

// ---------------------------------------------------------------------------
// Runtime prompt context
// ---------------------------------------------------------------------------
pub fn build_role_context(conn: &rusqlite::Connection, task: &Value, role: &str) -> String {
    let gid = { let g = s(task, "group_id"); if g.is_empty() { "default".to_string() } else { g } };
    let rc = get_role_config(conn, &gid, role);
    let mcp = q(conn, "SELECT name FROM mcp_servers WHERE group_id=? AND enabled=1 ORDER BY name", &[&gid]);
    let skills = q(conn, "SELECT name FROM skills WHERE group_id=? AND enabled=1 ORDER BY name", &[&gid]);
    let repos = resolve_task_repos(conn, task);
    let mut lines: Vec<String> = vec![
        "【运行环境与能力（由 Puck 平台注入）】".into(),
        format!("- 当前执行器：{}{}", { let e = s(&rc, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } }, rc.get("model").and_then(|v| v.as_str()).filter(|m| !m.is_empty()).map(|m| format!(" · 模型 {}", m)).unwrap_or_default()),
    ];
    if mcp.is_empty() { lines.push("- 已启用 MCP 服务器：无（可在工作台「能力 → MCP」中启用）".into()); }
    else { lines.push(format!("- 已启用 MCP 服务器（工具名形如 mcp__<name>__<tool>，可直接调用）：{}", mcp.iter().map(|m| s(m, "name")).collect::<Vec<_>>().join("、"))); }
    if skills.is_empty() { lines.push("- 可用 Skills：无".into()); }
    else { lines.push(format!("- 可用 Skills（需要时先调用 skill 工具加载完整指令）：{}", skills.iter().map(|s| s.get("name").and_then(|v| v.as_str()).unwrap_or("")).collect::<Vec<_>>().join("、"))); }
    if repos.is_empty() { lines.push("- 本任务未关联代码库（可在新建任务时选择，或在「能力 → 代码库」登记并设为默认）。".into()); }
    else {
        lines.push("- 本任务关联代码库（已检出在当前工作区 repos/ 下）：".into());
        for r in &repos {
            lines.push(format!("  · {} → {}{}{}", s(r, "name"), s(r, "workspace_path"),
                r.get("default_branch").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|b| format!("（分支 {}）", b)).unwrap_or_default(),
                r.get("description").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).map(|d| format!("：{}", d)).unwrap_or_default()));
        }
        lines.push("  代码类任务请直接在对应 repos/<name> 目录中修改并运行测试；不要删除 .git。".into());
        lines.push("  · Git 提交身份：直接使用仓库本地 git config 的用户身份（真实提交人）；不要使用 Puck / Builder / Agent 等机器人名称作为作者或提交者，也不要用 git -c 覆盖 user.name / user.email。".into());
    }
    let proj = crate::projects::project_context_block(task);
    if !proj.trim().is_empty() { lines.push(String::new()); lines.push(proj); }
    let owner_user_id = crate::config::Config::load().owner_username;
    let login_ctx = crate::browser_credentials::browser_login_prompt_block(conn, &gid, &owner_user_id);
    if !login_ctx.trim().is_empty() { lines.push(String::new()); lines.push(login_ctx); }
    lines.push("- 协作边界：子 Agent 只读写当前任务工作区；不要向外部系统发送消息；对外沟通只由平台完成。".into());
    lines.join("\n")
}


// ---------------------------------------------------------------------------
// Group seeding / startup
// ---------------------------------------------------------------------------
pub fn seed_group_defaults(conn: &rusqlite::Connection, cfg: &Config, gid: &str) {
    for role in AGENT_ROLES {
        if q1(conn, "SELECT role FROM role_configs WHERE group_id=? AND role=?", &[&gid, &role]).is_none() {
            let _ = conn.execute("INSERT INTO role_configs(group_id, role, instructions, executor, model, updated_at) VALUES(?,?,?,?,?,?)",
                rusqlite::params![gid, role, default_instructions(role), "dsh-acp", Option::<String>::None, now_ms()]);
        }
    }
    if q1(conn, "SELECT id FROM skills WHERE group_id=? LIMIT 1", &[&gid]).is_none() { sync_runtime_skills(conn, cfg, gid); }
    // Import the operator's runtime MCP config once (ignore built-in rows when deciding
    // whether a group has already been seeded), then always reconcile built-in capabilities.
    if q1(conn, "SELECT id FROM mcp_servers WHERE group_id=? AND COALESCE(source,'')<>'builtin' LIMIT 1", &[&gid]).is_none() { import_runtime_mcp(conn, cfg, gid); }
    ensure_builtin_mcps(conn, gid);
    // Personal website credentials are saved per user, but each workspace's
    // Playwright MCP needs its own --secrets file. Backfill legacy rows to the
    // owner and rebuild on startup because ensure_builtin_mcps resets the base
    // args; personal credential CRUD rebuilds every workspace's file.
    let _ = conn.execute("UPDATE browser_credentials SET user_id=? WHERE COALESCE(user_id,'')=''", &[&cfg.owner_username]);
    let _ = crate::browser_credentials::sync_playwright_secrets(conn, &cfg.data_dir, gid, &cfg.owner_username);
}

pub fn ensure_resources(conn: &rusqlite::Connection, cfg: &Config) {
    let ts = now_ms();
    if q1(conn, "SELECT id FROM groups LIMIT 1", &[]).is_none() {
        let _ = conn.execute("INSERT INTO groups(id, name, description, color, created_at, updated_at) VALUES(?,?,?,?,?,?)", rusqlite::params![DEFAULT_GROUP_ID, "默认工作空间", "默认工作空间", "#c2542c", ts, ts]);
    }
    if q1(conn, "SELECT id FROM groups WHERE id=?", &[&DEFAULT_GROUP_ID]).is_none() {
        let _ = conn.execute("INSERT INTO groups(id, name, description, color, created_at, updated_at) VALUES(?,?,?,?,?,?)", rusqlite::params![DEFAULT_GROUP_ID, "默认工作空间", "默认工作空间", "#c2542c", ts, ts]);
    }
    let _ = conn.execute("UPDATE tasks SET group_id=? WHERE group_id IS NULL OR group_id=''", rusqlite::params![DEFAULT_GROUP_ID]);
    let st = get_settings(conn, cfg);
    let active = st.get("activeGroupId").and_then(|v| v.as_str()).map(|x| x.to_string());
    let valid = active.as_deref().map(|a| q1(conn, "SELECT id FROM groups WHERE id=?", &[&a]).is_some()).unwrap_or(false);
    if !valid { let mut p = Map::new(); p.insert("activeGroupId".into(), json!(DEFAULT_GROUP_ID)); let _ = update_settings(conn, cfg, &p); }
    for g in q(conn, "SELECT id FROM groups", &[]) {
        let gid = s(&g, "id");
        seed_group_defaults(conn, cfg, &gid);
        ensure_main_session(conn, cfg, &gid);
    }
    crate::db::ensure_group_task_prefixes(conn);
}

#[cfg(test)]
mod skill_file_tests {
    use super::*;

    fn mem_skill_db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE skills (id TEXT PRIMARY KEY, group_id TEXT NOT NULL, name TEXT NOT NULL, description TEXT, content TEXT, source TEXT NOT NULL DEFAULT 'custom', runtime_path TEXT, enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, files TEXT NOT NULL DEFAULT '[]');").unwrap();
        conn
    }

    #[test]
    fn skill_files_reject_unsafe_paths_and_duplicates() {
        for bad in ["../evil.sh", "/etc/passwd", "a/../../b", "SKILL.md", "skill.md", ".git/config", "a//b", "docs/"] {
            assert!(normalize_skill_file_path(bad).is_err(), "should reject {}", bad);
        }
        assert_eq!(normalize_skill_file_path("./scripts/check.sh").unwrap(), "scripts/check.sh");
        assert_eq!(normalize_skill_file_path("docs\\guide.md").unwrap(), "docs/guide.md");
        let dup = json!([{"path":"scripts/a.sh","content":"echo a"},{"path":"SCRIPTS/A.SH","content":"echo b"}]);
        assert!(normalize_skill_files(&dup).is_err());
        assert!(normalize_skill_files(&json!([{"path":"../x.sh","content":"x"}])).is_err());
        assert!(normalize_skill_files(&json!({"path":"x"})).is_err());
        let ok = normalize_skill_files(&json!([{"path":"./docs/guide.md","content":"# Guide"},{"path":"scripts/check.sh","content":"#!/bin/sh\necho hi"}])).unwrap();
        assert_eq!(ok.len(), 2);
        assert_eq!(s(&ok[0], "path"), "docs/guide.md");
        assert_eq!(s(&ok[1], "content"), "#!/bin/sh\necho hi");
    }

    #[test]
    fn skill_files_roundtrip_and_materialize_with_subdirs() {
        let conn = mem_skill_db();
        let mut patch = Map::new();
        patch.insert("name".into(), json!("weekly-report"));
        patch.insert("description".into(), json!("周报"));
        patch.insert("content".into(), json!("# 周报\n读取 docs/guide.md 并运行 scripts/check.sh"));
        patch.insert("files".into(), json!([
            {"path":"scripts/check.sh","content":"#!/bin/sh\necho ok"},
            {"path":"docs/guide.md","content":"# 检查清单"}
        ]));
        let created = create_skill(&conn, "g1", &patch).unwrap();
        assert_eq!(created["fileCount"], json!(2));
        assert_eq!(created["files"].as_array().unwrap().len(), 2);
        let list = list_skills(&conn, "g1");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["fileCount"], json!(2));
        assert!(list[0]["files"].is_null());
        let got = get_skill(&conn, "g1", &s(&created, "id")).unwrap();
        assert_eq!(s(&got["files"][1], "path"), "docs/guide.md");

        let dir = std::env::temp_dir().join(format!("puck-skill-files-{}-{}", now_ms(), std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        materialize_skills(&conn, &dir.to_string_lossy(), "g1");
        let root = dir.join(".agents").join("skills").join("weekly-report");
        assert_eq!(fs::read_to_string(root.join("scripts/check.sh")).unwrap(), "#!/bin/sh\necho ok");
        assert_eq!(fs::read_to_string(root.join("docs/guide.md")).unwrap(), "# 检查清单");
        assert!(root.join("SKILL.md").is_file());
        assert!(dir.join(".agents-home/skills/weekly-report/docs/guide.md").is_file());

        // update without files should preserve; update with files=[] should remove extras on next materialize
        let mut p2 = Map::new(); p2.insert("description".into(), json!("新描述"));
        let upd = update_skill(&conn, "g1", &s(&created, "id"), &p2).unwrap();
        assert_eq!(upd["fileCount"], json!(2));
        let mut p3 = Map::new(); p3.insert("files".into(), json!([]));
        let upd2 = update_skill(&conn, "g1", &s(&created, "id"), &p3).unwrap();
        assert_eq!(upd2["fileCount"], json!(0));
        materialize_skills(&conn, &dir.to_string_lossy(), "g1");
        assert!(!root.join("scripts/check.sh").exists(), "removed files must disappear after rematerialize");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod group_auto_archive_tests {
    use super::*;

    fn mem() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init_schema(&conn);
        let ts = now_ms();
        conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at) VALUES('g1','测试空间','','#c2542c',?,?)", rusqlite::params![ts, ts]).unwrap();
        conn
    }

    #[test]
    fn group_auto_archive_days_defaults_and_validates() {
        let conn = mem();
        let initial = list_groups(&conn).into_iter().find(|g| s(g, "id") == "g1").unwrap();
        assert_eq!(initial.get("autoArchiveDays").and_then(|v| v.as_i64()), Some(7), "default 7 days");

        let mut patch = Map::new();
        patch.insert("autoArchiveDays".into(), json!(30));
        let updated = update_group(&conn, "g1", &patch).unwrap();
        assert_eq!(updated.get("autoArchiveDays").and_then(|v| v.as_i64()), Some(30));
        assert_eq!(q1(&conn, "SELECT auto_archive_days FROM groups WHERE id='g1'", &[]).unwrap().get("auto_archive_days").and_then(|v| v.as_i64()), Some(30));

        // Updating unrelated fields keeps the configured value.
        let mut name_patch = Map::new();
        name_patch.insert("name".into(), json!("改名空间"));
        let after_rename = update_group(&conn, "g1", &name_patch).unwrap();
        assert_eq!(after_rename.get("autoArchiveDays").and_then(|v| v.as_i64()), Some(30));

        // String numeric input accepted; out-of-range / non-integer rejected.
        let mut str_patch = Map::new();
        str_patch.insert("autoArchiveDays".into(), json!("14"));
        assert_eq!(update_group(&conn, "g1", &str_patch).unwrap().get("autoArchiveDays").and_then(|v| v.as_i64()), Some(14));
        for bad in [json!(0), json!(366), json!(-1), json!(1.5), json!("abc"), json!(null)] {
            let mut p = Map::new();
            p.insert("autoArchiveDays".into(), bad.clone());
            assert!(update_group(&conn, "g1", &p).is_err(), "must reject {:?}", bad);
        }
        assert_eq!(q1(&conn, "SELECT auto_archive_days FROM groups WHERE id='g1'", &[]).unwrap().get("auto_archive_days").and_then(|v| v.as_i64()), Some(14), "rejected values do not change stored setting");
    }

    #[test]
    fn group_schedule_artifact_retention_defaults_and_validates() {
        let conn = mem();
        let initial = list_groups(&conn).into_iter().find(|g| s(g, "id") == "g1").unwrap();
        assert_eq!(initial.get("scheduleArtifactRetentionDays").and_then(|v| v.as_i64()), Some(30), "default 30 days");

        let mut patch = Map::new();
        patch.insert("scheduleArtifactRetentionDays".into(), json!(0));
        let off = update_group(&conn, "g1", &patch).unwrap();
        assert_eq!(off.get("scheduleArtifactRetentionDays").and_then(|v| v.as_i64()), Some(0), "0 keeps artifacts forever");

        let mut str_patch = Map::new();
        str_patch.insert("scheduleArtifactRetentionDays".into(), json!("90"));
        assert_eq!(update_group(&conn, "g1", &str_patch).unwrap().get("scheduleArtifactRetentionDays").and_then(|v| v.as_i64()), Some(90));

        for bad in [json!(-1), json!(3651), json!(1.5), json!("abc"), json!(null)] {
            let mut p = Map::new();
            p.insert("scheduleArtifactRetentionDays".into(), bad.clone());
            assert!(update_group(&conn, "g1", &p).is_err(), "must reject {:?}", bad);
        }
        assert_eq!(q1(&conn, "SELECT schedule_artifact_retention_days FROM groups WHERE id='g1'", &[]).unwrap().get("schedule_artifact_retention_days").and_then(|v| v.as_i64()), Some(90));
    }
}

#[cfg(test)]
mod builtin_mcp_tests {
    use super::*;

    fn mem() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init_schema(&conn);
        let ts = now_ms();
        conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at) VALUES('g1','测试空间','','#c2542c',?,?)", rusqlite::params![ts, ts]).unwrap();
        conn
    }

    fn resolved(name: &'static str, command: Option<&str>) -> ResolvedBuiltinMcp {
        ResolvedBuiltinMcp {
            name,
            description: "内置描述",
            command: command.map(|x| x.to_string()),
            default_command: "builtin-cmd",
            args: vec!["--flag".into(), "x".into()],
            env: vec![("DRAWIO_BROWSER".into(), "off".into())],
        }
    }

    #[test]
    fn mcp_api_returns_args_array_for_legacy_string_rows() {
        let conn = mem();
        let ts = now_ms();
        conn.execute(
            "INSERT INTO mcp_servers(id,group_id,name,description,transport,url,headers,command,args,env,enabled,source,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["m1", "g1", "legacy", "", "stdio", Option::<String>::None, Option::<String>::None, "/bin/echo", "[\"--headless\",\"--no-sandbox\"]", Option::<String>::None, 1, "manual", ts, ts],
        ).unwrap();
        let list = list_mcp_servers(&conn, "g1", true);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["args"], json!(["--headless", "--no-sandbox"]));
        let mut p = Map::new();
        p.insert("name".into(), json!("legacy2"));
        p.insert("transport".into(), json!("stdio"));
        p.insert("command".into(), json!("/bin/echo"));
        p.insert("args".into(), json!(["a", "b"]));
        let created = create_mcp_server(&conn, "g1", &p).unwrap();
        assert_eq!(created["args"], json!(["a", "b"]));
    }

    #[test]
    fn builtin_mcps_seed_refresh_adopt_and_lock() {
        let conn = mem();
        // An existing manual same-name row is adopted, preserving its enabled state.
        let ts = now_ms();
        conn.execute(
            "INSERT INTO mcp_servers(id,group_id,name,description,transport,url,headers,command,args,env,enabled,source,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["m_play", "g1", "playwright", "旧描述", "stdio", Option::<String>::None, Option::<String>::None, "/old/playwright-mcp", "[\"--old\"]", Option::<String>::None, 0, "manual", ts, ts],
        ).unwrap();
        let specs = vec![resolved("playwright", Some("/opt/bin/playwright-mcp")), resolved("drawio", Some("/opt/bin/drawio-mcp"))];
        assert_eq!(ensure_builtin_mcps_resolved(&conn, "g1", &specs), 2);
        let list = list_mcp_servers(&conn, "g1", true);
        assert_eq!(list.len(), 2);
        let play = list.iter().find(|x| x["name"] == "playwright").unwrap();
        assert_eq!(play["source"], "builtin");
        assert_eq!(play["command"], "/opt/bin/playwright-mcp");
        assert_eq!(play["args"], json!(["--flag", "x"]));
        assert_eq!(play["enabled"], 0, "adoption keeps the user's disabled choice");
        let drawio = list.iter().find(|x| x["name"] == "drawio").unwrap();
        assert_eq!(drawio["source"], "builtin");
        assert_eq!(drawio["enabled"], 1, "new builtin with an available binary is enabled");
        assert_eq!(drawio["envNames"], json!(["DRAWIO_BROWSER"]));
        // Built-ins are listed first and injected into executor sessions with env + args.
        assert!(list.iter().take(2).all(|x| x["source"] == "builtin"));
        let acp = acp_mcp_servers(&conn, "g1");
        assert_eq!(acp.len(), 1, "disabled builtin is not injected");
        assert_eq!(acp[0]["name"], "drawio");
        assert_eq!(acp[0]["args"], json!(["--flag", "x"]));
        assert_eq!(acp[0]["env"], json!([{"name": "DRAWIO_BROWSER", "value": "off"}]));
        // Idempotent when nothing changed.
        assert_eq!(ensure_builtin_mcps_resolved(&conn, "g1", &specs), 0);
        // Config is platform-managed; only enabled can be toggled; delete is rejected.
        let mut lock = Map::new();
        lock.insert("command".into(), json!("/tmp/hack"));
        assert!(update_mcp_server(&conn, "g1", &s(drawio, "id"), &lock).is_err());
        let mut toggle = Map::new();
        toggle.insert("enabled".into(), json!(false));
        let toggled = update_mcp_server(&conn, "g1", &s(drawio, "id"), &toggle).unwrap();
        assert_eq!(toggled["enabled"], 0);
        assert!(delete_mcp_server(&conn, "g1", &s(drawio, "id")).is_err());
        // Back on: refresh must preserve a user-disabled state.
        assert_eq!(ensure_builtin_mcps_resolved(&conn, "g1", &specs), 0);
        let after = list_mcp_servers(&conn, "g1", true);
        assert_eq!(after.iter().find(|x| x["name"] == "drawio").unwrap()["enabled"], 0);
    }

    #[test]
    fn missing_builtin_binary_seeds_disabled_and_auto_enables_once_installed() {
        let conn = mem();
        let absent = vec![resolved("playwright", None)];
        assert_eq!(ensure_builtin_mcps_resolved(&conn, "g1", &absent), 1);
        let list = list_mcp_servers(&conn, "g1", true);
        assert_eq!(list[0]["enabled"], 0);
        assert_eq!(list[0]["command"], "builtin-cmd");
        let installed = vec![resolved("playwright", Some("/opt/bin/playwright-mcp"))];
        assert_eq!(ensure_builtin_mcps_resolved(&conn, "g1", &installed), 1);
        let list = list_mcp_servers(&conn, "g1", true);
        assert_eq!(list[0]["enabled"], 1);
        assert_eq!(list[0]["command"], "/opt/bin/playwright-mcp");
        // User disables it afterwards; a later refresh must not re-enable it.
        let mut toggle = Map::new();
        toggle.insert("enabled".into(), json!(false));
        update_mcp_server(&conn, "g1", &s(&list[0], "id"), &toggle).unwrap();
        assert_eq!(ensure_builtin_mcps_resolved(&conn, "g1", &installed), 0);
        assert_eq!(list_mcp_servers(&conn, "g1", true)[0]["enabled"], 0);
    }
}
