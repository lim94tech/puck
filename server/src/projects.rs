//! Projects: a business/system grouping of repositories under a group (workspace).
//! A project owns the E2E mode and project-scoped E2E/acceptance configuration; tasks
//! snapshot the project at creation time so later edits never change in-flight work.

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

use crate::db::*;
use crate::resources::{get_repository, list_repositories, repo_dir_name};

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn trunc_chars(t: &str, n: usize) -> String { t.chars().take(n).collect() }

fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() { out.push(c); }
        else if !out.ends_with('-') && !out.is_empty() { out.push('-'); }
    }
    out.trim_matches('-').chars().take(40).collect()
}

fn parse_json_array(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(|t| t.trim().to_string())).filter(|t| !t.is_empty()).collect(),
        Some(Value::String(t)) => t.split([',', '，', '\n']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        _ => vec![],
    }
}

fn normalize_repo_ids(conn: &rusqlite::Connection, gid: &str, v: Option<&Value>) -> Result<Vec<String>, String> {
    let ids = parse_json_array(v);
    let mut out = vec![];
    for id in ids {
        if get_repository(conn, gid, &id).is_none() { return Err(format!("代码库不存在：{}", id)); }
        if !out.contains(&id) { out.push(id); }
    }
    Ok(out)
}

/// Reject unexpected raw credential fields in e2eConfig. Direct datasource credentials are
/// explicitly allowed at `deploy.probes.db.password` and `deploy.probes.k8s.kubeconfig`.
fn check_e2e_config_secrets(v: &Value) -> Result<(), String> {
    fn walk(v: &Value, path: &str) -> Result<(), String> {
        match v {
            Value::Object(m) => {
                for (k, val) in m {
                    let kl = k.to_lowercase();
                    let p = if path.is_empty() { k.clone() } else { format!("{}.{}", path, k) };
                    let allowed = matches!(p.as_str(), "deploy.probes.db.password" | "deploy.probes.k8s.kubeconfig");
                    if !allowed && ["password", "passwd", "secret", "token", "dsn", "kubeconfig"].iter().any(|x| kl == *x || kl.ends_with(&format!("_{}", x)) || kl.ends_with(&format!("-{}", x))) {
                        return Err(format!("e2eConfig 不能保存明文凭据字段 {}；只允许 deploy.probes.db.password / deploy.probes.k8s.kubeconfig 直配字段", k));
                    }
                    walk(val, &p)?;
                }
                Ok(())
            }
            Value::Array(a) => { for x in a { walk(x, path)?; } Ok(()) }
            _ => Ok(()),
        }
    }
    if !v.is_object() && !v.is_null() { return Err("e2eConfig 必须是 JSON 对象".into()); }
    walk(v, "")
}

fn validate_e2e_mode(m: &str) -> Result<String, String> {
    let m = m.trim().to_lowercase();
    if m == "local" || m == "deploy" { Ok(m) } else { Err("e2eMode 只能是 local 或 deploy".into()) }
}

fn clean_aliases(v: Option<&Value>) -> Vec<String> {
    let mut out = vec![];
    for x in parse_json_array(v) { if !out.contains(&x) { out.push(x); } }
    out.truncate(30);
    out
}

pub fn list_project_repos(conn: &rusqlite::Connection, gid: &str, project_id: &str) -> Vec<Value> {
    let repos = list_repositories(conn, gid);
    let links = q(conn, "SELECT repo_id, is_default FROM project_repos WHERE project_id=?", &[&project_id]);
    let mut mapped: HashMap<String, i64> = HashMap::new();
    for l in links { mapped.insert(s(&l, "repo_id"), l.get("is_default").and_then(|v| v.as_i64()).unwrap_or(0)); }
    repos.into_iter().filter(|r| mapped.contains_key(&s(r, "id"))).map(|r| {
        let mut rv = r;
        rv["default_for_tasks"] = json!(mapped.get(&s(&rv, "id")).copied().unwrap_or(0) == 1);
        rv
    }).collect()
}

