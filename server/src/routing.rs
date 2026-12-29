//! Task creation, semantic workflow classification, and workbench task actions.
//!
//! External chat-platform integrations are intentionally not part of the open-source edition. Tasks are
//! created and controlled through the web workbench / HTTP API; the "Main Agent" role is still
//! used for semantic workflow classification and AI title generation.

use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::time::Duration;

use crate::db::*;
use crate::pipeline::start_pipeline;
use crate::resources::*;
use crate::state::AppState;

pub const STATUS_LABEL: [(&str, &str); 10] = [
    ("queued", "排队中"), ("building", "Builder 执行中"), ("reviewing", "Reviewer 审核中"), ("testing", "Tester 验收中"),
    ("awaiting_signoff", "待签收"), ("needs_input", "需要你确认"), ("done", "已签收"), ("failed", "执行失败"),
    ("cancelled", "已停止"), ("archived", "已归档"),
];
pub fn status_label(status: &str) -> &'static str {
    STATUS_LABEL.iter().find(|(k, _)| *k == status).map(|(_, v)| *v).unwrap_or("未知")
}

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn chars_len(t: &str) -> usize { t.chars().count() }
fn trunc_chars(t: &str, n: usize) -> String { t.chars().take(n).collect() }

// ---------------------------------------------------------------------------
// Title heuristics
// ---------------------------------------------------------------------------
pub const TASK_TITLE_MAX: usize = 56;

fn cut_clause(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    for i in 0..chars.len() {
        let c = chars[i];
        let cut = match c {
            '，' | '；' | '。' | '！' | '？' | '!' | '?' => true,
            ',' | ';' | '.' => chars.get(i + 1).map(|n| n.is_whitespace()).unwrap_or(true),
            _ => false,
        };
        if cut { return chars[..i].iter().collect::<String>().trim().to_string(); }
    }
    s.trim().to_string()
}

/// Add readable spacing between CJK and ASCII tokens without touching identifiers.
pub(crate) fn space_cjk_ascii(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let p = chars[i - 1];
            let p_alnum = p.is_ascii_alphanumeric() || p == '`';
            let c_alnum = c.is_ascii_alphanumeric() || c == '`';
            let p_cjk = !p.is_ascii() && p.is_alphanumeric();
            let c_cjk = !c.is_ascii() && c.is_alphanumeric();
            if (p_alnum && c_cjk) || (p_cjk && c_alnum) { out.push(' '); }
        }
        out.push(c);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Truncate on a safe boundary and signal the cut with `…`.
pub(crate) fn truncate_title_smart(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max { return s.trim().to_string(); }
    let limit = max.saturating_sub(1);
    let mut end = limit;
    let is_word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/' | '.' | '@');
    if end > 0 && end < chars.len() && is_word(chars[end - 1]) && is_word(chars[end]) {
        let mut start = end;
        while start > 0 && is_word(chars[start - 1]) { start -= 1; }
        if start >= limit / 2 { end = start; }
    }
    let mut out: String = chars[..end].iter().collect();
    while out.ends_with(|c: char| c.is_whitespace() || matches!(c, '·' | ':' | '：' | '，' | ',' | '；' | ';' | '的')) { out.pop(); }
    format!("{}…", out.trim_end())
}

fn review_title(line: &str) -> Option<String> {
    let re = Regex::new(r"(?i)^\s*(?:(?:请|麻烦|帮我|帮忙|给我|能否|可以|再)\s*)*(CR|code\s*review|review|代码审查|代码评审|评审|审查)\s*(?:一下|下)?\s*([A-Za-z0-9_.-]+)\s*(?:的|里|中|上)?\s*([A-Za-z0-9_./@-]+)\s*(?:这个|这条|该|此)?\s*(分支|MR|PR|commit|提交)?").ok()?;
    let caps = re.captures(line)?;
    let m = caps.get(0)?;
    let verb_raw = caps.get(1)?.as_str().to_lowercase();
    let repo = caps.get(2)?.as_str().trim();
    let target = caps.get(3)?.as_str().trim();
    if repo.is_empty() || target.is_empty() { return None; }
    let kind_raw = caps.get(4).map(|x| x.as_str()).unwrap_or("");
    let rest = line[m.end()..].trim().trim_matches(|c: char| "。.!！?？，,;；:： ".contains(c));
    if kind_raw.is_empty() && !rest.is_empty() { return None; }
    let verb = if verb_raw == "cr" { "CR" } else { "评审" };
    let kind = match kind_raw {
        "分支" => " 分支",
        "MR" => " MR",
        "PR" => " PR",
        "commit" | "提交" => " 提交",
        _ => if line.contains("分支") { " 分支" } else { "" },
    };
    let full = format!("{} {} 的 {}{}", verb, repo, target, kind);
    if chars_len(&full) <= TASK_TITLE_MAX { return Some(full); }
    let no_repo = format!("{} {}{}", verb, target, kind);
    if chars_len(&no_repo) <= TASK_TITLE_MAX { return Some(no_repo); }
    Some(truncate_title_smart(&no_repo, TASK_TITLE_MAX))
}

