//! Per-workspace website login credentials for Playwright MCP.
//!
//! Secrets are encrypted at rest in `browser_credentials`. At run time they are
//! materialized into a 0600 dotenv file and referenced by Playwright MCP's
//! `--secrets` argument. The model sees only the secret *names*: Playwright
//! substitutes the real value when a tool call types that exact name and redacts
//! it from tool responses. The model never receives the password in its context.

use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

use crate::db::{new_id, now_ms, q, q1};

const KEY_FILE: &str = "browser-credentials.key";
const SECRETS_DIR: &str = "browser-secrets";
const ENC_PREFIX: &str = "v1:";

fn st(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn field<'a>(body: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    body.get(camel).or_else(|| body.get(snake))
}

fn str_field(body: &Value, camel: &str, snake: &str) -> Option<String> {
    field(body, camel, snake).and_then(|v| v.as_str()).map(|v| v.to_string())
}

fn check_no_newline(label: &str, value: &str) -> Result<(), String> {
    if value.contains('\n') || value.contains('\r') {
        return Err(format!("{}不能包含换行", label));
    }
    Ok(())
}

fn normalize_sites(value: Option<&Value>) -> Result<Vec<String>, String> {
    let raw: Vec<String> = match value {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str()).map(|v| v.to_string()).collect(),
        Some(Value::String(text)) => text
            .split(|c: char| c == ',' || c == '\n' || c == ';' || c == ' ' || c == '\t')
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect(),
        _ => vec![],
    };
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        let host = item.trim().trim_end_matches('/').to_ascii_lowercase();
        if host.is_empty() { continue; }
        if host.contains("://") || host.contains('/') || host.contains('?') || host.contains('#') || host.contains('@') {
            return Err("适用域名只填主机名，不要带协议、路径或账号".into());
        }
        if !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_') {
            return Err(format!("适用域名格式不合法：{}", item));
        }
        if !out.contains(&host) { out.push(host); }
    }
    if out.is_empty() { return Err("至少填写一个适用域名".into()); }
    Ok(out)
}

fn normalize_url(value: Option<&str>) -> Result<String, String> {
    let url = value.unwrap_or("").trim().to_string();
    if url.is_empty() { return Ok(url); }
    if url.contains('\n') || url.contains('\r') || url.contains(' ') {
        return Err("登录入口 URL 不能包含空白或换行".into());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("登录入口 URL 需以 http:// 或 https:// 开头".into());
    }
    Ok(url)
}

fn normalize_text(label: &str, value: &str, max: usize) -> Result<String, String> {
    check_no_newline(label, value)?;
    let v = value.trim().to_string();
    if v.chars().count() > max { return Err(format!("{}过长（最多 {} 字符）", label, max)); }
    Ok(v)
}

fn normalize_selector(label: &str, value: &str, default: &str) -> Result<String, String> {
    check_no_newline(label, value)?;
    let v = value.trim().to_string();
    if v.chars().count() > 300 { return Err(format!("{}过长", label)); }
    Ok(if v.is_empty() { default.to_string() } else { v })
}

fn parse_bool(value: Option<&Value>, default: bool) -> bool {
    value.and_then(|v| v.as_bool()).unwrap_or(default)
}