pub fn project_public(conn: &rusqlite::Connection, row: &Value) -> Value {
    let gid = s(row, "group_id");
    let repos = list_project_repos(conn, &gid, &s(row, "id"));
    let aliases: Vec<String> = row.get("aliases").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()).unwrap_or_default();
    let e2e_config: Value = row.get("e2e_config").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or_else(|| json!({}));
    json!({
        "id": s(row, "id"), "groupId": gid, "name": s(row, "name"), "slug": s(row, "slug"),
        "description": s(row, "description"), "aliases": aliases,
        "defaultWorkflow": s(row, "default_workflow"), "e2eMode": s(row, "e2e_mode"),
        "e2eConfig": e2e_config, "e2eGuide": s(row, "e2e_guide"),
        "repoIds": repos.iter().map(|r| s(r, "id")).collect::<Vec<_>>(),
        "defaultRepoIds": repos.iter().filter(|r| r.get("default_for_tasks").and_then(|v| v.as_bool()).unwrap_or(false)).map(|r| s(r, "id")).collect::<Vec<_>>(),
        "repos": repos,
        "createdAt": row.get("created_at").cloned().unwrap_or(Value::Null),
        "updatedAt": row.get("updated_at").cloned().unwrap_or(Value::Null),
    })
}

pub fn list_projects(conn: &rusqlite::Connection, gid: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM projects WHERE group_id=? ORDER BY created_at", &[&gid]).iter().map(|r| project_public(conn, r)).collect()
}

pub fn get_project(conn: &rusqlite::Connection, gid: &str, id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM projects WHERE id=? AND group_id=?", &[&id, &gid]).map(|r| project_public(conn, &r))
}

fn validate_project_fields(conn: &rusqlite::Connection, gid: &str, body: &Map<String, Value>, prev: Option<&Value>) -> Result<Value, String> {
    let name = body.get("name").and_then(|v| v.as_str()).map(|x| x.trim().chars().take(60).collect::<String>()).unwrap_or_else(|| prev.map(|p| s(p, "name")).unwrap_or_default());
    if name.is_empty() { return Err("请填写项目名称".into()); }
    if q1(conn, "SELECT id FROM projects WHERE group_id=? AND name=? AND id<>?", &[&gid, &name, &prev.map(|p| s(p, "id")).unwrap_or_default()]).is_some() { return Err("已存在同名项目".into()); }
    let slug_in = body.get("slug").and_then(|v| v.as_str()).map(|x| slugify(x)).unwrap_or_default();
    let slug = if !slug_in.is_empty() { slug_in } else if let Some(p) = prev { s(p, "slug") } else { slugify(&name) };
    let desc = body.get("description").and_then(|v| v.as_str()).map(|x| x.chars().take(1000).collect::<String>()).unwrap_or_else(|| prev.map(|p| s(p, "description")).unwrap_or_default());
    let aliases = if body.contains_key("aliases") { clean_aliases(body.get("aliases")) } else { prev.map(|p| clean_aliases(p.get("aliases"))).unwrap_or_default() };
    let mut e2e_mode = body.get("e2eMode").and_then(|v| v.as_str()).map(|x| x.to_string()).or_else(|| prev.map(|p| s(p, "e2e_mode"))).unwrap_or_else(|| "local".into());
    // `e2e_mode` is written by tests / internal callers as snake_case too.
    if let Some(v) = body.get("e2e_mode").and_then(|v| v.as_str()) { e2e_mode = v.to_string(); }
    let e2e_mode = validate_e2e_mode(&e2e_mode)?;
    let mut default_workflow = body.get("defaultWorkflow").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).unwrap_or_else(|| prev.map(|p| s(p, "default_workflow")).unwrap_or_default());
    if !default_workflow.is_empty() && !crate::workflows::is_editable(&default_workflow) { return Err(format!("默认工作流不存在：{}", default_workflow)); }
    let e2e_config: Value = if body.contains_key("e2eConfig") {
        let v = body.get("e2eConfig").cloned().unwrap_or_else(|| json!({}));
        let v = if v.is_null() { json!({}) } else { v };
        check_e2e_config_secrets(&v)?;
        v
    } else if body.contains_key("e2e_config") {
        let v = body.get("e2e_config").cloned().unwrap_or_else(|| json!({}));
        check_e2e_config_secrets(&v)?;
        v
    } else { prev.and_then(|p| p.get("e2e_config")).and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or_else(|| json!({})) };
    if e2e_config.to_string().len() > 200_000 { return Err("e2eConfig 过大（上限 200KB）".into()); }
    let guide = body.get("e2eGuide").and_then(|v| v.as_str()).map(|x| x.chars().take(20000).collect::<String>()).unwrap_or_else(|| prev.map(|p| s(p, "e2e_guide")).unwrap_or_default());
    let repo_ids = if body.contains_key("repoIds") { normalize_repo_ids(conn, gid, body.get("repoIds"))? }
        else if body.contains_key("repo_ids") { normalize_repo_ids(conn, gid, body.get("repo_ids"))? }
        else { prev.map(|p| p.get("repoIds").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default()).unwrap_or_default() };
    let default_ids: HashSet<String> = {
        let src = if body.contains_key("defaultRepoIds") { body.get("defaultRepoIds") } else if body.contains_key("default_repo_ids") { body.get("default_repo_ids") } else { None };
        if let Some(src) = src { let ids: HashSet<String> = parse_json_array(Some(src)).into_iter().collect(); if ids.iter().any(|id| !repo_ids.contains(id)) { return Err("defaultRepoIds 必须包含在 repoIds 中".into()); } ids }
        else if let Some(p) = prev { p.get("defaultRepoIds").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default() }
        else { repo_ids.iter().cloned().collect() }
    };
    Ok(json!({"name": name, "slug": slug, "description": desc, "aliases": aliases, "default_workflow": default_workflow, "e2e_mode": e2e_mode, "e2e_config": e2e_config, "e2e_guide": guide, "repo_ids": repo_ids, "default_ids": default_ids.into_iter().collect::<Vec<_>>()}))
}