/// Build a concise, readable task title from the user's prompt.
pub fn title_from_prompt(prompt: &str) -> String {
    let raw_first = prompt.lines().map(|l| l.trim()).find(|l| !l.is_empty()).unwrap_or("未命名任务");
    let stripped = Regex::new(r"^https?://\S+\s+").ok().map(|re| re.replace(raw_first, "").trim().to_string()).unwrap_or_default();
    let first = if stripped.is_empty() { raw_first } else { stripped.as_str() };
    if let Some(t) = review_title(first) { return truncate_title_smart(&t, TASK_TITLE_MAX); }
    let mut s = first.to_string();
    if let Ok(re) = Regex::new(r"^(?:(?:请|麻烦|帮我|帮忙|给我|能否|可以|你帮我|我想让你|我想要|我想|再)\s*)*(?:(?:创建一个|创建|做一份|做一下|来一份|来一个|写一份|写一个|做一个|生成一份|生成一个|生成|调研|写|做|一个|一份|一段|简短的|简单的|详细的)\s*)*") {
        s = re.replace(&s, "").to_string();
    }
    s = s.trim().to_string();
    if s.is_empty() { s = first.to_string(); }
    if let Ok(re) = Regex::new(r"(?i)\b(CR|review)\s*一下\s*") { s = re.replace(&s, "$1 ").to_string(); }
    s = cut_clause(&s);
    if let Ok(re) = Regex::new(r"[（(]约?\s*\d+[^）)]*[）)]\s*$") { s = re.replace(&s, "").to_string(); }
    if let Ok(re) = Regex::new(r"(?:这个|这条|该|此)分支") { s = re.replace_all(&s, "分支").to_string(); }
    if let Ok(re) = Regex::new(r"(?:一下吧|一下|吧|呀|啊|谢谢|可以吗|行吗|好吗)[!！。.\s]*$") { s = re.replace(&s, "").to_string(); }
    let mut s = space_cjk_ascii(s.trim());
    s = s.trim_matches(|c: char| matches!(c, '：' | ':' | '，' | ',' | '；' | ';')).trim().to_string();
    if s.is_empty() { s = trunc_chars(first, TASK_TITLE_MAX); }
    truncate_title_smart(&s, TASK_TITLE_MAX)
}

// ---------------------------------------------------------------------------
// Main Session context (minimal: tasks + context estimate)
// ---------------------------------------------------------------------------
pub fn refresh_main_context(state: &AppState, gid: &str) -> Value {
    let conn = state.db.lock().unwrap();
    let main = ensure_main_session(&conn, &state.cfg, gid);
    let task_rows = q(&conn, "SELECT code, title FROM tasks WHERE group_id=? AND COALESCE(schedule_id,'')='' AND status NOT IN ('done','cancelled','archived') ORDER BY updated_at DESC LIMIT 50", &[&gid]);
    let used = 160 + task_rows.iter().map(|t| 24 + (chars_len(&s(t, "title")) as i64) / 2).sum::<i64>();
    let window = 128000i64;
    let pct = ((used as f64 / window as f64) * 10000.0).round() / 100.0;
    let _ = conn.execute("UPDATE sessions SET context_used=?, context_window=?, context_pct=?, last_active_at=? WHERE id=?", rusqlite::params![used, window, pct, now_ms(), s(&main, "id")]);
    let mut m = main.clone();
    m["context_used"] = json!(used); m["context_window"] = json!(window); m["context_pct"] = json!(pct);
    m
}