/// Create a new file with 0600 permissions from the start on Unix.
fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
            .map_err(|e| format!("无法创建私有文件 {}：{}", path.display(), e))?;
        file.write_all(data).map_err(|e| format!("写入私有文件失败：{}", e))?;
        let _ = file.sync_all();
    }
    #[cfg(not(unix))]
    {
        fs::write(path, data).map_err(|e| format!("写入私有文件失败：{}", e))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Encryption at rest (AES-256-GCM, key file 0600)
// ---------------------------------------------------------------------------

fn key_path(data_dir: &Path) -> PathBuf { data_dir.join(KEY_FILE) }

fn load_or_create_key(data_dir: &Path) -> Result<[u8; 32], String> {
    if let Ok(raw) = std::env::var("PUCK_BROWSER_CRED_KEY") {
        let raw = raw.trim();
        if !raw.is_empty() {
            let decoded = base64::engine::general_purpose::STANDARD.decode(raw).map_err(|_| "PUCK_BROWSER_CRED_KEY 不是合法 base64".to_string())?;
            if decoded.len() != 32 { return Err("PUCK_BROWSER_CRED_KEY 必须解码为 32 字节".into()); }
            let mut key = [0u8; 32];
            key.copy_from_slice(&decoded);
            return Ok(key);
        }
    }
    let path = key_path(data_dir);
    if let Ok(bytes) = fs::read(&path) {
        if bytes.len() != 32 { return Err(format!("凭据密钥文件长度错误：{}", path.display())); }
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        return Ok(key);
    }
    fs::create_dir_all(data_dir).map_err(|e| format!("无法创建数据目录：{}", e))?;
    let mut key = [0u8; 32];
    SystemRandom::new().fill(&mut key).map_err(|_| "无法生成凭据密钥".to_string())?;
    let tmp = data_dir.join(format!(".{}.tmp-{}", KEY_FILE, new_id("key")));
    write_private(&tmp, &key).map_err(|e| format!("无法写入凭据密钥：{}", e))?;
    fs::rename(&tmp, &path).map_err(|e| format!("无法保存凭据密钥：{}", e))?;
    Ok(key)
}

fn seal(data_dir: &Path, plaintext: &str) -> Result<String, String> {
    let key = load_or_create_key(data_dir)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key).map_err(|_| "凭据密钥不可用".to_string())?;
    let key = LessSafeKey::new(unbound);
    let mut nonce = [0u8; 12];
    SystemRandom::new().fill(&mut nonce).map_err(|_| "无法生成随机 nonce".to_string())?;
    let mut in_out = plaintext.as_bytes().to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut in_out)
        .map_err(|_| "凭据加密失败".to_string())?;
    let mut packed = Vec::with_capacity(12 + in_out.len());
    packed.extend_from_slice(&nonce);
    packed.extend_from_slice(&in_out);
    Ok(format!("{}{}", ENC_PREFIX, base64::engine::general_purpose::STANDARD.encode(packed)))
}

fn open(data_dir: &Path, ciphertext: &str) -> Result<String, String> {
    let body = ciphertext.strip_prefix(ENC_PREFIX).ok_or_else(|| "凭据密文版本不支持".to_string())?;
    let raw = base64::engine::general_purpose::STANDARD.decode(body).map_err(|_| "凭据密文编码错误".to_string())?;
    if raw.len() < 12 + 16 { return Err("凭据密文长度错误".into()); }
    let (nonce, ct) = raw.split_at(12);
    let key = load_or_create_key(data_dir)?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key).map_err(|_| "凭据密钥不可用".to_string())?;
    let key = LessSafeKey::new(unbound);
    let mut nonce_arr = [0u8; 12];
    nonce_arr.copy_from_slice(nonce);
    let mut in_out = ct.to_vec();
    let plain = key.open_in_place(Nonce::assume_unique_for_key(nonce_arr), Aad::empty(), &mut in_out)
        .map_err(|_| "凭据解密失败（密钥可能已更换）".to_string())?;
    String::from_utf8(plain.to_vec()).map_err(|_| "凭据明文不是 UTF-8".to_string())
}

// ---------------------------------------------------------------------------
// Public representation / secret names
// ---------------------------------------------------------------------------

/// Stable names exposed to the model. Playwright substitutes these exact strings
/// when they are typed into `browser_fill_form` / `browser_type`.
pub fn secret_names(id: &str) -> (String, String) {
    let base = id.strip_prefix("cred_").unwrap_or(id);
    let mut key = String::new();
    let mut last_underscore = false;
    for c in base.chars() {
        if c.is_ascii_alphanumeric() {
            key.push(c.to_ascii_uppercase());
            last_underscore = false;
        } else if !last_underscore {
            key.push('_');
            last_underscore = true;
        }
    }
    let key = key.trim_matches('_').to_string();
    (format!("PUCK_LOGIN_{}_USERNAME", key), format!("PUCK_LOGIN_{}_PASSWORD", key))
}

