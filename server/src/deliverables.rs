//! Deliverables contract — external deliverables required by a Builder stage.
//!
//! The open-source edition keeps the Git branch deliverable: a Builder stage can declare
//! `git_branch`, submit machine-checkable evidence, and the engine verifies the real branch,
//! commits and (when an `origin` remote exists) the pushed remote head before the stage passes.
//!
//! Evidence is submitted in a fenced ```puck-deliverables JSON block in the final reply and/or
//! workspace `.puck/deliverables.json`. Missing or invalid evidence sends the stage back for
//! rework (up to 3 attempts).

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::db::*;

pub const TYPES: [&str; 1] = ["git_branch"];

pub fn is_type(t: &str) -> bool { TYPES.contains(&t) }

pub fn label(t: &str) -> &'static str {
    match t {
        "git_branch" => "Git 分支",
        _ => "交付项",
    }
}

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn trunc(t: &str, n: usize) -> String { t.chars().take(n).collect() }

/// Extract deliverable type names from a task_stages row (JSON array stored as text).
pub fn requires_from_stage(stage: &Value) -> Vec<String> {
    match stage.get("requires") {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).filter(|t| is_type(t)).map(|t| t.to_string()).collect(),
        Some(Value::String(raw)) => serde_json::from_str::<Vec<String>>(raw).unwrap_or_default().into_iter().filter(|t| is_type(t)).collect(),
        _ => vec![],
    }
}

// ---------------------------------------------------------------------------
// Evidence extraction
// ---------------------------------------------------------------------------
/// Find the JSON object after the last `puck-deliverables` marker and return it.
fn extract_marker_json(text: &str) -> Option<Value> {
    let pos = text.rfind("puck-deliverables")?;
    let rest = &text[pos + "puck-deliverables".len()..];
    let start = rest.find('{')?;
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut end = None;
    for i in start..bytes.len() {
        let c = bytes[i] as char;
        if in_str {
            if esc { esc = false; }
            else if c == '\\' { esc = true; }
            else if c == '"' { in_str = false; }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => { depth -= 1; if depth == 0 { end = Some(i); break; } }
            _ => {}
        }
    }
    let end = end?;
    serde_json::from_str::<Value>(&rest[start..=end]).ok()
}

fn has_deliverable_key(v: &Value) -> bool {
    v.as_object().map(|o| TYPES.iter().any(|t| o.contains_key(*t))).unwrap_or(false)
}

fn extract_fenced_json(text: &str) -> Option<Value> {
    let mut from = 0usize;
    while let Some(p) = text[from..].find("```") {
        let abs = from + p + 3;
        let rest = &text[abs..];
        let nl = rest.find('\n')?;
        let lang = rest[..nl].trim().to_ascii_lowercase();
        if lang.is_empty() || lang == "json" {
            let body_start = abs + nl + 1;
            if let Some(end_rel) = text[body_start..].find("```") {
                let body = text[body_start..body_start + end_rel].trim();
                if let Ok(v) = serde_json::from_str::<Value>(body) {
                    if has_deliverable_key(&v) { return Some(v); }
                }
            }
        }
        from = abs;
    }
    None
}

fn normalize_evidence(v: Value) -> Map<String, Value> {
    if let Some(o) = v.as_object() {
        if let Some(inner) = o.get("deliverables").and_then(|x| x.as_object()) { return inner.clone(); }
        return o.clone();
    }
    Map::new()
}

/// Merge evidence from workspace `.puck/deliverables.json` and the final reply block.
/// The reply block wins (newer, explicit); the file provides the rest.
pub fn collect_evidence(output: &str, workspace: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let file = Path::new(workspace).join(".puck").join("deliverables.json");
    if let Ok(raw) = std::fs::read_to_string(&file) {
        if let Ok(v) = serde_json::from_str::<Value>(raw.trim()) { for (k, x) in normalize_evidence(v) { out.insert(k, x); } }
    }
    if let Some(v) = extract_marker_json(output).or_else(|| extract_fenced_json(output)) {
        for (k, x) in normalize_evidence(v) { out.insert(k, x); }
    }
    out
}

// ---------------------------------------------------------------------------
// Check helpers
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct Check {
    pub ok: bool,
    pub url: String,
    pub external_id: String,
    pub title: String,
    pub detail: String,
    pub evidence: Value,
}