pub fn rotate_main(state: &AppState, gid: &str, reason: &str) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let cur = ensure_main_session(&conn, &state.cfg, gid);
    let count = q(&conn, "SELECT id FROM sessions WHERE kind='main' AND group_id=?", &[&gid]).len() as i64;
    let lineage = format!("main-{}", gid);
    let next_id = format!("main-{}-s{}", gid, count + 1);
    let ts = now_ms();
    let cur_id = s(&cur, "id");
    let _ = conn.execute("UPDATE sessions SET status='handoff', last_active_at=? WHERE id=?", rusqlite::params![ts, cur_id]);
    let _ = conn.execute("INSERT INTO sessions(id, kind, lineage_id, status, executor, context_used, context_window, context_pct, context_source, handoff_from, handoff_reason, created_at, last_active_at, summary, group_id) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![next_id, "main", lineage, "active", "orchestrator", 0, 128000, 0.0, "estimated", cur_id, reason, ts, ts, "轮替重建：仅含任务索引，不含其他会话消息正文", gid]);
    let _ = conn.execute("INSERT INTO handoffs(id, task_id, role, from_session_id, to_session_id, reason, trigger_pct, packet, created_at, group_id) VALUES(?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![new_id("handoff"), Option::<String>::None, "main", cur_id, next_id, reason, cur.get("context_pct").and_then(|v| v.as_f64()).unwrap_or(0.0), "{}", ts, gid]);
    drop(conn);
    refresh_main_context(state, gid);
    Ok(json!({"from": cur_id, "to": next_id, "reason": reason}))
}

// ---------------------------------------------------------------------------
// Task creation
// ---------------------------------------------------------------------------
pub fn create_task(
    state: &AppState,
    conn: &rusqlite::Connection,
    gid: &str,
    prompt: &str,
    title: Option<&str>,
    requester: &Value,
    source: &str,
    repo_ids: Option<&Vec<String>>,
    workflow: Option<&str>,
    project_id: Option<&str>,
    code_override: Option<&str>,
) -> Value {
    let cfg = &state.cfg;
    let id = new_id("task");
    // Scheduled executions use their own SCH-* execution code and never consume the
    // workspace task sequence (PUCK-xx etc.). Other tasks keep the normal allocator.
    let code = match code_override.map(|x| x.trim()).filter(|x| !x.is_empty()) {
        Some(c) => c.chars().filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_').collect::<String>(),
        None => next_task_code(conn, cfg, gid),
    };
    let workspace = cfg.workspace_root.join(&code);
    let _ = std::fs::create_dir_all(&workspace);
    let ts = now_ms();
    let repos = resolve_repos_for_task(conn, gid, prompt, repo_ids);
    let mut used = HashSet::new();
    let mut dir_map = Map::new();
    for r in &repos { dir_map.insert(s(r, "id"), json!(repo_dir_name(r, &mut used))); }
    let repo_ids_json = if repos.is_empty() { None } else { Some(json!(repos.iter().map(|r| s(r, "id")).collect::<Vec<_>>()).to_string()) };
    let dir_map_json = if repos.is_empty() { None } else { Some(Value::Object(dir_map).to_string()) };
    // A scheduled task's title comes from its explicit title template (and intentionally
    // appears in the rendered prompt/template), so the "title must not echo the prompt"
    // guard does not apply to `source == "schedule"`.
    let ai_title = title.and_then(|t| crate::titles::clean_title(t)).filter(|t| source == "schedule" || !crate::titles::title_matches_raw(t, prompt));
    let title_is_ai = ai_title.is_some();
    let title_clean = ai_title.unwrap_or_else(|| title_from_prompt(prompt));
    let repo_id_list: Vec<String> = repos.iter().map(|r| s(r, "id")).collect();
    // Scheduled tasks are not user-authored prompts: unless the schedule explicitly names a
    // project, never infer one from prompt keywords (a news digest mentioning a project name
    // must not be auto-attached to it).
    let (resolved_project, project_source) = if source == "schedule" && project_id.map(|x| x.trim().is_empty()).unwrap_or(true) {
        (None, String::new())
    } else {
        crate::projects::resolve_project_heuristic(conn, gid, prompt, &repo_id_list, project_id)
    };
    let wf = crate::workflows::resolve_workflow_for_task(conn, gid, workflow, prompt);
    let wf_snapshot = crate::workflows::snapshot_for_new_task(conn, cfg, gid, &wf);
    let _ = conn.execute(
        "INSERT INTO tasks(id, code, title, prompt, status, stage, requester_id, requester_name, workspace, group_id, repo_ids, repo_dir_map, workflow, workflow_config, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, code, title_clean, prompt, "queued", "queued", s(requester, "userId"), s(requester, "name"), workspace.to_string_lossy(), gid, repo_ids_json, dir_map_json, wf, wf_snapshot, ts, ts],
    );
    let req_wf = workflow.unwrap_or("").trim().to_lowercase();
    let wf_source = if crate::workflows::is_editable(&req_wf) { "explicit" } else { "auto" };
    let _ = conn.execute("UPDATE tasks SET workflow_source=?, workflow_reason='', workflow_confidence=0 WHERE id=?", rusqlite::params![wf_source, id]);
    let _ = conn.execute("UPDATE tasks SET title_source=?, title_updated_at=?, title_note='' WHERE id=?", rusqlite::params![if title_is_ai { "ai:create" } else { "heuristic" }, if title_is_ai { Some(ts) } else { None }, id]);
    let _ = conn.execute("INSERT INTO sessions(id, kind, task_id, role, lineage_id, status, executor, context_used, context_window, context_pct, context_source, created_at, last_active_at, summary) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![format!("puck-task-{}", code.to_lowercase()), "task", id, "puck", format!("task-{}", code), "active", "orchestrator", 0, 128000, 0.0, "estimated", ts, ts, "Task Session：任务事实与对话中心；状态优先、可从 DB 重建。"]);
    add_event(conn, &id, "task_created", &format!("任务 {} 创建：{}", code, title_clean), Some(json!({"source": source, "groupId": gid, "titleSource": if title_is_ai { "ai:create" } else { "heuristic" }, "repos": repos.iter().map(|r| s(r, "name")).collect::<Vec<_>>()})));
    if let Some(p) = &resolved_project {
        if crate::projects::apply_project_to_task(conn, &id, p, &project_source).is_ok() {
            add_event(conn, &id, "project_classified", &format!("任务归属项目：{}（{}）", s(p, "name"), match project_source.as_str() { "explicit" => "手动选择", "repo" => "按代码库识别", _ => "按描述识别" }), Some(json!({"projectId": s(p, "id"), "project": s(p, "name"), "source": project_source, "e2eMode": s(p, "e2eMode")})));
        }
    } else {
        let pending = if source == "schedule" { "unassigned" } else { "pending" };
        let _ = conn.execute("UPDATE tasks SET project_source=? WHERE id=? AND (project_source IS NULL OR project_source='')", rusqlite::params![pending, &id]);
    }
    get_task(conn, &id).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Task input / reopen / signoff / stop / retry
// ---------------------------------------------------------------------------
pub fn add_task_input(state: &AppState, task: &Value, text: &str, kind: &str, message_id: Option<&str>) -> Value {
    let conn = state.db.lock().unwrap();
    add_task_input_conn(&conn, state, task, text, kind, message_id)
}

pub fn add_task_input_conn(conn: &rusqlite::Connection, state: &AppState, task: &Value, text: &str, kind: &str, message_id: Option<&str>) -> Value {
    if s(task, "status") == "archived" || get_task(conn, &task_id(task)).map(|t| s(&t, "status") == "archived").unwrap_or(false) {
        return Value::Null;
    }
    let id = new_id("input");
    let tid = task_id(task);
    let ts = now_ms();
    let _ = conn.execute("INSERT INTO task_inputs(id, task_id, message_id, text, kind, status, created_at) VALUES(?,?,?,?,?,?,?)", rusqlite::params![id, tid, message_id, text, kind, "pending", ts]);
    let label = match kind { "steer" => "补充", "signoff_fix" => "退回/修改要求", "answer" => "回答", "retry" => "重试", _ => "输入" };
    add_event(conn, &tid, "user_input", &format!("收到{}：{}", label, trunc_chars(text, 160)), Some(json!({"inputId": id, "kind": kind})));
    touch_task(conn, &tid);
    let is_active = state.active_tasks.lock().unwrap().contains(&tid);
    if !is_active { start_pipeline(state.clone(), tid.clone()); }
    q1(conn, "SELECT * FROM task_inputs WHERE id=?", &[&id]).unwrap_or(Value::Null)
}

fn reopen_done_task_db(conn: &rusqlite::Connection, task: &Value, feedback: &str, kind: &str, actor: &str) -> Result<(Value, Option<String>), String> {
    let feedback = feedback.trim();
    if feedback.is_empty() { return Err("请填写需要修改的内容".into()); }
    let fresh = get_task(conn, &task_id(task)).ok_or("任务不存在")?;
    let tid = task_id(&fresh);
    if s(&fresh, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不能重新打开".into()); }
    if s(&fresh, "status") != "done" {
        return Err(format!("只有已签收任务可以重新打开迭代（当前状态：{}）", status_label(&s(&fresh, "status"))));
    }
    let ts = now_ms();
    let old_signed = fresh.get("signed_at").cloned().unwrap_or(Value::Null);
    let changed = conn.execute(
        "UPDATE tasks SET status='building', stage='builder', signed_at=NULL, error=NULL, updated_at=? WHERE id=? AND status='done'",
        rusqlite::params![ts, tid],
    ).map_err(|e| e.to_string())?;
    if changed != 1 { return Err("任务状态已变化，请刷新后重试".into()); }
    let meta = json!({"reason": feedback, "previousSignedAt": old_signed, "kind": kind, "actor": actor});
    add_event(conn, &tid, "task_reopened", "签收后重新打开任务：Builder 将按反馈修订并重新交付", Some(meta));
    Ok((get_task(conn, &tid).unwrap_or(Value::Null), None))
}

pub fn reopen_done_task(state: &AppState, conn: &rusqlite::Connection, task: &Value, feedback: &str, kind: &str, message_id: Option<&str>, actor: &str) -> Result<Value, String> {
    let (fresh, _) = reopen_done_task_db(conn, task, feedback, kind, actor)?;
    add_task_input_conn(conn, state, &fresh, feedback, kind, message_id);
    Ok(get_task(conn, &task_id(&fresh)).unwrap_or(Value::Null))
}

pub(crate) fn complete_signoff(conn: &rusqlite::Connection, tid: &str, event_text: &str, meta: Option<Value>, expected_delivery_at: Option<i64>) -> Result<Value, String> {
    let ts = now_ms();
    let changed = if let Some(expected) = expected_delivery_at {
        conn.execute(
            "UPDATE tasks SET status='done', signed_at=?, updated_at=? WHERE id=? AND status='awaiting_signoff' AND delivered_at=?",
            rusqlite::params![ts, ts, tid, expected],
        )
    } else {
        conn.execute(
            "UPDATE tasks SET status='done', signed_at=?, updated_at=? WHERE id=? AND status='awaiting_signoff'",
            rusqlite::params![ts, ts, tid],
        )
    }.unwrap_or(0);
    if changed != 1 { return Err("任务当前不在待签收状态".into()); }
    add_event(conn, tid, "signed", event_text, meta);
    Ok(get_task(conn, tid).unwrap_or(Value::Null))
}

pub fn do_signoff(conn: &rusqlite::Connection, task: &Value, _by: &str) -> Result<Value, String> {
    let fresh = get_task(conn, &task_id(task)).ok_or("任务不存在")?;
    if s(&fresh, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不可再签收或继续执行".into()); }
    if s(&fresh, "status") != "awaiting_signoff" { return Err("任务当前不在待签收状态".into()); }
    complete_signoff(conn, &task_id(&fresh), "交付已签收（工作台）", None, None)
}

pub fn do_stop(state: &AppState, task: &Value) -> Value {
    let conn = state.db.lock().unwrap();
    do_stop_conn(&conn, state, task)
}

pub fn do_stop_conn(conn: &rusqlite::Connection, state: &AppState, task: &Value) -> Value {
    let tid = task_id(task);
    let fresh = get_task(conn, &tid).unwrap_or_else(|| task.clone());
    if s(&fresh, "status") == "archived" { return fresh; }
    let ts = now_ms();
    let _ = conn.execute("UPDATE tasks SET status='cancelled', stage='cancelled', updated_at=? WHERE id=?", rusqlite::params![ts, tid]);
    add_event(conn, &tid, "cancelled", "任务已停止", None);
    if let Some(tx) = state.cancels.lock().unwrap().get(&tid) { let _ = tx.send(true); }
    get_task(conn, &tid).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Semantic workflow classification (Main Agent role)
// ---------------------------------------------------------------------------
pub fn build_workflow_classifier_prompt(prompt: &str) -> String {
    format!(r#"你是 Puck 的任务工作流分类器。请基于用户委托的语义判断交付类型，从 6 个工作流里选一个。必须按整体语义和用户真正要的产出判断，不能只因为出现某个词就机械匹配。

可选工作流：
- answer · 快速问答 / 调研（仅 Builder）：用户要的是只读问答、答疑、解释、概念/代码逻辑/代码位置查找、知识问答、轻量调研或现状说明；只需要直接回答问题或产出简短答案/调研报告，不需要改代码、不需要独立评审或验收。例：「帮我找一下这个指标上报的逻辑代码位置」「解释一下 xxx 是什么」「调研一下 xxx 现状」→ answer。
- review · 评审 / 巡检（仅 Reviewer）：用户要评审、审查、CR 一段代码/分支/方案/文档，或做运维巡检、监控数据核查、只读分析并给出评审/巡检报告；不需要改代码。例：「帮我 CR 一下这个分支」「巡检一下这些服务的连接数」→ review。
- diagnose · 定位 / 排查（定位 → 按需修复）：用户报告问题/故障/异常，要查根因、复现、收集证据、做根因分析，先只读定位再决定是否修复；重点是其当前要的产出是「诊断结论 / 根因报告与证据」，不是马上改代码。例：「帮我查一下这个接口 500 的根因」「定位一下这个任务为什么失败，先别改代码」「排查一下这个服务为什么变慢，只查不改」「同步的数据量这两天跌没了，查一下什么情况」→ diagnose。
- doc · 文档 / 方案 / 操作（Builder → Reviewer）：用户要编写或修订一份文档 / 方案 / 报告 / 说明 / PRD，**或**要求执行一次真实的运维 / 平台写操作（重启服务、清理数据、调整配置等，需 Builder 实际动手执行并回读结果作为证据、Reviewer 只读复核）。这两类工作结构相同（Builder → Reviewer，默认无 Tester / E2E）。例：「写一份 Q4 复盘报告」「整理一份使用说明」「重启一下测试服务」→ doc；只读巡检 / 查状态 / 看监控 → review；要改代码仓库 → dev。
- dev · 开发（方案→审核→开发→Code Review→验收）：用户要实现功能、修 bug、重构、写脚本/工具、修改代码或配置，需要真正落地代码改动。例：「实现 xxx 功能」「修复 xxx bug」「写个脚本」「重构 xxx」→ dev。
- standard · 标准交付（Builder→Reviewer→Tester）：其他需要完整三角色交付、且不属于上面五类的内容；不确定时兜底选 standard。

判断顺序建议：
1) 明确要写代码 / 修 bug / 实现功能 / 重构 / 写工具 → dev（即使提到原因、定位、排查；如「开发一个定位功能」「修复排查脚本的 bug」→ dev）。
2) 评审 / CR / 巡检 / 只读核查 → review（即使提到原因/问题；只读巡检、查状态、看监控都属于 review）。
3) 用户报告问题、要查根因 / 复现 / 证据、先定位再决定是否修 → diagnose（如「根因分析」「定位一下原因」「排查一下这个故障」「先定位，只查不改」）。
4) 纯解释 / 找代码位置 / 是什么 / 为什么的概念答疑 → answer（即使提到代码、指标、模块名）。
5) 产出一份文字材料，**或**实际执行一次运维 / 平台写操作并回读结果，且不改代码 → doc（如「写一份复盘报告」「整理使用说明」「重启一下服务」；只读巡检 / 查状态 → review；改代码 → dev）。
6) 其他或不确定 → standard。

只输出一个 JSON 对象（不要 markdown 代码块、不要解释、不要调用工具）：
{{"workflow":"answer|review|diagnose|doc|dev|standard","confidence":0.0,"reason":"一句话说明语义依据"}}

用户委托：
{}"#, prompt.trim())
}

pub fn parse_workflow_decision(raw: &str) -> Option<Value> {
    let t = raw.trim();
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    if end <= start { return None; }
    let v: Value = serde_json::from_str(t.get(start..=end)?).ok()?;
    let wf = v.get("workflow").and_then(|x| x.as_str()).map(|x| x.trim().to_lowercase())?;
    if !crate::workflows::is_editable(&wf) { return None; }
    let confidence = v.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.75).clamp(0.0, 1.0);
    let reason = v.get("reason").or_else(|| v.get("workflow_reason")).and_then(|x| x.as_str()).unwrap_or("").trim().chars().take(300).collect::<String>();
    Some(json!({"workflow": wf, "confidence": confidence, "reason": reason}))
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoWorkflowChoice {
    pub workflow: String,
    pub source: &'static str,
    pub reason: String,
    pub confidence: f64,
}

pub fn resolve_auto_workflow(
    semantic: Result<(&str, f64, &str), &str>,
    project_default: &str,
    project_name: &str,
    keyword_fallback: &str,
) -> AutoWorkflowChoice {
    let pd = project_default.trim().to_lowercase();
    let pd_ok = crate::workflows::is_editable(&pd);
    let pd_name = if project_name.trim().is_empty() { "项目" } else { project_name.trim() };
    match semantic {
        Ok((raw_wf, confidence, reason)) => {
            let wf = raw_wf.trim().to_lowercase();
            if crate::workflows::is_editable(&wf) && wf != "standard" {
                return AutoWorkflowChoice { workflow: wf, source: "semantic", reason: reason.trim().to_string(), confidence: confidence.clamp(0.0, 1.0) };
            }
            if pd_ok {
                return AutoWorkflowChoice {
                    workflow: pd,
                    source: "project-default",
                    reason: format!("语义判定为通用交付，按项目默认工作流：{}", pd_name),
                    confidence: 1.0,
                };
            }
            let wf = if crate::workflows::is_editable(&wf) { wf } else { "standard".to_string() };
            AutoWorkflowChoice { workflow: wf, source: "semantic", reason: reason.trim().to_string(), confidence: confidence.clamp(0.0, 1.0) }
        }
        Err(err) => {
            if pd_ok {
                return AutoWorkflowChoice {
                    workflow: pd,
                    source: "project-default",
                    reason: format!("语义分类不可用，按项目默认工作流：{}", pd_name),
                    confidence: 1.0,
                };
            }
            let kw = keyword_fallback.trim().to_lowercase();
            let kw = if crate::workflows::is_editable(&kw) { kw } else { "standard".to_string() };
            AutoWorkflowChoice {
                workflow: kw,
                source: "keyword-fallback",
                reason: format!("语义分类不可用，保留关键词规则兜底：{}", trunc_chars(err, 200)),
                confidence: 0.35,
            }
        }
    }
}

async fn ask_main_classifier(state: &AppState, gid: &str, prompt: String, run_prefix: &str) -> Result<String, String> {
    let (executor, model, reasoning) = {
        let conn = state.db.lock().unwrap();
        let rc = get_role_config(&conn, gid, crate::prompts::MAIN_ROLE);
        let ex = { let e = s(&rc, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } };
        let model = rc.get("model").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        let reasoning = rc.get("reasoning").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        (ex, model, reasoning)
    };
    let cwd = state.cfg.data_dir.join("main-agent");
    let _ = std::fs::create_dir_all(&cwd);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let req = crate::runtime::ExecRequest {
        run_id: new_id(run_prefix), task_code: "MAIN".into(), role: crate::prompts::MAIN_ROLE.into(),
        executor: executor.clone(), cwd: cwd.to_string_lossy().to_string(), prompt,
        session_id: None, model, reasoning, mcp_servers: vec![],
        dsh_agents_home: "".into(), dsh_bin: state.cfg.dsh_bin.clone(), dsh_args: state.cfg.dsh_args.clone(),
        pi_session_dir: state.cfg.data_dir.join("pi-sessions").to_string_lossy().to_string(),
        timeout_ms: 35_000,
    };
    let resp = crate::runtime::execute(&req, &state.cfg.runtime_url, None, cancel_rx).await
        .map_err(|e| format!("{}: {}", executor, trunc_chars(&e, 160)))?;
    Ok(resp.result.text.trim().to_string())
}

pub async fn classify_workflow_semantic(state: &AppState, gid: &str, prompt: &str) -> Result<Value, String> {
    let prompt_text = build_workflow_classifier_prompt(prompt);
    // One retry before giving up: a transient CLI/model stall (e.g. the classifier returning
    // no output within the idle window) should not immediately drop the task to keyword
    // fallback. Both attempts are logged so a real outage stays visible.
    let mut last_err = String::new();
    for attempt in 1..=2 {
        let started = now_ms();
        match ask_main_classifier(state, gid, prompt_text.clone(), "wfclassify").await {
            Ok(raw) => {
                eprintln!("[workflow-classify] attempt {}/2 finished in {}ms: {}", attempt, now_ms() - started, trunc_chars(&raw.replace('\n', " "), 240));
                match parse_workflow_decision(&raw) {
                    Some(d) => return Ok(d),
                    None => {
                        last_err = format!("工作流分类输出无法解析：{}", trunc_chars(&raw, 140));
                        eprintln!("[workflow-classify] attempt {}/2 unparseable: {}", attempt, last_err);
                    }
                }
            }
            Err(e) => {
                last_err = e;
                eprintln!("[workflow-classify] attempt {}/2 failed after {}ms: {}", attempt, now_ms() - started, last_err);
            }
        }
        if attempt == 1 { tokio::time::sleep(Duration::from_millis(800)).await; }
    }
    Err(last_err)
}

pub async fn preview_auto_workflow_semantic(state: &AppState, gid: &str, prompt: &str, patch: Option<&Map<String, Value>>, semantic: bool) -> Result<Value, String> {
    let kw = { let conn = state.db.lock().unwrap(); crate::workflows::preview_auto_workflow(&conn, gid, prompt, patch)? };
    if !semantic { return Ok(kw); }
    let kw_wf = s(&kw, "workflow");
    match classify_workflow_semantic(state, gid, prompt).await {
        Ok(d) => {
            let mut o = kw;
            let wf = s(&d, "workflow");
            o["workflow"] = json!(wf);
            o["via"] = json!("semantic");
            o["reason"] = d.get("reason").cloned().unwrap_or(Value::Null);
            o["confidence"] = d.get("confidence").cloned().unwrap_or(json!(0.75));
            o["matchedRule"] = Value::Null;
            o["matchedKeyword"] = Value::Null;
            o["fallbackUsed"] = json!(false);
            o["keywordFallback"] = json!({"workflow": kw_wf});
            Ok(o)
        }
        Err(e) => {
            let mut o = kw;
            o["via"] = json!("keyword");
            o["reason"] = json!(format!("语义分类不可用，按关键词规则兜底：{}", trunc_chars(&e, 120)));
            o["confidence"] = json!(0.35);
            o["semanticError"] = json!(trunc_chars(&e, 220));
            Ok(o)
        }
    }
}

// ---------------------------------------------------------------------------
// Panel task creation + actions
// ---------------------------------------------------------------------------
fn resolve_panel_target_group(state: &AppState, group_id: Option<&str>) -> Result<String, String> {
    match group_id.map(|g| g.trim()).filter(|g| !g.is_empty()) {
        Some(raw) => {
            let conn = state.db.lock().unwrap();
            let row = q1(&conn, "SELECT id FROM groups WHERE id=? OR slug=?", &[&raw, &raw])
                .ok_or_else(|| format!("目标工作空间不存在：{}", raw))?;
            Ok(get_value_str(&row, "id").to_string())
        }
        None => Ok(active_group_id(&state.db.lock().unwrap(), &state.cfg)),
    }
}

pub async fn create_task_from_panel(state: &AppState, prompt: &str, title: Option<&str>, notify: bool, repo_ids: Option<&Vec<String>>, workflow: Option<&str>, project_id: Option<&str>) -> Result<Value, String> {
    create_task_from_panel_in_group(state, prompt, title, notify, repo_ids, workflow, project_id, None).await
}

pub async fn create_task_from_panel_in_group(state: &AppState, prompt: &str, title: Option<&str>, _notify: bool, repo_ids: Option<&Vec<String>>, workflow: Option<&str>, project_id: Option<&str>, group_id: Option<&str>) -> Result<Value, String> {
    let clean = prompt.trim();
    if clean.is_empty() { return Err("请输入任务内容".into()); }
    let gid = resolve_panel_target_group(state, group_id)?;
    let mut panel_project: Option<String> = None;
    let mut panel_project_source = String::new();
    {
        let conn = state.db.lock().unwrap();
        let resolved_repos = crate::resources::resolve_repos_for_task(&conn, &gid, clean, repo_ids);
        let rids: Vec<String> = resolved_repos.iter().map(|r| s(r, "id")).collect();
        let (p, src) = crate::projects::resolve_project_heuristic(&conn, &gid, clean, &rids, project_id);
        if let Some(p) = p { panel_project = Some(s(&p, "id")); panel_project_source = src; }
    }
    if panel_project.is_none() && project_id.map(|x| x.trim().is_empty()).unwrap_or(true) {
        let projects_exist = { let conn = state.db.lock().unwrap(); !crate::projects::list_projects(&conn, &gid).is_empty() };
        if projects_exist {
            if let Ok(d) = crate::projects::classify_project_semantic(state, &gid, clean).await {
                let pid = s(&d, "projectId");
                let conf = d.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if !pid.is_empty() && conf >= 0.5 { panel_project = Some(pid); panel_project_source = "semantic".into(); }
            }
        }
    }
    let (project_default_wf, project_default_name): (String, String) = {
        let conn = state.db.lock().unwrap();
        panel_project.as_ref().and_then(|pid| crate::projects::get_project(&conn, &gid, pid))
            .map(|p| (s(&p, "defaultWorkflow"), s(&p, "name"))).unwrap_or_default()
    };
    let requested_wf = workflow.unwrap_or("").trim().to_lowercase();
    let explicit_wf: Option<String> = if crate::workflows::is_editable(&requested_wf) { Some(requested_wf.clone()) } else { None };
    let mut auto_choice: Option<AutoWorkflowChoice> = None;
    if explicit_wf.is_none() {
        let keyword_wf = {
            let conn = state.db.lock().unwrap();
            s(&crate::workflows::preview_auto_workflow(&conn, &gid, clean, None)?, "workflow")
        };
        let semantic = match classify_workflow_semantic(state, &gid, clean).await {
            Ok(d) => Ok((s(&d, "workflow"), d.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.75), s(&d, "reason"))),
            Err(e) => Err(e),
        };
        let choice = resolve_auto_workflow(
            semantic.as_ref().map(|(w, c, r)| (w.as_str(), *c, r.as_str())).map_err(|e| e.as_str()),
            &project_default_wf, &project_default_name, &keyword_wf,
        );
        auto_choice = Some(choice);
    }
    let ai_title = match crate::titles::generate_task_title(state, &gid, clean, title).await {
        Ok(t) => Some(t),
        Err(e) => { eprintln!("[title] panel title fallback: {}", trunc_chars(&e, 160)); None }
    };
    let task = {
        let conn = state.db.lock().unwrap();
        let requester = json!({"userId": state.cfg.owner_username, "name": state.cfg.owner_name});
        let create_pid = if panel_project_source == "explicit" { panel_project.as_deref() } else { None };
        let task = create_task(state, &conn, &gid, clean, ai_title.as_deref(), &requester, "panel", repo_ids, explicit_wf.as_deref(), create_pid, None);
        let tid = task_id(&task);
        if panel_project_source == "semantic" {
            if let Some(pid) = &panel_project {
                if let Some(p) = crate::projects::get_project(&conn, &gid, pid) {
                    if crate::projects::apply_project_to_task(&conn, &tid, &p, "semantic").is_ok() {
                        add_event(&conn, &tid, "project_classified", &format!("任务归属项目：{}（主 Agent 语义识别）", s(&p, "name")), Some(json!({"projectId": pid, "project": s(&p, "name"), "source": "semantic", "e2eMode": s(&p, "e2eMode")})));
                    }
                }
            }
        }
        if let Some(choice) = &auto_choice {
            let snapshot = crate::workflows::snapshot_for_new_task(&conn, &state.cfg, &gid, &choice.workflow);
            let _ = conn.execute(
                "UPDATE tasks SET workflow=?, workflow_config=?, workflow_source=?, workflow_reason=?, workflow_confidence=?, updated_at=? WHERE id=?",
                rusqlite::params![choice.workflow, snapshot, choice.source, choice.reason, choice.confidence, now_ms(), tid],
            );
            let src_label = match choice.source { "semantic" => "主 Agent 语义分析", "project-default" => "项目默认工作流", _ => "关键词规则兜底" };
            add_event(&conn, &tid, "workflow_classified", &format!("自动识别工作流 → {}（{}）", choice.workflow, src_label), Some(json!({"workflow": choice.workflow, "source": choice.source, "reason": choice.reason, "confidence": choice.confidence})));
        }
        get_task(&conn, &task_id(&task)).unwrap_or(task)
    };
    refresh_main_context(state, &gid);
    start_pipeline(state.clone(), task_id(&task));
    Ok(task)
}