fn public_login(row: &Value) -> Value {
    let id = st(row, "id");
    let sites: Vec<String> = row.get("sites").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    let (user_secret, pass_secret) = secret_names(&id);
    json!({
        "id": id,
        "name": st(row, "name"),
        "sites": sites,
        "loginUrl": st(row, "login_url"),
        "username": st(row, "username"),
        "usernameSelector": st(row, "username_selector"),
        "passwordSelector": st(row, "password_selector"),
        "submitSelector": st(row, "submit_selector"),
        "notes": st(row, "notes"),
        "enabled": row.get("enabled").and_then(|v| v.as_i64()).unwrap_or(0) != 0,
        "hasPassword": !st(row, "password_enc").is_empty(),
        "secretNames": { "username": user_secret, "password": pass_secret },
        "createdAt": row.get("created_at").cloned().unwrap_or(Value::Null),
        "updatedAt": row.get("updated_at").cloned().unwrap_or(Value::Null),
    })
}

pub fn list_browser_logins(conn: &Connection, user_id: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM browser_credentials WHERE user_id=? ORDER BY created_at, name", &[&user_id])
        .iter()
        .map(public_login)
        .collect()
}

fn get_login(conn: &Connection, user_id: &str, id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM browser_credentials WHERE id=? AND user_id=?", &[&id, &user_id])
}

fn duplicate_name(conn: &Connection, user_id: &str, name: &str, except: Option<&str>) -> bool {
    match except {
        Some(id) => q1(conn, "SELECT id FROM browser_credentials WHERE user_id=? AND name=? AND id<>?", &[&user_id, &name, &id]).is_some(),
        None => q1(conn, "SELECT id FROM browser_credentials WHERE user_id=? AND name=?", &[&user_id, &name]).is_some(),
    }
}

// ---------------------------------------------------------------------------
// CRUD
// ---------------------------------------------------------------------------

fn validate_new_fields(conn: &Connection, user_id: &str, name: &str, sites: &[String], username: &str, notes: &str, except: Option<&str>) -> Result<(), String> {
    if name.is_empty() { return Err("请填写站点名称".into()); }
    if duplicate_name(conn, user_id, name, except) { return Err("同名登录凭据已存在".into()); }
    if sites.is_empty() { return Err("至少填写一个适用域名".into()); }
    if username.is_empty() { return Err("请填写用户名".into()); }
    if notes.chars().count() > 2000 { return Err("备注过长（最多 2000 字符）".into()); }
    Ok(())
}