impl Check {
    fn ok(url: &str, external_id: &str, title: &str, detail: &str, evidence: Value) -> Self {
        Self { ok: true, url: url.to_string(), external_id: external_id.to_string(), title: title.to_string(), detail: detail.to_string(), evidence }
    }
    fn fail(detail: &str) -> Self {
        Self { ok: false, url: String::new(), external_id: String::new(), title: String::new(), detail: detail.to_string(), evidence: Value::Null }
    }
}

async fn run_cmd(mut cmd: tokio::process::Command, secs: u64) -> Result<(bool, String, String), String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = tokio::time::timeout(Duration::from_secs(secs), cmd.output()).await.map_err(|_| format!("命令超时（{}s）", secs))?.map_err(|e| e.to_string())?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string()))
}

// ---------------------------------------------------------------------------
// git_branch
// ---------------------------------------------------------------------------
async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    let (ok, stdout, stderr) = run_cmd(cmd, 20).await?;
    if ok { Ok(stdout.trim().to_string()) } else { Err(format!("git {}：{}", args.join(" "), trunc(stderr.trim(), 300))) }
}

fn find_repo_dir(workspace: &str, repo: &str) -> Result<PathBuf, String> {
    let ws = Path::new(workspace);
    let repos_root = ws.join("repos");
    let mut candidates: Vec<PathBuf> = vec![];
    if !repo.trim().is_empty() {
        let p = repos_root.join(repo.trim());
        if p.join(".git").exists() { return Ok(p); }
        if ws.join(".git").exists() && ws.file_name().and_then(|x| x.to_str()) == Some(repo.trim()) { return Ok(ws.to_path_buf()); }
        // allow a nested relative path inside repos/
        let nested = repos_root.join(repo.trim());
        if nested.exists() { return Ok(nested); }
        return Err(format!("未找到仓库「{}」：任务工作区 repos/ 下没有这个目录", repo));
    }
    if let Ok(rd) = std::fs::read_dir(&repos_root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.join(".git").exists() { candidates.push(p); }
        }
    }
    candidates.sort();
    if let Some(p) = candidates.into_iter().next() { return Ok(p); }
    if ws.join(".git").exists() { return Ok(ws.to_path_buf()); }
    Err("任务工作区没有可用的 git 仓库：请先给任务关联代码库（repo）".into())
}