pub async fn handle_panel_action(state: &AppState, id_or_code: &str, action: &str, payload: &Map<String, Value>) -> Result<Value, String> {
    let task = get_task(&state.db.lock().unwrap(), id_or_code).ok_or("任务不存在")?;
    if action == "archive" {
        let archived = crate::pipeline::archive_task(state, &task_id(&task)).await?;
        return Ok(json!({"ok": true, "task": archived}));
    }
    if s(&task, "status") == "archived" {
        return Err("任务已归档，仅保留过程记录与交付物，不可再继续执行或修改".into());
    }
    match action {
        "signoff" => {
            let conn = state.db.lock().unwrap();
            do_signoff(&conn, &task, "panel")?;
            add_event(&conn, &task_id(&task), "panel_action", "工作台签收", None);
            let t = get_task(&conn, &task_id(&task)).unwrap_or(Value::Null);
            Ok(json!({"task": t}))
        }
        "return" => {
            let reason = payload.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if reason.is_empty() { return Err("请填写退回原因".into()); }
            if s(&task, "status") == "done" {
                let conn = state.db.lock().unwrap();
                let fresh = reopen_done_task(state, &conn, &task, &reason, "signoff_fix", None, "panel-return")?;
                return Ok(json!({"task": fresh, "ack": "任务已重新打开，Builder 将按反馈修订"}));
            }
            add_task_input(state, &task, &reason, "signoff_fix", None);
            Ok(json!({"task": get_task(&state.db.lock().unwrap(), &task_id(&task)).unwrap_or(Value::Null), "ack": "已退回，Builder 将按反馈修订"}))
        }
        "reopen" => {
            let reason = payload.get("reason").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if reason.is_empty() { return Err("请填写需要修改的内容".into()); }
            if s(&task, "status") != "done" {
                return Err(format!("只有已签收任务可以重新打开迭代（当前状态：{}）", status_label(&s(&task, "status"))));
            }
            let conn = state.db.lock().unwrap();
            let fresh = reopen_done_task(state, &conn, &task, &reason, "signoff_fix", None, "panel")?;
            Ok(json!({"task": fresh, "ack": "任务已重新打开，Builder 将按反馈修订"}))
        }
        "answer" => {
            let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if text.is_empty() { return Err("请填写回复内容".into()); }
            add_task_input(state, &task, &text, "answer", None);
            let fresh = get_task(&state.db.lock().unwrap(), &task_id(&task)).unwrap_or(Value::Null);
            Ok(json!({"task": fresh, "ack": "已回复"}))
        }
        "stop" => { let t = do_stop(state, &task); Ok(json!({"task": t})) }
        "retry" => {
            let note = payload.get("note").and_then(|v| v.as_str()).unwrap_or("请继续处理该任务。");
            if s(&task, "status") == "done" {
                let conn = state.db.lock().unwrap();
                let fresh = reopen_done_task(state, &conn, &task, note, "retry", None, "panel-retry")?;
                return Ok(json!({"task": fresh, "ack": "任务已重新打开"}));
            }
            add_task_input(state, &task, note, "retry", None);
            Ok(json!({"task": get_task(&state.db.lock().unwrap(), &task_id(&task)).unwrap_or(Value::Null), "ack": "已重新开始"}))
        }
        "retitle" => {
            let tid = task_id(&task);
            let change = crate::titles::refresh_task_title(state, &tid, "manual", true).await;
            let fresh = get_task(&state.db.lock().unwrap(), &tid).unwrap_or(Value::Null);
            Ok(json!({"ok": true, "updated": change.is_some(), "change": change, "task": fresh}))
        }
        _ => Err(format!("未知操作：{}", action)),
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[test]
    fn leading_url_is_stripped_from_title() {
        let t = title_from_prompt("https://example.com/doc/123 基于这个方案实现一下大小写保持的功能");
        assert!(!t.contains("https://"), "got: {t}");
        assert!(t.contains("大小写保持"), "got: {t}");
        assert_eq!(title_from_prompt("https://example.com/only-a-link"), "https://example.com/only-a-link");
    }

    #[test]
    fn cr_prompt_becomes_clean_title_without_mid_identifier_cut() {
        let t = title_from_prompt("CR一下 demo-repo 的 feature/sample-branch 这个分支");
        assert_eq!(t, "CR demo-repo 的 feature/sample-branch 分支");
        assert!(chars_len(&t) <= TASK_TITLE_MAX);
        let t2 = title_from_prompt("帮我 CR 一下 demo-repo 的 fix/sample-branch 这个分支");
        assert_eq!(t2, "CR demo-repo 的 fix/sample-branch 分支");
    }

    #[test]
    fn generic_prompt_keeps_file_names_and_drops_trailing_clause() {
        assert_eq!(title_from_prompt("用 UTF-8 编码写一个 hello.txt 文件，内容为 hello"), "用 UTF-8 编码写一个 hello.txt 文件");
        assert_eq!(title_from_prompt("帮我做一份 Q4 客户成功复盘 PPT"), "Q4 客户成功复盘 PPT");
        assert_eq!(title_from_prompt("用一句话回答 1+1 等于几，并把答案写入工作区 answer.md。"), "用一句话回答 1+1 等于几");
    }

    #[test]
    fn long_prompt_is_truncated_on_safe_boundary_with_ellipsis() {
        let t = title_from_prompt("帮我实现一个支持多租户隔离并且带审计日志和权限控制的用户管理后台系统以及可扩展插件机制与高可用部署架构设计和完善的监控告警体系");
        assert!(chars_len(&t) <= TASK_TITLE_MAX, "len={}: {}", chars_len(&t), t);
        assert!(t.ends_with('…'), "got: {}", t);
    }
}

#[cfg(test)]
mod workflow_classifier_tests {
    use super::*;

    #[test]
    fn parse_workflow_decision_accepts_json_and_fences_and_validates_ids() {
        let d = parse_workflow_decision(r#"{"workflow":"answer","confidence":0.91,"reason":"用户在找代码位置，属于答疑"}"#).unwrap();
        assert_eq!(d["workflow"], json!("answer"));
        let fenced = "```json\n{\"workflow\":\"review\",\"confidence\":0.8,\"reason\":\"巡检\"}\n```";
        assert_eq!(parse_workflow_decision(fenced).unwrap()["workflow"], json!("review"));
        assert!(parse_workflow_decision(r#"{"workflow":"auto","confidence":0.9,"reason":"x"}"#).is_none());
        assert!(parse_workflow_decision("我觉得应该用 answer").is_none());
    }

    #[test]
    fn project_default_only_applies_when_semantic_is_generic_or_unavailable() {
        let generic = resolve_auto_workflow(Ok(("standard", 0.55, "不确定")), "dev", "示例项目", "doc");
        assert_eq!(generic.workflow, "dev");
        assert_eq!(generic.source, "project-default");
        let unavailable = resolve_auto_workflow(Err("timeout"), "dev", "示例项目", "doc");
        assert_eq!(unavailable.workflow, "dev");
        assert_eq!(unavailable.source, "project-default");
    }

    #[test]
    fn keyword_fallback_is_last_resort_and_standard_survives_without_project_default() {
        let kw = resolve_auto_workflow(Err("timeout"), "", "", "doc");
        assert_eq!((kw.workflow.as_str(), kw.source), ("doc", "keyword-fallback"));
        let standard = resolve_auto_workflow(Ok(("standard", 0.4, "不确定")), "", "", "doc");
        assert_eq!((standard.workflow.as_str(), standard.source), ("standard", "semantic"));
    }
}