fn save_project_repos(conn: &rusqlite::Connection, project_id: &str, repo_ids: &[String], default_ids: &[String]) -> Result<(), String> {
    conn.execute("DELETE FROM project_repos WHERE project_id=?", &[&project_id]).map_err(|e| e.to_string())?;
    for id in repo_ids {
        conn.execute("INSERT OR REPLACE INTO project_repos(project_id, repo_id, is_default) VALUES(?,?,?)",
            rusqlite::params![project_id, id, if default_ids.contains(id) { 1 } else { 0 }]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn create_project(conn: &rusqlite::Connection, gid: &str, body: &Map<String, Value>) -> Result<Value, String> {
    let v = validate_project_fields(conn, gid, body, None)?;
    let id = new_id("proj");
    let ts = now_ms();
    conn.execute("INSERT INTO projects(id, group_id, name, slug, description, aliases, default_workflow, e2e_mode, e2e_config, e2e_guide, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, gid, s(&v, "name"), s(&v, "slug"), s(&v, "description"), v["aliases"].to_string(), s(&v, "default_workflow"), s(&v, "e2e_mode"), v["e2e_config"].to_string(), s(&v, "e2e_guide"), ts, ts]).map_err(|e| e.to_string())?;
    let repo_ids: Vec<String> = v["repo_ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default();
    let default_ids: Vec<String> = v["default_ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default();
    save_project_repos(conn, &id, &repo_ids, &default_ids)?;
    let _ = backfill_task_projects(conn);
    get_project(conn, gid, &id).ok_or("项目创建失败".into())
}

pub fn update_project(conn: &rusqlite::Connection, gid: &str, id: &str, body: &Map<String, Value>) -> Result<Value, String> {
    let prev = get_project(conn, gid, id).ok_or("项目不存在")?;
    let v = validate_project_fields(conn, gid, body, Some(&prev))?;
    conn.execute("UPDATE projects SET name=?, slug=?, description=?, aliases=?, default_workflow=?, e2e_mode=?, e2e_config=?, e2e_guide=?, updated_at=? WHERE id=? AND group_id=?",
        rusqlite::params![s(&v, "name"), s(&v, "slug"), s(&v, "description"), v["aliases"].to_string(), s(&v, "default_workflow"), s(&v, "e2e_mode"), v["e2e_config"].to_string(), s(&v, "e2e_guide"), now_ms(), id, gid]).map_err(|e| e.to_string())?;
    let repo_ids: Vec<String> = v["repo_ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default();
    let default_ids: Vec<String> = v["default_ids"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default();
    save_project_repos(conn, id, &repo_ids, &default_ids)?;
    let _ = backfill_task_projects(conn);
    get_project(conn, gid, id).ok_or("项目更新失败".into())
}

pub fn delete_project(conn: &rusqlite::Connection, gid: &str, id: &str) -> Result<(), String> {
    let n = conn.execute("DELETE FROM projects WHERE id=? AND group_id=?", rusqlite::params![id, gid]).map_err(|e| e.to_string())?;
    if n == 0 { return Err("项目不存在".into()); }
    let _ = conn.execute("DELETE FROM project_repos WHERE project_id=?", &[&id]);
    // In-flight tasks keep their snapshot; historical tasks keep project_id for traceability.
    Ok(())
}

/// Heuristic project matching from selected repos + prompt. Returns (project, source) where
/// source ∈ explicit/repo/keyword/pending. Semantic fallback is run separately before first stage.
pub fn resolve_project_heuristic(conn: &rusqlite::Connection, gid: &str, prompt: &str, repo_ids: &[String], explicit: Option<&str>) -> (Option<Value>, String) {
    if let Some(pid) = explicit.map(|x| x.trim()).filter(|x| !x.is_empty()) {
        if let Some(p) = get_project(conn, gid, pid) { return (Some(p), "explicit".into()); }
    }
    if !repo_ids.is_empty() {
        let mut scores: Vec<(usize, String)> = vec![];
        for p in list_projects(conn, gid) {
            let prepos: HashSet<String> = p.get("repoIds").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default();
            let n = repo_ids.iter().filter(|x| prepos.contains(*x)).count();
            if n > 0 { scores.push((n, s(&p, "id"))); }
        }
        scores.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some((top, _)) = scores.first() {
            let tied = scores.iter().filter(|(n, _)| n == top).count() > 1;
            if !tied { if let Some(p) = get_project(conn, gid, &scores[0].1) { return (Some(p), "repo".into()); } }
        }
    }
    let lower = prompt.to_lowercase();
    let mut best: Option<(usize, String)> = None;
    for p in list_projects(conn, gid) {
        let name = s(&p, "name").to_lowercase();
        let slug = s(&p, "slug").to_lowercase();
        let mut score = 0usize;
        if name.len() >= 2 && lower.contains(&name) { score += 5; }
        if slug.len() >= 2 && lower.contains(&slug) { score += 5; }
        if let Some(arr) = p.get("aliases").and_then(|v| v.as_array()) { for a in arr.iter().filter_map(|x| x.as_str()) { if a.len() >= 2 && lower.contains(&a.to_lowercase()) { score += 4; } } }
        if let Some(arr) = p.get("repos").and_then(|v| v.as_array()) { for r in arr.iter() { let rn = s(r, "name").to_lowercase(); if rn.len() >= 3 && lower.contains(&rn) { score += 2; } } }
        if score > 0 && best.as_ref().map(|(n, _)| score > *n).unwrap_or(true) { best = Some((score, s(&p, "id"))); }
    }
    if let Some((_, pid)) = best { if let Some(p) = get_project(conn, gid, &pid) { return (Some(p), "keyword".into()); } }
    (None, "pending".into())
}

pub fn project_snapshot(p: &Value) -> Value {
    json!({
        "id": s(p, "id"), "name": s(p, "name"), "slug": s(p, "slug"), "description": s(p, "description"),
        "aliases": p.get("aliases").cloned().unwrap_or_else(|| json!([])),
        "defaultWorkflow": s(p, "defaultWorkflow"), "e2eMode": s(p, "e2eMode"),
        "e2eConfig": p.get("e2eConfig").cloned().unwrap_or_else(|| json!({})),
        "e2eGuide": s(p, "e2eGuide"),
        "repoIds": p.get("repoIds").cloned().unwrap_or_else(|| json!([])),
        "defaultRepoIds": p.get("defaultRepoIds").cloned().unwrap_or_else(|| json!([])),
        "repoNames": p.get("repos").and_then(|v| v.as_array()).map(|a| a.iter().map(|r| s(r, "name")).collect::<Vec<_>>()).unwrap_or_default(),
        "snapshotAt": now_ms(),
    })
}

pub fn snapshot_for_task(task: &Value) -> Option<Value> {
    task.get("project_snapshot").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Value>(t).ok()).filter(|v| v.is_object())
}

pub fn snapshot_of_task(task: &Value) -> Value {
    snapshot_for_task(task).or_else(|| task.get("project_snapshot").cloned().filter(|v| v.is_object())).unwrap_or(Value::Null)
}

/// Apply a resolved project to the task: project_id, source, snapshot, e2e_mode, and (if the
/// task has no repos yet) bind the project's default repos so Builder can clone them.
pub fn apply_project_to_task(conn: &rusqlite::Connection, task_id: &str, project: &Value, source: &str) -> Result<(), String> {
    let snap = project_snapshot(project);
    let mode = s(&snap, "e2eMode");
    let tid = task_id.to_string();
    let task = get_task(conn, &tid).ok_or("任务不存在")?;
    let mut repo_ids: Vec<String> = task.get("repo_ids").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Vec<String>>(t).ok()).unwrap_or_default();
    let mut dir_map: Map<String, Value> = task.get("repo_dir_map").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str::<Map<String, Value>>(t).ok()).unwrap_or_default();
    if repo_ids.is_empty() {
        let defaults: Vec<String> = snap.get("defaultRepoIds").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.to_string())).collect()).unwrap_or_default();
        let repos = {
            let gid = s(&task, "group_id");
            let mut all = list_repositories(conn, &gid);
            let mut used: HashSet<String> = HashSet::new();
            let mut picked = vec![];
            for r in all.drain(..) {
                if defaults.contains(&s(&r, "id")) {
                    let dir = repo_dir_name(&r, &mut used);
                    dir_map.insert(s(&r, "id"), json!(dir));
                    picked.push(s(&r, "id"));
                }
            }
            picked
        };
        repo_ids = repos;
    }
    let repo_json = if repo_ids.is_empty() { None } else { Some(json!(repo_ids).to_string()) };
    let dir_json = if dir_map.is_empty() { None } else { Some(Value::Object(dir_map).to_string()) };
    conn.execute("UPDATE tasks SET project_id=?, project_source=?, project_snapshot=?, e2e_mode=?, repo_ids=COALESCE(?, repo_ids), repo_dir_map=COALESCE(?, repo_dir_map), updated_at=? WHERE id=?",
        rusqlite::params![s(project, "id"), source, snap.to_string(), mode, repo_json, dir_json, now_ms(), tid]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Backfill project_id/snapshot for existing tasks that predate projects. Does NOT change
/// e2e_mode/repo bindings or stage plans (those were fixed when the task started).
pub fn backfill_task_projects(conn: &rusqlite::Connection) -> usize {
    let rows = q(conn, "SELECT id, group_id, prompt, repo_ids, project_source FROM tasks WHERE (project_id IS NULL OR project_id='') AND (project_source IS NULL OR project_source='')", &[]);
    let mut n = 0usize;
    for t in rows {
        let tid = s(&t, "id");
        let gid = { let g = s(&t, "group_id"); if g.is_empty() { "default".to_string() } else { g } };
        let prompt = s(&t, "prompt");
        let repo_ids: Vec<String> = t.get("repo_ids").and_then(|v| v.as_str()).and_then(|x| serde_json::from_str::<Vec<String>>(x).ok()).unwrap_or_default();
        let (p, src) = resolve_project_heuristic(conn, &gid, &prompt, &repo_ids, None);
        let Some(p) = p else { continue; };
        let snap = project_snapshot(&p);
        let changed = conn.execute("UPDATE tasks SET project_id=?, project_source='backfill', project_snapshot=?, updated_at=? WHERE id=? AND (project_id IS NULL OR project_id='')", rusqlite::params![s(&p, "id"), snap.to_string(), now_ms(), tid]).unwrap_or(0);
        if changed > 0 {
            n += 1;
            let _ = add_event(conn, &tid, "project_classified", &format!("历史任务归属项目：{}（按代码库/描述回填）", s(&p, "name")), Some(json!({"projectId": s(&p, "id"), "project": s(&p, "name"), "source": "backfill", "matchedBy": src})));
        }
    }
    n
}

pub fn project_context_block(task: &Value) -> String {
    let snap = snapshot_of_task(task);
    if !snap.is_object() || s(&snap, "id").is_empty() { return String::new(); }
    let mut lines = vec![
        format!("【所属项目】{}（{}）", s(&snap, "name"), s(&snap, "slug")),
        format!("- E2E 模式：{}（local=本地前后端联调；deploy=人工部署到测试环境后验收）", s(&snap, "e2eMode")),
    ];
    let desc = s(&snap, "description"); if !desc.trim().is_empty() { lines.push(format!("- 项目说明：{}", desc)); }
    let aliases = snap.get("aliases").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("、")).unwrap_or_default();
    if !aliases.is_empty() { lines.push(format!("- 项目别名：{}", aliases)); }
    let guide = s(&snap, "e2eGuide");
    if !guide.trim().is_empty() { lines.push(format!("- 项目 E2E 手册：\n{}", guide.chars().take(4000).collect::<String>())); }
    lines.extend(e2e_deploy_limits_block(&snap));
    lines.join("\n")
}

/// E2E deploy-mode operational limits (served to all roles as part of project context).
fn e2e_deploy_limits_block(snap: &Value) -> Vec<String> {
    if s(snap, "e2eMode") != "deploy" { return vec![]; }
    let dep = match snap.pointer("/e2eConfig/deploy") { Some(v) if v.is_object() => v, _ => return vec![] };
    let mut lines = vec![];
    let hosts = parse_json_array(dep.get("allowedHosts"));
    if !hosts.is_empty() { lines.push(format!("- E2E 允许的测试环境域名：{}", hosts.join("、"))); }
    let lim = dep.get("limits").cloned().unwrap_or(Value::Null);
    let services = parse_json_array(lim.get("allowedServices"));
    let pages = parse_json_array(lim.get("allowedPages"));
    let actions = parse_json_array(lim.get("allowedActions"));
    let notes = s(&lim, "notes");
    if services.is_empty() && pages.is_empty() && actions.is_empty() && notes.trim().is_empty() { return lines; }
    lines.push("- E2E 操作范围与限制（必须遵守；超出范围的操作禁止执行，完成验收确需越界时停下并在报告中标 blocked）:".into());
    if !services.is_empty() { lines.push(format!("  · 只允许操作的服务：{}", services.join("、"))); }
    if !pages.is_empty() { lines.push(format!("  · 只允许操作的功能页面 / 路由：{}", pages.join("、"))); }
    if !actions.is_empty() { lines.push(format!("  · 允许 / 禁止的操作：{}", actions.join("；"))); }
    if !notes.trim().is_empty() { lines.push(format!("  · 其他限制：{}", notes.chars().take(1000).collect::<String>())); }
    lines
}

fn val_str(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(x)) => x.to_string(),
        _ => String::new(),
    }
}

/// Tester-only readonly datasource instructions (direct credentials or named MCP server).
pub fn tester_e2e_sources_block(task: &Value) -> String {
    let snap = snapshot_of_task(task);
    if s(&snap, "e2eMode") != "deploy" { return String::new(); }
    let probes = snap.pointer("/e2eConfig/deploy/probes").cloned().unwrap_or(Value::Null);
    if !probes.is_object() { return String::new(); }
    let db = probes.get("db").cloned().unwrap_or(Value::Null);
    let k8s = probes.get("k8s").cloned().unwrap_or(Value::Null);
    let mut parts: Vec<String> = vec![];
    if db.is_object() {
        let mode = s(&db, "mode");
        let maxrows = db.get("maxRows").and_then(|v| v.as_i64()).unwrap_or(200);
        let hint = s(&db, "mcpHint");
        if mode == "mcp" && !s(&db, "mcpServer").is_empty() {
            parts.push(format!("1) 数据库（通过 MCP 服务器「{}」查询，只读）\n   - 最多返回 {} 行。{}\n   - 只做只读查询，不执行写操作。", s(&db, "mcpServer"), maxrows, if hint.trim().is_empty() { String::new() } else { format!("\n   - 查询提示：{}", hint.chars().take(500).collect::<String>()) }));
        } else if !val_str(&db, "host").is_empty() && !val_str(&db, "database").is_empty() {
            let schemas = parse_json_array(db.get("allowedSchemas"));
            let schema_text = if schemas.is_empty() { val_str(&db, "database") } else { schemas.join("、") };
            parts.push(format!("1) 数据库（直接配置，只读）\n   - host: {}\n   - port: {}\n   - user: {}\n   - password: {}\n   - database: {}\n   - 允许查询的库: {}\n   - 最多返回 {} 行；只读查询，禁止写操作。", val_str(&db, "host"), val_str(&db, "port"), val_str(&db, "user"), val_str(&db, "password"), val_str(&db, "database"), schema_text, maxrows));
        } else if !s(&db, "dsnRef").is_empty() {
            parts.push(format!("1) 数据库（旧版环境变量引用，只读）\n   - 连接串环境变量：{}（如环境已注入该变量可按其连接）；只读查询。", s(&db, "dsnRef")));
        }
    }
    if k8s.is_object() {
        let mode = s(&k8s, "mode");
        let namespaces = parse_json_array(k8s.get("namespaces")).join("、");
        let resources = parse_json_array(k8s.get("allowedResources")).join("、");
        let hint = s(&k8s, "mcpHint");
        let common = format!("namespace 限制: {}；允许只读查询的资源: {}。", if namespaces.is_empty() { "未限定".into() } else { namespaces }, if resources.is_empty() { "未限定".into() } else { resources });
        if mode == "mcp" && !s(&k8s, "mcpServer").is_empty() {
            parts.push(format!("2) K8s / CR（通过 MCP 服务器「{}」查询，只读）\n   - {}{}\n   - 只做只读查询，不修改/不删除资源。", s(&k8s, "mcpServer"), common, if hint.trim().is_empty() { String::new() } else { format!("\n   - 查询提示：{}", hint.chars().take(500).collect::<String>()) }));
        } else if !s(&k8s, "kubeconfig").trim().is_empty() {
            let kc: String = s(&k8s, "kubeconfig").chars().take(30000).collect();
            parts.push(format!("2) K8s / CR（直接配置 kubeconfig，只读）\n   - context: {}\n   - {}\n   - kubeconfig:\n```yaml\n{}\n```\n   - 只做只读查询，不修改/不删除资源。", s(&k8s, "context"), common, kc));
        } else if !s(&k8s, "kubeconfigRef").is_empty() {
            parts.push(format!("2) K8s / CR（旧版环境变量引用，只读）\n   - kubeconfig 环境变量：{}（如环境已注入该变量可读取）；只读查询。", s(&k8s, "kubeconfigRef")));
        }
    }
    if parts.is_empty() { return String::new(); }
    format!("【E2E 只读数据源（项目配置，平台注入）】\n{}\n使用规则：仅用于本次测试环境的只读核对；禁止写操作。凭据只用于本次任务，禁止写入报告、截图、提交或对外发送。", parts.join("\n"))
}

fn project_classifier_prompt(projects: &[Value], prompt: &str) -> String {
    let mut list = String::new();
    for p in projects {
        let repos = p.get("repos").and_then(|v| v.as_array()).map(|a| a.iter().map(|r| s(r, "name")).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        list.push_str(&format!("- id={} | name={} | aliases={} | description={} | repos={}\n", s(p, "id"), s(p, "name"), p.get("aliases").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default(), s(p, "description"), repos));
    }
    format!(r#"你是 Puck 的项目分类器。根据用户任务描述，从下面的项目列表里选择最匹配的项目（任务属于哪个业务/系统）。只有明确匹配才选；不确定返回空字符串。只输出一个 JSON 对象，不要 markdown 或解释：
{{"projectId":"<项目 id 或空>","confidence":0.0,"reason":"一句话依据"}}

项目列表：
{}

用户任务描述：
{}"#, list, prompt.trim())
}

fn parse_project_decision(raw: &str) -> Option<Value> {
    let t = raw.trim(); let start = t.find('{')?; let end = t.rfind('}')?; if end <= start { return None; }
    let v: Value = serde_json::from_str(t.get(start..=end)?).ok()?;
    let pid = v.get("projectId").or_else(|| v.get("project_id")).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let confidence = v.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
    let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("").trim().chars().take(300).collect::<String>();
    Some(json!({"projectId": pid, "confidence": confidence, "reason": reason}))
}

/// Semantic project classification via the group's Main Agent (same pattern as workflow classifier).
pub async fn classify_project_semantic(state: &crate::state::AppState, gid: &str, prompt: &str) -> Result<Value, String> {
    let projects = { let conn = state.db.lock().unwrap(); list_projects(&conn, gid) };
    if projects.is_empty() { return Ok(json!({"projectId": "", "confidence": 0.0, "reason": "no-projects"})); }
    let (executor, model, reasoning) = {
        let conn = state.db.lock().unwrap();
        let rc = crate::resources::get_role_config(&conn, gid, crate::prompts::MAIN_ROLE);
        let ex = { let e = s(&rc, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } };
        let model = rc.get("model").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        let reasoning = rc.get("reasoning").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        (ex, model, reasoning)
    };
    let cwd = state.cfg.data_dir.join("main-agent"); let _ = std::fs::create_dir_all(&cwd);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let req = crate::runtime::ExecRequest {
        run_id: new_id("projclassify"), task_code: "PROJECT".into(), role: crate::prompts::MAIN_ROLE.into(),
        executor: executor.clone(), cwd: cwd.to_string_lossy().to_string(), prompt: project_classifier_prompt(&projects, prompt),
        session_id: None, model, reasoning, mcp_servers: vec![],
        dsh_agents_home: "".into(), dsh_bin: state.cfg.dsh_bin.clone(), dsh_args: state.cfg.dsh_args.clone(),
        pi_session_dir: state.cfg.data_dir.join("pi-sessions").to_string_lossy().to_string(), timeout_ms: 35_000,
    };
    let resp = crate::runtime::execute(&req, &state.cfg.runtime_url, None, cancel_rx).await.map_err(|e| format!("{}: {}", executor, trunc_chars(&e, 160)))?;
    let raw = resp.result.text.trim().to_string();
    let d = parse_project_decision(&raw).ok_or_else(|| format!("分类输出无法解析为 JSON：{}", trunc_chars(&raw, 140)))?;
    // Validate the returned project id belongs to this group.
    if !s(&d, "projectId").is_empty() && !projects.iter().any(|p| s(p, "id") == s(&d, "projectId")) {
        return Ok(json!({"projectId": "", "confidence": 0.0, "reason": "invalid-project-id"}));
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2e_config_secret_fields_are_scoped() {
        let ok = json!({"deploy":{"probes":{"db":{"mode":"direct","password":"s3cr3t"},"k8s":{"mode":"direct","kubeconfig":"apiVersion: v1"}}}});
        assert!(check_e2e_config_secrets(&ok).is_ok());
        let bad = json!({"deploy":{"probes":{"db":{"mode":"direct","dsn":"mysql://u:p@h/db"}}}});
        assert!(check_e2e_config_secrets(&bad).is_err());
        let bad2 = json!({"deploy":{"probes":{"db":{"kubeconfig":"x"}}}});
        assert!(check_e2e_config_secrets(&bad2).is_err());
    }

    #[test]
    fn e2e_context_includes_limits_and_tester_sources() {
        let snap = json!({
            "id":"p1","name":"示例项目","slug":"example","e2eMode":"deploy","e2eGuide":"",
            "e2eConfig":{"deploy":{
                "allowedHosts":["x.test"],
                "limits":{"allowedServices":["svc-a"],"allowedPages":["/page-a"],"allowedActions":["只读查询"],"notes":"不改全局配置"},
                "probes":{
                    "db":{"mode":"direct","host":"db.example.com","port":3306,"user":"u","password":"p","database":"d","maxRows":50,"allowedSchemas":["d"]},
                    "k8s":{"mode":"mcp","mcpServer":"demo-monitor","mcpHint":"只查 staging","namespaces":["ns1"],"allowedResources":["pods"]}
                }
            }}
        });
        let task = json!({"id":"t1","code":"PUCK-T","title":"t","project_snapshot":snap});
        let ctx = project_context_block(&task);
        assert!(ctx.contains("允许的测试环境域名：x.test"));
        assert!(ctx.contains("只允许操作的服务：svc-a"));
        assert!(ctx.contains("只允许操作的功能页面 / 路由：/page-a"));
        assert!(ctx.contains("其他限制：不改全局配置"));
        let src = tester_e2e_sources_block(&task);
        assert!(src.contains("host: db.example.com"));
        assert!(src.contains("password: p"));
        assert!(src.contains("database: d"));
        assert!(src.contains("MCP 服务器「demo-monitor」"));
        assert!(src.contains("namespace 限制: ns1"));
        assert!(src.contains("只读"));
    }

    #[test]
    fn legacy_env_ref_falls_back_in_tester_sources() {
        let snap = json!({"id":"p1","name":"D","e2eMode":"deploy","e2eConfig":{"deploy":{"probes":{
            "db":{"dsnRef":"env:OLD_DSN"},"k8s":{"kubeconfigRef":"env:OLD_KUBE"}
        }}}});
        let task = json!({"id":"t1","code":"PUCK-T","title":"t","project_snapshot":snap});
        let src = tester_e2e_sources_block(&task);
        assert!(src.contains("旧版环境变量引用"));
        assert!(src.contains("env:OLD_DSN"));
        assert!(src.contains("env:OLD_KUBE"));
    }
}