async fn check_git_branch(task: &Value, val: &Value) -> Check {
    let workspace = s(task, "workspace");
    let (branch, repo, base_ev, head_ev) = match val {
        Value::String(b) => (b.trim().to_string(), String::new(), String::new(), String::new()),
        Value::Object(o) => (
            o.get("branch").or_else(|| o.get("name")).and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
            o.get("repo").and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
            o.get("base").and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
            o.get("head").or_else(|| o.get("sha")).and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
        ),
        _ => return Check::fail("git_branch 证据格式不对：需要 {\"repo\":\"…\",\"branch\":\"…\",\"base\":\"…\"}"),
    };
    if branch.is_empty() { return Check::fail("git_branch 证据缺少 branch"); }
    let dir = match find_repo_dir(&workspace, &repo) { Ok(d) => d, Err(e) => return Check::fail(&e) };
    let repo_name = dir.file_name().and_then(|x| x.to_str()).unwrap_or("repo").to_string();
    // branch must exist as a local branch
    if let Err(e) = git(&dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", branch)]).await {
        return Check::fail(&format!("仓库 {} 中不存在分支 {}（{}）", repo_name, branch, trunc(&e, 160)));
    }
    let head = match git(&dir, &["rev-parse", &format!("refs/heads/{}", branch)]).await { Ok(h) => h, Err(e) => return Check::fail(&e) };
    if !head_ev.is_empty() {
        let h = head_ev.to_lowercase(); let hh = head.to_lowercase();
        if !hh.starts_with(&h) && !h.starts_with(&hh) { return Check::fail(&format!("证据里 head={} 与分支实际 head={} 不一致", head_ev, trunc(&head, 12))); }
    }
    // base: explicit → origin/HEAD → main → master
    let mut base = base_ev.clone();
    if base.is_empty() {
        if let Ok(b) = git(&dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await {
            base = b.rsplit('/').next().unwrap_or("").to_string();
        }
    }
    if base.is_empty() {
        for cand in ["main", "master"] {
            if git(&dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", cand)]).await.is_ok() { base = cand.to_string(); break; }
        }
    }
    if base.is_empty() { return Check::fail("无法确定基线分支：请在证据里给 base（如 main）"); }
    if base == branch { return Check::fail(&format!("分支 {} 就是基线分支，未新建交付分支", branch)); }
    let base_ref = if git(&dir, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", base)]).await.is_ok() { base.clone() } else { format!("origin/{}", base) };
    let ahead = match git(&dir, &["rev-list", "--count", &format!("{}..{}", base_ref, branch)]).await {
        Ok(n) => n.trim().parse::<i64>().unwrap_or(0),
        Err(e) => return Check::fail(&format!("无法计算 {}..{} 的提交数：{}", base, branch, trunc(&e, 200))),
    };
    if ahead <= 0 { return Check::fail(&format!("分支 {} 相对 {} 没有新提交（0 commit）", branch, base)); }
    let changed = git(&dir, &["diff", "--name-only", &format!("{}...{}", base_ref, branch)]).await.unwrap_or_default();
    let files: Vec<&str> = changed.lines().filter(|l| !l.trim().is_empty()).collect();
    if files.is_empty() { return Check::fail(&format!("分支 {} 相对 {} 没有文件改动", branch, base)); }
    // Diff stats + commit subjects: lets the delivery show what was actually implemented
    // (files, +/- lines and feature commits), not just a branch name / prose.
    let numstat = git(&dir, &["diff", "--numstat", &format!("{}...{}", base_ref, branch)]).await.unwrap_or_default();
    let mut additions = 0i64; let mut deletions = 0i64; let mut code_files = 0i64; let mut doc_files = 0i64;
    for line in numstat.lines() {
        let mut cols = line.splitn(3, '\t');
        let a = cols.next().unwrap_or("").trim().parse::<i64>().unwrap_or(0);
        let d = cols.next().unwrap_or("").trim().parse::<i64>().unwrap_or(0);
        let path = cols.next().unwrap_or("").trim();
        if path.is_empty() { continue; }
        additions += a; deletions += d;
        if is_doc_path(path) { doc_files += 1; } else { code_files += 1; }
    }
    if code_files == 0 {
        return Check::fail(&format!("分支 {} 相对 {} 只有文档改动（{} 个文件）没有任何代码改动；开发任务需要实际实现代码，不能只交文档", branch, base, files.len()));
    }
    let log = git(&dir, &["log", "--format=%ct%x09%h%x09%s", &format!("{}..{}", base_ref, branch)]).await.unwrap_or_default();
    let commits: Vec<Value> = log.lines().filter_map(|l| {
        let mut cols = l.splitn(3, '\t');
        let ts = cols.next()?.trim().parse::<i64>().ok()?;
        let h = cols.next()?.trim();
        let subject = cols.next()?.trim();
        Some(json!({"hash": h, "subject": subject, "time": ts}))
    }).take(40).collect();
    // The local branch must also be pushed: delivery evidence is about the branch others can
    // actually review / merge. Repos without an `origin` remote (local test fixtures) skip.
    if let Ok(url) = git(&dir, &["remote", "get-url", "origin"]).await {
        if !url.trim().is_empty() {
            match git(&dir, &["ls-remote", "--heads", "origin", &format!("refs/heads/{}", branch)]).await {
                Ok(out) => {
                    let remote_head = out.lines().next().and_then(|l| l.split_whitespace().next()).unwrap_or("").to_string();
                    if remote_head.is_empty() {
                        return Check::fail(&format!("远端 origin 没有分支 {}（本地有提交但还没 push）", branch));
                    }
                    if remote_head.to_lowercase() != head.to_lowercase() {
                        return Check::fail(&format!("本地分支 {} 的 head {} 与 origin 远端 {} 不一致：还有未 push 的提交", branch, &head[..head.len().min(8)], &remote_head[..remote_head.len().min(8)]));
                    }
                }
                Err(e) => return Check::fail(&format!("无法向 origin 校验远端分支是否已 push：{}", trunc(&e, 200))),
            }
        }
    }
    let short = &head[..head.len().min(8)];
    let detail = format!("仓库 {} · 分支 {} · 领先 {} {} 个 commit · head {} · 改动 {} 个文件（代码 {} / 文档 {}）· +{}/-{}", repo_name, branch, base, ahead, short, files.len(), code_files, doc_files, additions, deletions);
    Check::ok("", &branch, &format!("{} · {}", repo_name, branch), &detail, json!({
        "repo": repo_name, "branch": branch, "base": base, "head": head, "ahead": ahead, "files": files,
        "additions": additions, "deletions": deletions, "codeFiles": code_files, "docFiles": doc_files,
        "commits": commits
    }))
}

/// Paths that are documentation / spec / test-note rather than implementation code.
fn is_doc_path(path: &str) -> bool {
    let l = path.to_lowercase();
    if l.ends_with(".md") || l.ends_with(".markdown") || l.ends_with(".rst") { return true; }
    l.starts_with("docs/") || l.contains("/docs/") || l.contains(".openspec") || l.starts_with("verification/")
}

// ---------------------------------------------------------------------------
// Evaluate a stage's required deliverables
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub struct Evaluation {
    pub ok: bool,
    pub items: Vec<Value>,
    pub summary: String,
}

fn blank_eval() -> Evaluation { Evaluation { ok: true, items: vec![], summary: String::new() } }

/// Supplement submitted `git_branch` evidence with any other repo in `repos/` that is on a
/// non-default branch with real commits ahead — so a task touching two repos records BOTH
/// branches for the delivery summary, even if the Builder only listed one.
async fn discover_extra_branches(task: &Value, seen: &mut Vec<(String, String)>, branches: &mut Vec<Value>, details: &mut Vec<String>) {
    let workspace = s(task, "workspace");
    let Ok(rd) = std::fs::read_dir(Path::new(&workspace).join("repos")) else { return; };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join(".git").exists()).collect();
    dirs.sort();
    for dir in dirs {
        let name = dir.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string();
        let Ok(branch) = git(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await else { continue; };
        let branch = branch.trim().to_string();
        if branch.is_empty() || branch == "HEAD" || ["main", "master"].contains(&branch.as_str()) { continue; }
        if seen.iter().any(|(r, b)| r == &name && b == &branch) { continue; }
        let c = check_git_branch(task, &json!({"repo": name, "branch": branch})).await;
        if c.ok {
            branches.push(c.evidence.clone());
            details.push(c.detail.clone());
            seen.push((name, branch));
        }
    }
}

/// True when this task changed frontend code (so Tester must do a real browser E2E,
/// not a pure script profile): `.vue/.jsx/.tsx/.html/.css/.scss/.less/.svelte` etc.
pub fn task_touches_frontend(conn: &rusqlite::Connection, task_id: &str) -> bool {
    let is_front = |p: &str| {
        let l = p.to_lowercase();
        [".vue", ".jsx", ".tsx", ".svelte", ".html", ".htm", ".css", ".scss", ".less"].iter().any(|e| l.ends_with(e))
            || l.ends_with("package.json")
    };
    for d in list_deliverables(conn, task_id) {
        if s(&d, "type") != "git_branch" { continue; }
        for b in evidence_branches(&d) {
            if let Some(files) = b.get("files").and_then(|v| v.as_array()) {
                if files.iter().filter_map(|f| f.as_str()).any(is_front) { return true; }
            }
        }
    }
    false
}

/// All verified branch records of a `task_deliverables` row (supports both the new
/// `evidence.branches[]` shape and the legacy single-branch `evidence` object).
fn evidence_branches(d: &Value) -> Vec<Value> {
    let ev = d.get("evidence").cloned().unwrap_or(Value::Null);
    if let Some(arr) = ev.get("branches").and_then(|v| v.as_array()) { return arr.clone(); }
    if ev.is_object() && ev.get("branch").is_some() { return vec![ev]; }
    match d.get("value") {
        Some(Value::Array(a)) => a.clone(),
        Some(v) if v.is_object() && v.get("branch").is_some() => vec![v.clone()],
        _ => vec![],
    }
}

/// Verified git branch records for a task, deduped by repo+branch (deploy gate manifest).
pub fn git_branches_for_task(conn: &rusqlite::Connection, task_id: &str) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    for d in list_deliverables(conn, task_id) {
        if s(&d, "type") != "git_branch" { continue; }
        for b in evidence_branches(&d) {
            let repo = s(&b, "repo"); let branch = s(&b, "branch"); let head = s(&b, "head");
            if branch.is_empty() { continue; }
            if out.iter().any(|x| s(x, "repo") == repo && s(x, "branch") == branch && s(x, "head") == head) { continue; }
            out.push(json!({"repo": repo, "branch": branch, "head": head, "base": s(&b, "base")}));
        }
    }
    out
}

pub async fn evaluate_stage(task: &Value, stage: &Value, output: &str) -> Evaluation {
    let requires = requires_from_stage(stage);
    if requires.is_empty() { return blank_eval(); }
    let workspace = s(task, "workspace");
    let evidence = collect_evidence(output, &workspace);
    let mut items: Vec<Value> = vec![];
    let mut failed: Vec<String> = vec![];
    for t in &requires {
        // Only `git_branch` is supported in the open-source edition.
        let val = evidence.get(t).cloned();
        let Some(v) = val.clone() else {
            let msg = "未提交该交付项";
            failed.push(format!("- {}（{}）：{}", label(t), t, msg));
            items.push(json!({"type": t, "label": label(t), "required": true, "status": "missing", "value": Value::Null, "url": "", "external_id": "", "title": "", "detail": msg, "evidence": Value::Null}));
            continue;
        };
        let submitted: Vec<Value> = match v { Value::Array(a) => a, other => vec![other] };
        let mut branches: Vec<Value> = vec![];
        let mut details: Vec<String> = vec![];
        let mut fails: Vec<String> = vec![];
        let mut seen: Vec<(String, String)> = vec![];
        for one in &submitted {
            let c = check_git_branch(task, one).await;
            if c.ok {
                let r = s(&c.evidence, "repo"); let b = s(&c.evidence, "branch");
                if !seen.iter().any(|(rr, bb)| rr == &r && bb == &b) {
                    seen.push((r, b)); branches.push(c.evidence.clone()); details.push(c.detail.clone());
                }
            } else {
                fails.push(format!("- {}（{}）：{}", label(t), t, c.detail));
            }
        }
        if fails.is_empty() && !branches.is_empty() {
            discover_extra_branches(task, &mut seen, &mut branches, &mut details).await;
        }
        let ok = fails.is_empty() && !branches.is_empty();
        if !ok {
            if fails.is_empty() { fails.push(format!("- {}（{}）：未提交有效的分支证据", label(t), t)); }
            failed.extend(fails);
        }
        let status = if ok { "verified" } else { "invalid" };
        let title = if branches.len() == 1 { format!("{} · {}", s(&branches[0], "repo"), s(&branches[0], "branch")) }
            else if branches.is_empty() { String::new() } else { format!("{} 个仓库分支", branches.len()) };
        let external_id = branches.iter().map(|b| format!("{}:{}", s(b, "repo"), s(b, "branch"))).collect::<Vec<_>>().join("，");
        let detail = if details.is_empty() { "未提交有效分支".to_string() } else { details.join("；") };
        items.push(json!({
            "type": t, "label": label(t), "required": true, "status": status,
            "value": if branches.len() == 1 { branches[0].clone() } else { Value::Array(branches.clone()) },
            "url": "", "external_id": external_id, "title": title, "detail": detail,
            "evidence": json!({"branches": branches})
        }));
    }
    let ok = failed.is_empty();
    let summary = if ok {
        format!("交付要求已验证：{}", items.iter().map(|x| format!("{} ✓", s(x, "label"))).collect::<Vec<_>>().join(" · "))
    } else {
        format!("交付要求未满足（{} 项）：\n{}", failed.len(), failed.join("\n"))
    };
    Evaluation { ok, items, summary }
}

/// Persist the evaluation records (upsert per task+stage+type).
pub fn save_evaluation(conn: &rusqlite::Connection, task_id: &str, stage: &Value, ev: &Evaluation, attempt_no: i64, run_id: &str) {
    let stage_id = s(stage, "id");
    let seq = stage.get("seq").and_then(|x| x.as_i64()).unwrap_or(0);
    let now = now_ms();
    for it in &ev.items {
        let ty = s(it, "type");
        let id = new_id("deliv");
        let _ = conn.execute(
            "INSERT INTO task_deliverables(id,task_id,stage_id,stage_seq,type,label,required,status,value,url,external_id,title,detail,evidence,attempt_no,run_id,checked_at,created_at) \
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
             ON CONFLICT(task_id,stage_id,type) DO UPDATE SET status=excluded.status, value=excluded.value, url=excluded.url, external_id=excluded.external_id, title=excluded.title, detail=excluded.detail, evidence=excluded.evidence, attempt_no=excluded.attempt_no, run_id=excluded.run_id, checked_at=excluded.checked_at, label=excluded.label",
            rusqlite::params![id, task_id, stage_id, seq, ty, s(it, "label"), 1i64, s(it, "status"), it.get("value").map(|v| v.to_string()).unwrap_or_else(|| "null".into()), s(it, "url"), s(it, "external_id"), s(it, "title"), s(it, "detail"), it.get("evidence").map(|v| v.to_string()).unwrap_or_else(|| "null".into()), attempt_no, run_id, now, now],
        );
    }
}

/// API view: deliverables with evidence/value parsed back into JSON.
pub fn list_deliverables(conn: &rusqlite::Connection, task_id: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM task_deliverables WHERE task_id=? ORDER BY stage_seq, type", &[&task_id]).into_iter().map(|mut r| {
        for k in ["value", "evidence"] {
            if let Some(x) = r.get(k).and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok()) { r[k] = x; }
        }
        r
    }).collect()
}