pub fn create_browser_login(conn: &Connection, data_dir: &Path, user_id: &str, body: &Value) -> Result<Value, String> {
    let name = str_field(body, "name", "name").unwrap_or_default().trim().to_string();
    let sites = normalize_sites(field(body, "sites", "sites"))?;
    let login_url = normalize_url(str_field(body, "loginUrl", "login_url").as_deref())?;
    let username = normalize_text("用户名", &str_field(body, "username", "username").unwrap_or_default(), 300)?;
    let password = str_field(body, "password", "password").unwrap_or_default();
    let password = if password.is_empty() { return Err("请填写密码".into()); } else { password };
    check_no_newline("密码", &password)?;
    if password.chars().count() > 1024 { return Err("密码过长（最多 1024 字符）".into()); }
    dotenv_quote(&username).map_err(|e| format!("用户名无法写入 Playwright secrets：{}", e))?;
    dotenv_quote(&password).map_err(|e| format!("密码无法写入 Playwright secrets：{}", e))?;
    let username_selector = normalize_selector("用户名选择器", &str_field(body, "usernameSelector", "username_selector").unwrap_or_default(), "#username")?;
    let password_selector = normalize_selector("密码选择器", &str_field(body, "passwordSelector", "password_selector").unwrap_or_default(), "#password")?;
    let submit_selector = normalize_selector("提交按钮选择器", &str_field(body, "submitSelector", "submit_selector").unwrap_or_default(), "")?;
    let notes = str_field(body, "notes", "notes").unwrap_or_default().trim().to_string();
    validate_new_fields(conn, user_id, &name, &sites, &username, &notes, None)?;
    let password_enc = seal(data_dir, &password)?;
    let id = new_id("cred");
    let ts = now_ms();
    conn.execute(
        "INSERT INTO browser_credentials(id, group_id, user_id, name, sites, login_url, username, password_enc, username_selector, password_selector, submit_selector, notes, enabled, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, "", user_id, name, serde_json::to_string(&sites).unwrap_or_else(|_| "[]".into()), login_url, username, password_enc, username_selector, password_selector, submit_selector, notes, if parse_bool(field(body, "enabled", "enabled"), true) { 1 } else { 0 }, ts, ts],
    ).map_err(|e| format!("保存登录凭据失败：{}", e))?;
    sync_user_playwright_secrets(conn, data_dir, user_id)?;
    get_login(conn, user_id, &id).map(|r| public_login(&r)).ok_or_else(|| "保存后读取凭据失败".into())
}

pub fn update_browser_login(conn: &Connection, data_dir: &Path, user_id: &str, id: &str, body: &Value) -> Result<Value, String> {
    let prev = get_login(conn, user_id, id).ok_or_else(|| "登录凭据不存在".to_string())?;
    let name = str_field(body, "name", "name").map(|v| v.trim().to_string()).unwrap_or_else(|| st(&prev, "name"));
    let sites = match field(body, "sites", "sites") {
        Some(v) => normalize_sites(Some(v))?,
        None => prev.get("sites").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()).unwrap_or_default(),
    };
    let login_url = match field(body, "loginUrl", "login_url") {
        Some(v) => normalize_url(v.as_str())?,
        None => st(&prev, "login_url"),
    };
    let username = match field(body, "username", "username") {
        Some(v) => normalize_text("用户名", v.as_str().unwrap_or(""), 300)?,
        None => st(&prev, "username"),
    };
    let password_enc = match field(body, "password", "password").and_then(|v| v.as_str()).unwrap_or("") {
        "" => st(&prev, "password_enc"),
        p if p.contains('•') => st(&prev, "password_enc"),
        p => { check_no_newline("密码", p)?; if p.chars().count() > 1024 { return Err("密码过长（最多 1024 字符）".into()); } dotenv_quote(p).map_err(|e| format!("密码无法写入 Playwright secrets：{}", e))?; seal(data_dir, p)? }
    };
    dotenv_quote(&username).map_err(|e| format!("用户名无法写入 Playwright secrets：{}", e))?;
    let username_selector = match field(body, "usernameSelector", "username_selector") {
        Some(v) => normalize_selector("用户名选择器", v.as_str().unwrap_or(""), "#username")?,
        None => st(&prev, "username_selector"),
    };
    let password_selector = match field(body, "passwordSelector", "password_selector") {
        Some(v) => normalize_selector("密码选择器", v.as_str().unwrap_or(""), "#password")?,
        None => st(&prev, "password_selector"),
    };
    let submit_selector = match field(body, "submitSelector", "submit_selector") {
        Some(v) => normalize_selector("提交按钮选择器", v.as_str().unwrap_or(""), "")?,
        None => st(&prev, "submit_selector"),
    };
    let notes = match field(body, "notes", "notes") { Some(v) => v.as_str().unwrap_or("").trim().to_string(), None => st(&prev, "notes") };
    validate_new_fields(conn, user_id, &name, &sites, &username, &notes, Some(id))?;
    let enabled = parse_bool(field(body, "enabled", "enabled"), prev.get("enabled").and_then(|v| v.as_i64()).unwrap_or(0) != 0);
    conn.execute(
        "UPDATE browser_credentials SET name=?, sites=?, login_url=?, username=?, password_enc=?, username_selector=?, password_selector=?, submit_selector=?, notes=?, enabled=?, updated_at=? WHERE id=? AND user_id=?",
        rusqlite::params![name, serde_json::to_string(&sites).unwrap_or_else(|_| "[]".into()), login_url, username, password_enc, username_selector, password_selector, submit_selector, notes, if enabled { 1 } else { 0 }, now_ms(), id, user_id],
    ).map_err(|e| format!("更新登录凭据失败：{}", e))?;
    sync_user_playwright_secrets(conn, data_dir, user_id)?;
    get_login(conn, user_id, id).map(|r| public_login(&r)).ok_or_else(|| "更新后读取凭据失败".into())
}

pub fn delete_browser_login(conn: &Connection, data_dir: &Path, user_id: &str, id: &str) -> Result<(), String> {
    if get_login(conn, user_id, id).is_none() { return Err("登录凭据不存在".into()); }
    conn.execute("DELETE FROM browser_credentials WHERE id=? AND user_id=?", &[&id, &user_id]).map_err(|e| format!("删除登录凭据失败：{}", e))?;
    sync_user_playwright_secrets(conn, data_dir, user_id)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Runtime materialization + Playwright MCP args
// ---------------------------------------------------------------------------

/// Playwright uses `dotenv.parse`, which does NOT unescape `\"` or `\\`.
/// Pick a delimiter that preserves the value literally instead of escaping:
/// single quotes, then backticks, then (only if no backslash) double quotes.
fn dotenv_quote(value: &str) -> Result<String, String> {
    if value.contains('\n') || value.contains('\r') {
        return Err("值不能包含换行".into());
    }
    if !value.contains('\'') {
        return Ok(format!("'{}'", value));
    }
    if !value.contains('`') {
        return Ok(format!("`{}`", value));
    }
    if !value.contains('"') && !value.contains('\\') {
        return Ok(format!("\"{}\"", value));
    }
    Err("该值同时包含引号与反斜杠，无法无损写入 Playwright secrets 文件；请改用其他密码字符组合".into())
}

fn safe_path_part(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' { out.push(c); } else { out.push('_'); }
    }
    if out.is_empty() { "unknown".to_string() } else { out }
}

pub fn secrets_file_path(data_dir: &Path, gid: &str, user_id: &str) -> PathBuf {
    data_dir.join(SECRETS_DIR).join(format!("{}-{}.env", safe_path_part(gid), safe_path_part(user_id)))
}

fn write_secrets_file(data_dir: &Path, gid: &str, user_id: &str, rows: &[Value]) -> Result<PathBuf, String> {
    let dir = data_dir.join(SECRETS_DIR);
    let path = secrets_file_path(data_dir, gid, user_id);
    if rows.is_empty() {
        let _ = fs::remove_file(&path);
        return Ok(path);
    }
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建 secrets 目录：{}", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let mut content = String::from("# Managed by Puck; do not edit. Passwords are injected into Playwright only.\n");
    for row in rows {
        let id = st(row, "id");
        let (user_key, pass_key) = secret_names(&id);
        let username = st(row, "username");
        let password = open(data_dir, &st(row, "password_enc"))?;
        content.push_str(&format!("{}={}\n", user_key, dotenv_quote(&username)?));
        content.push_str(&format!("{}={}\n", pass_key, dotenv_quote(&password)?));
    }
    let tmp = dir.join(format!(".{}-{}.tmp-{}", safe_path_part(gid), safe_path_part(user_id), new_id("env")));
    write_private(&tmp, content.as_bytes()).map_err(|e| format!("无法写入 Playwright secrets 文件：{}", e))?;
    fs::rename(&tmp, &path).map_err(|e| format!("无法保存 Playwright secrets 文件：{}", e))?;
    Ok(path)
}