/// Prompt block appended to a Builder stage that declares 交付要求.
pub fn prompt_block(requires: &[String]) -> String {
    if requires.is_empty() { return String::new(); }
    let mut lines = vec!["【交付要求 · 本阶段必须全部满足（缺一项或校验不通过 → 本阶段不通过并自动返工）】".to_string()];
    for t in requires {
        if t == "git_branch" {
            lines.push("- Git 分支（git_branch）：在任务工作区 `repos/<repo>` 里新建并切换到非默认分支，至少 1 个新 commit、有文件改动；不要提交到默认分支。提交：{\"repo\":\"<仓库目录名>\",\"branch\":\"feature/<简短名>\",\"base\":\"<基线分支，如 main>\"}。**改动多个仓库时每个仓库都要提交**：把 `git_branch` 写成对象数组（如 [{\"repo\":\"a\",...},{\"repo\":\"b\",...}]），或分多条列出；引擎会逐个核验（也会自动补查 repos/ 下其它处于非默认交付分支的仓库）。".to_string());
        }
    }
    lines.push("完成后把证据放在最终回复末尾的 ```puck-deliverables 代码块里（键名=类型名，只列本阶段要求的），同时也写入工作区 `.puck/deliverables.json`。引擎会真实核验 git 状态（分支、提交、改动文件、远端是否已 push）；未通过会被打回并重试。".to_string());
    lines.push("示例：\n```puck-deliverables\n{\"git_branch\":{\"repo\":\"my-repo\",\"branch\":\"feature/x\",\"base\":\"main\"}}\n```".to_string());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_labels_cover_git_branch() {
        for t in TYPES { assert!(is_type(t)); assert!(!label(t).is_empty()); }
        assert!(!is_type("bogus"));
    }

    #[test]
    fn extract_marker_block_and_fenced_fallback() {
        let out = "done\n```puck-deliverables\n{\"git_branch\":{\"branch\":\"feature/new\"}}\n```\nbye";
        let v = extract_marker_json(out).unwrap();
        assert_eq!(v["git_branch"]["branch"], "feature/new");
        let out2 = "x\n```json\n{\"git_branch\":{\"branch\":\"feature/a\"}}\n```\n";
        assert!(extract_marker_json(out2).is_none());
        assert!(extract_fenced_json(out2).is_some());
    }

    #[test]
    fn collect_evidence_merges_file_and_reply_reply_wins() {
        let dir = std::env::temp_dir().join(format!("puck-deliv-test-{}", now_ms()));
        let puck = dir.join(".puck"); std::fs::create_dir_all(&puck).unwrap();
        std::fs::write(puck.join("deliverables.json"), r#"{"git_branch":{"branch":"feature/old"}}"#).unwrap();
        let out = "```puck-deliverables\n{\"git_branch\":{\"branch\":\"feature/new\"}}\n```";
        let ev = collect_evidence(out, dir.to_str().unwrap());
        assert_eq!(ev["git_branch"]["branch"], "feature/new");
        let _ = std::fs::remove_dir_all(&dir);
    }


    async fn t_git(dir: &Path, args: &[&str]) -> String {
        let out = tokio::process::Command::new("git").arg("-C").arg(dir).args(args).output().await.expect("git");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[tokio::test]
    async fn git_branch_validator_accepts_real_branch_and_rejects_base_or_missing() {
        let dir = std::env::temp_dir().join(format!("puck-git-val-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.to_str().unwrap();
        t_git(&dir, &["init", "-q", "-b", "main"]).await;
        t_git(&dir, &["config", "user.email", "test@puck.local"]).await;
        t_git(&dir, &["config", "user.name", "Puck Test"]).await;
        std::fs::write(dir.join("a.txt"), "base\n").unwrap();
        t_git(&dir, &["add", "-A"]).await;
        t_git(&dir, &["commit", "-qm", "base"]).await;
        t_git(&dir, &["checkout", "-qb", "feature/x"]).await;
        std::fs::write(dir.join("b.txt"), "feature\n").unwrap();
        t_git(&dir, &["add", "-A"]).await;
        t_git(&dir, &["commit", "-qm", "feature work"]).await;

        let task = json!({"workspace": p});
        let good = check_git_branch(&task, &json!({"branch": "feature/x", "base": "main"})).await;
        assert!(good.ok, "expected valid branch: {}", good.detail);
        assert!(good.detail.contains("领先 main 1 个 commit"), "{}", good.detail);
        let base = check_git_branch(&task, &json!({"branch": "main", "base": "main"})).await;
        assert!(!base.ok, "base branch must be rejected");
        let missing = check_git_branch(&task, &json!({"branch": "feature/nope", "base": "main"})).await;
        assert!(!missing.ok, "missing branch must be rejected");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn git_branch_validator_requires_branch_pushed_to_origin() {
        let root = std::env::temp_dir().join(format!("puck-git-push-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let origin = root.join("origin.git");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        t_git(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]).await;
        t_git(&work, &["init", "-q", "-b", "main"]).await;
        t_git(&work, &["config", "user.email", "test@puck.local"]).await;
        t_git(&work, &["config", "user.name", "Puck Test"]).await;
        t_git(&work, &["remote", "add", "origin", origin.to_str().unwrap()]).await;
        std::fs::write(work.join("a.txt"), "base\n").unwrap();
        t_git(&work, &["add", "-A"]).await;
        t_git(&work, &["commit", "-qm", "base"]).await;
        t_git(&work, &["checkout", "-qb", "feature/pushed"]).await;
        std::fs::write(work.join("b.txt"), "feature\n").unwrap();
        t_git(&work, &["add", "-A"]).await;
        t_git(&work, &["commit", "-qm", "feature work"]).await;

        let task = json!({"workspace": work.to_str().unwrap()});
        let not_pushed = check_git_branch(&task, &json!({"branch": "feature/pushed", "base": "main"})).await;
        assert!(!not_pushed.ok, "local-only branch must be rejected: {}", not_pushed.detail);
        assert!(not_pushed.detail.contains("origin") || not_pushed.detail.contains("push"), "{}", not_pushed.detail);

        t_git(&work, &["push", "-q", "origin", "feature/pushed"]).await;
        let pushed = check_git_branch(&task, &json!({"branch": "feature/pushed", "base": "main"})).await;
        assert!(pushed.ok, "pushed branch must pass: {}", pushed.detail);

        std::fs::write(work.join("c.txt"), "unpushed fix\n").unwrap();
        t_git(&work, &["add", "-A"]).await;
        t_git(&work, &["commit", "-qm", "unpushed fix"]).await;
        let stale = check_git_branch(&task, &json!({"branch": "feature/pushed", "base": "main"})).await;
        assert!(!stale.ok, "remote head behind local head must be rejected: {}", stale.detail);
        assert!(stale.detail.contains("未 push"), "{}", stale.detail);

        t_git(&work, &["push", "-q", "origin", "feature/pushed"]).await;
        let fixed = check_git_branch(&task, &json!({"branch": "feature/pushed", "base": "main"})).await;
        assert!(fixed.ok, "after push it must pass again: {}", fixed.detail);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn evaluate_stage_verifies_git_evidence_and_fails_on_missing_evidence() {
        let dir = std::env::temp_dir().join(format!("puck-deliv-eval-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.to_str().unwrap();
        t_git(&dir, &["init", "-q", "-b", "main"]).await;
        t_git(&dir, &["config", "user.email", "test@puck.local"]).await;
        t_git(&dir, &["config", "user.name", "Puck Test"]).await;
        std::fs::write(dir.join("a.txt"), "base\n").unwrap();
        t_git(&dir, &["add", "-A"]).await;
        t_git(&dir, &["commit", "-qm", "base"]).await;
        t_git(&dir, &["checkout", "-qb", "feature/y"]).await;
        std::fs::write(dir.join("b.txt"), "y\n").unwrap();
        t_git(&dir, &["add", "-A"]).await;
        t_git(&dir, &["commit", "-qm", "feature y"]).await;

        let task = json!({"workspace": p});
        let stage = json!({"id": "s1", "seq": 1, "role": "builder", "requires": ["git_branch"]});
        let ok_out = "done\n```puck-deliverables\n{\"git_branch\":{\"branch\":\"feature/y\",\"base\":\"main\"}}\n```\n";
        let ev = evaluate_stage(&task, &stage, ok_out).await;
        assert!(ev.ok, "{}", ev.summary);
        assert_eq!(ev.items[0]["status"], "verified");
        assert_eq!(ev.items[0]["type"], "git_branch");
        // No evidence → missing, and missing evidence must not call any external MCP.
        let ev2 = evaluate_stage(&task, &stage, "just text, no evidence block").await;
        assert!(!ev2.ok);
        assert_eq!(ev2.items[0]["status"], "missing");
        // Wrong branch → invalid.
        let bad_out = "```puck-deliverables\n{\"git_branch\":{\"branch\":\"main\",\"base\":\"main\"}}\n```";
        let ev3 = evaluate_stage(&task, &stage, bad_out).await;
        assert!(!ev3.ok);
        assert_eq!(ev3.items[0]["status"], "invalid");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn requires_from_stage_accepts_json_or_string_column() {
        let a = json!({"requires": ["git_branch", "bogus"]});
        assert_eq!(requires_from_stage(&a), vec!["git_branch"]);
        let b = json!({"requires": "[\"bogus\"]"});
        assert!(requires_from_stage(&b).is_empty());
        assert!(requires_from_stage(&json!({})).is_empty());
    }

    #[tokio::test]
    async fn multi_repo_git_branches_are_verified_and_recorded() {
        let ws = std::env::temp_dir().join(format!("puck-git-multi-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        for repo in ["alpha", "beta"] {
            let dir = ws.join("repos").join(repo);
            std::fs::create_dir_all(&dir).unwrap();
            t_git(&dir, &["init", "-q", "-b", "main"]).await;
            t_git(&dir, &["config", "user.email", "test@puck.local"]).await;
            t_git(&dir, &["config", "user.name", "Puck Test"]).await;
            std::fs::write(dir.join("a.txt"), "base\n").unwrap();
            t_git(&dir, &["add", "-A"]).await;
            t_git(&dir, &["commit", "-qm", "base"]).await;
            t_git(&dir, &["checkout", "-qb", "feature/shared"]).await;
            std::fs::write(dir.join("b.txt"), format!("{repo} feature\n")).unwrap();
            t_git(&dir, &["add", "-A"]).await;
            t_git(&dir, &["commit", "-qm", "feature work"]).await;
        }
        let task = json!({"workspace": ws.to_str().unwrap()});
        let stage = json!({"id": "s1", "seq": 1, "role": "builder", "requires": ["git_branch"]});
        // Builder only submits one repo; the other repo's delivered branch is discovered
        // from the workspace and verified against real git state.
        let out = "done\n```puck-deliverables\n{\"git_branch\":{\"repo\":\"alpha\",\"branch\":\"feature/shared\",\"base\":\"main\"}}\n```\n";
        let ev = evaluate_stage(&task, &stage, out).await;
        assert!(ev.ok, "{}", ev.summary);
        let branches = ev.items[0]["evidence"]["branches"].as_array().unwrap();
        assert_eq!(branches.len(), 2, "both repos recorded: {:?}", branches);
        let repos: Vec<&str> = branches.iter().filter_map(|b| b.get("repo").and_then(|x| x.as_str())).collect();
        assert!(repos.contains(&"alpha") && repos.contains(&"beta"), "repos={:?}", repos);
        assert!(ev.items[0]["detail"].as_str().unwrap().contains("alpha") && ev.items[0]["detail"].as_str().unwrap().contains("beta"));
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn doc_only_branch_is_rejected_as_not_implemented() {
        let dir = std::env::temp_dir().join(format!("puck-git-doconly-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        t_git(&dir, &["init", "-q", "-b", "main"]).await;
        t_git(&dir, &["config", "user.email", "test@puck.local"]).await;
        t_git(&dir, &["config", "user.name", "Puck Test"]).await;
        std::fs::write(dir.join("a.go"), "package main\n").unwrap();
        t_git(&dir, &["add", "-A"]).await;
        t_git(&dir, &["commit", "-qm", "base"]).await;
        t_git(&dir, &["checkout", "-qb", "feature/docs-only"]).await;
        std::fs::write(dir.join("README.md"), "only docs\n").unwrap();
        t_git(&dir, &["add", "-A"]).await;
        t_git(&dir, &["commit", "-qm", "docs: only documentation"]).await;
        let task = json!({"workspace": dir.to_str().unwrap()});
        let c = check_git_branch(&task, &json!({"branch": "feature/docs-only", "base": "main"})).await;
        assert!(!c.ok, "doc-only branch must not pass as an implementation: {}", c.detail);
        assert!(c.detail.contains("只有文档改动"), "{}", c.detail);
        let _ = std::fs::remove_dir_all(&dir);
    }

}