fn update_playwright_args(conn: &Connection, gid: &str, secrets_path: Option<&Path>) -> Result<(), String> {
    let Some(row) = q1(conn, "SELECT id, args FROM mcp_servers WHERE group_id=? AND name='playwright' AND transport='stdio' ORDER BY CASE WHEN source='builtin' THEN 0 ELSE 1 END, created_at LIMIT 1", &[&gid]) else { return Ok(()); };
    let id = st(&row, "id");
    let mut args: Vec<String> = row.get("args").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()).unwrap_or_default();
    let mut filtered: Vec<String> = Vec::with_capacity(args.len() + 2);
    let mut skip_next = false;
    for a in args.drain(..) {
        if skip_next { skip_next = false; continue; }
        if a == "--secrets" { skip_next = true; continue; }
        if a.starts_with("--secrets=") { continue; }
        filtered.push(a);
    }
    if let Some(path) = secrets_path {
        filtered.push("--secrets".into());
        filtered.push(path.to_string_lossy().to_string());
    }
    let args_json = serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".into());
    conn.execute("UPDATE mcp_servers SET args=?, updated_at=? WHERE id=?", rusqlite::params![args_json, now_ms(), id]).map_err(|e| format!("更新 Playwright MCP 配置失败：{}", e))?;
    Ok(())
}

/// Materialize one user's enabled credentials into a workspace's secrets file and
/// point that workspace's Playwright MCP at it. Safe on startup and after CRUD.
pub fn sync_playwright_secrets(conn: &Connection, data_dir: &Path, gid: &str, user_id: &str) -> Result<(), String> {
    let rows = q(conn, "SELECT * FROM browser_credentials WHERE user_id=? AND enabled=1 ORDER BY created_at", &[&user_id]);
    // Validate every ciphertext before writing so a broken key/row does not silently
    // produce a half-populated secrets file (which Playwright would start with).
    for row in &rows {
        open(data_dir, &st(row, "password_enc"))?;
    }
    let path = write_secrets_file(data_dir, gid, user_id, &rows)?;
    update_playwright_args(conn, gid, if rows.is_empty() { None } else { Some(path.as_path()) })
}

/// Personal credentials apply to every workspace owned by this user. Rebuild all
/// workspaces' Playwright MCP args after the personal credential list changes.
pub fn sync_user_playwright_secrets(conn: &Connection, data_dir: &Path, user_id: &str) -> Result<(), String> {
    let groups = q(conn, "SELECT id FROM groups ORDER BY created_at", &[]);
    for group in groups {
        let gid = st(&group, "id");
        sync_playwright_secrets(conn, data_dir, &gid, user_id)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Prompt block
// ---------------------------------------------------------------------------

pub fn browser_login_prompt_block(conn: &Connection, gid: &str, user_id: &str) -> String {
    let rows = q(conn, "SELECT * FROM browser_credentials WHERE user_id=? AND enabled=1 ORDER BY created_at", &[&user_id]);
    if rows.is_empty() { return String::new(); }
    // Only advertise placeholders when Playwright MCP is actually mounted with
    // --secrets; otherwise the model would type the literal placeholder.
    let mounted = q1(conn, "SELECT id FROM mcp_servers WHERE group_id=? AND name='playwright' AND enabled=1 AND COALESCE(args,'') LIKE '%--secrets%'", &[&gid]).is_some();
    if !mounted { return String::new(); }
    let mut lines = vec![
        "【网站登录凭据（Puck 平台已注入 Playwright secrets）】".to_string(),
        "当访问下列站点被重定向到登录页时，先用对应凭据完成登录，再继续原任务；不要因为出现登录页直接中止。".to_string(),
        "下面只给出“占位名”，真实用户名/密码不在你的上下文中。Playwright 的 browser_fill_form / browser_type 收到占位名时会自动替换为真实值，并在工具输出中脱敏；占位名必须原样、完整地作为字段值（不要加 ${}、引号或其它字符）。".to_string(),
        "使用规则：仅在下列站点的登录页使用；不要在其它网站、普通表单、代码/报告中填写占位名；不要读取 secrets 文件或猜测真实值；出现验证码、短信、MFA、扫码等二次验证时停止自动登录并向用户报告，不要绕过。".to_string(),
        "登录页阶段（填写前直到确认已离开登录页）禁止使用 browser_evaluate、browser_run_code_unsafe、browser_console_messages、browser_take_screenshot、browser_network_requests / browser_network_request，也不要读取输入框 value 或 DOM 原文、不要截图登录页；这些方式可能绕过脱敏或暴露截图。不要解码工具输出中的 <secret>…</secret>。离开登录页并确认登录成功后，才可恢复常规页面操作。".to_string(),
    ];
    for row in rows {
        let id = st(&row, "id");
        let sites: Vec<String> = row.get("sites").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        let (user_key, pass_key) = secret_names(&id);
        lines.push(format!("- 站点「{}」；适用域名：{}", st(&row, "name"), sites.join("、")));
        let login_url = st(&row, "login_url");
        if !login_url.is_empty() { lines.push(format!("  登录入口：{}（访问该页面应跳转到登录页；也可直接从目标任务页被重定向）", login_url)); }
        lines.push(format!("  用户名占位名：{}；密码占位名：{}", user_key, pass_key));
        let submit = st(&row, "submit_selector");
        lines.push(format!("  登录页定位：用户名 `{}`；密码 `{}`；提交：{}", st(&row, "username_selector"), st(&row, "password_selector"), if submit.is_empty() { "在密码框按 Enter".to_string() } else { format!("点击 `{}`", submit) }));
        let notes = st(&row, "notes");
        if !notes.trim().is_empty() { lines.push(format!("  备注：{}", notes.trim().replace('\n', "；"))); }
        lines.push("  操作：browser_snapshot 确认登录页与字段 → browser_fill_form 把两个占位名分别填入用户名/密码（或 browser_type 原样输入）→ 提交 → 等待跳回目标页面；若仍停在登录页或出现验证字段，停止并报告原因。".to_string());
    }
    lines.push("凭据只用于本次任务，禁止写入报告、截图、提交或对外发送。".to_string());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("puck-browser-cred-test-{}", new_id("t")));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn secrets_roundtrip_and_quote() {
        let dir = temp_dir();
        let cipher = seal(&dir, "p@ss \"# word").unwrap();
        assert!(cipher.starts_with("v1:"));
        assert_eq!(open(&dir, &cipher).unwrap(), "p@ss \"# word");
        // Playwright's dotenv parser does not unescape backslashes; pick quotes
        // that preserve the value literally.
        assert_eq!(dotenv_quote("p@ss \"# word").unwrap(), "'p@ss \"# word'");
        assert_eq!(dotenv_quote("it's fine").unwrap(), "`it's fine`");
        assert_eq!(dotenv_quote("it's `fine`").unwrap(), "\"it's `fine`\"");
        assert!(dotenv_quote("it's `fine` \"and\" \\").is_err());
    }

    #[test]
    fn secret_names_are_stable_and_dotenv_safe() {
        let (u, p) = secret_names("cred_123_ab-cd");
        assert_eq!(u, "PUCK_LOGIN_123_AB_CD_USERNAME");
        assert_eq!(p, "PUCK_LOGIN_123_AB_CD_PASSWORD");
    }

    #[test]
    fn sites_are_normalized_and_validated() {
        assert_eq!(normalize_sites(Some(&json!("A.example.com, b.example.com\nA.example.com"))).unwrap(), vec!["a.example.com", "b.example.com"]);
        assert!(normalize_sites(Some(&json!("https://a.example.com/path"))).is_err());
        assert!(normalize_sites(Some(&json!(""))).is_err());
    }

    #[test]
    fn crud_syncs_secrets_file_and_playwright_args() {
        let dir = temp_dir();
        let conn = Connection::open(dir.join("test.sqlite")).unwrap();
        conn.execute_batch(r#"
            CREATE TABLE mcp_servers (
              id TEXT PRIMARY KEY, group_id TEXT NOT NULL, name TEXT NOT NULL, description TEXT,
              transport TEXT NOT NULL DEFAULT 'http', url TEXT, headers TEXT, command TEXT, args TEXT, env TEXT,
              enabled INTEGER NOT NULL DEFAULT 1, source TEXT DEFAULT 'manual', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
            );
            CREATE TABLE browser_credentials (
              id TEXT PRIMARY KEY, group_id TEXT NOT NULL DEFAULT '', user_id TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
              sites TEXT NOT NULL DEFAULT '[]', login_url TEXT NOT NULL DEFAULT '',
              username TEXT NOT NULL, password_enc TEXT NOT NULL,
              username_selector TEXT NOT NULL DEFAULT '#username',
              password_selector TEXT NOT NULL DEFAULT '#password',
              submit_selector TEXT NOT NULL DEFAULT '', notes TEXT NOT NULL DEFAULT '',
              enabled INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
            );
            CREATE TABLE groups (id TEXT PRIMARY KEY, created_at INTEGER NOT NULL DEFAULT 0);
            INSERT INTO groups(id) VALUES('g1');
            INSERT INTO mcp_servers(id,group_id,name,transport,command,args,enabled,source,created_at,updated_at)
            VALUES('m_play','g1','playwright','stdio','playwright-mcp','["--browser","chromium","--isolated"]',1,'builtin',1,1);
        "#).unwrap();
        let gid = "g1";
        let uid = "u1";
        let created = create_browser_login(&conn, &dir, uid, &json!({
            "name": "Example", "sites": ["app.example.com", "sso.example.com"],
            "loginUrl": "https://app.example.com/", "username": "alice",
            "password": "p@ss \"# word", "notes": "test"
        })).unwrap();
        let id = st(&created, "id");
        assert!(created.get("password").is_none());
        assert_eq!(created.get("hasPassword"), Some(&json!(true)));
        let (user_key, pass_key) = secret_names(&id);
        let file = secrets_file_path(&dir, gid, uid);
        let content = fs::read_to_string(&file).unwrap();
        assert!(content.contains(&format!("{}='alice'", user_key)), "{}", content);
        assert!(content.contains(&format!("{}='p@ss \"# word'", pass_key)), "{}", content);
        let args: Vec<String> = serde_json::from_str(&st(&q1(&conn, "SELECT args FROM mcp_servers WHERE id='m_play'", &[]).unwrap(), "args")).unwrap();
        assert!(args.windows(2).any(|w| w[0] == "--secrets" && w[1] == file.to_string_lossy()));
        assert!(content.contains("alice"));
        assert!(list_browser_logins(&conn, "other-user").is_empty());
        let prompt = browser_login_prompt_block(&conn, gid, uid);
        assert!(prompt.contains("PUCK_LOGIN_"), "{}", prompt);
        assert!(prompt.contains("用户名占位名"), "{}", prompt);
        assert!(!prompt.contains("p@ss"), "{}", prompt);

        let disabled = update_browser_login(&conn, &dir, uid, &id, &json!({"enabled": false})).unwrap();
        assert_eq!(disabled.get("enabled"), Some(&json!(false)));
        assert!(!file.exists());
        let args: Vec<String> = serde_json::from_str(&st(&q1(&conn, "SELECT args FROM mcp_servers WHERE id='m_play'", &[]).unwrap(), "args")).unwrap();
        assert!(!args.iter().any(|a| a == "--secrets"));

        // Empty password on update keeps the old ciphertext, and re-enabling recreates the file.
        update_browser_login(&conn, &dir, uid, &id, &json!({"enabled": true, "password": ""})).unwrap();
        assert!(file.exists());
        let content2 = fs::read_to_string(&file).unwrap();
        assert_eq!(content, content2);

        delete_browser_login(&conn, &dir, uid, &id).unwrap();
        assert!(!file.exists());
        assert!(list_browser_logins(&conn, uid).is_empty());
    }
}
