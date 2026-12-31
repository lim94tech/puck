mod config;
mod db;
mod acp;
mod runtime;
mod cli_probe;
mod codex;
mod pi;
mod prompts;
mod projects;
mod resources;
mod browser_credentials;
mod routing;
mod pipeline;
mod verify;
mod workflows;
mod stage_engine;
mod deliverables;
mod diagnosis;
mod mcp_probe;
mod state;
mod titles;
mod storage;
mod holidays;
mod schedules;

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, Method, StatusCode, Uri},
    response::{sse::{Event, KeepAlive, Sse}, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use futures_util::stream::{self, Stream};
use base64::Engine as _;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;

use config::Config;
use db::*;
use prompts::EXECUTORS;
use resources::*;
use state::AppState;

#[derive(Debug)]
struct ApiError { status: u16, msg: String }
impl ApiError {
    fn bad(msg: impl Into<String>) -> Self { ApiError { status: 400, msg: msg.into() } }
    fn not_found(msg: impl Into<String>) -> Self { ApiError { status: 404, msg: msg.into() } }
}
impl From<String> for ApiError { fn from(s: String) -> Self { ApiError::bad(s) } }
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (StatusCode::from_u16(self.status).unwrap_or(StatusCode::BAD_REQUEST), Json(json!({"error": self.msg}))).into_response()
    }
}
type ApiResult = Result<Json<Value>, ApiError>;

fn active_gid(state: &AppState, query: &HashMap<String, String>) -> String {
    if let Some(g) = query.get("group") {
        if g != "active" {
            if let Some(row) = q1(&state.db.lock().unwrap(), "SELECT id FROM groups WHERE id=? OR slug=?", &[&g, &g]) {
                let id = get_value_str(&row, "id").to_string();
                if !id.is_empty() { return id; }
            }
        }
    }
    active_group_id(&state.db.lock().unwrap(), &state.cfg)
}

fn group_id(state: &AppState, query: &HashMap<String, String>) -> String {
    let g = active_gid(state, query);
    if g == "all" { active_group_id(&state.db.lock().unwrap(), &state.cfg) } else { g }
}

fn task_group_id(task: &Value) -> String {
    let g = get_value_str(task, "group_id");
    if g.is_empty() { "default".to_string() } else { g.to_string() }
}

fn task_visible(state: &AppState, id_or_code: &str, gid: &str) -> bool {
    let conn = state.db.lock().unwrap();
    get_task(&conn, id_or_code).map(|t| task_group_id(&t) == gid).unwrap_or(false)
}

fn verify_task_guard(state: &AppState, id: &str, qp: &HashMap<String, String>) -> Result<(), ApiError> {
    let gid = active_gid(state, qp);
    if task_visible(state, id, &gid) { Ok(()) } else { Err(ApiError::not_found("任务不存在")) }
}

fn ensure_task_editable(task: &Value) -> Result<(), ApiError> {
    if get_value_str(task, "status") == "archived" {
        Err(ApiError::bad("任务已归档，仅保留过程记录与交付物，不可再继续执行或修改"))
    } else { Ok(()) }
}

/// Read endpoints (verify state/env logs/report) stay available for archived records, while
/// every write/side-effect endpoint must reject an archived task before doing any work.
fn verify_task_write_guard(state: &AppState, id: &str, qp: &HashMap<String, String>) -> Result<(), ApiError> {
    verify_task_guard(state, id, qp)?;
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, id).ok_or_else(|| ApiError::not_found("任务不存在"))?;
    ensure_task_editable(&task)
}

fn executors_json() -> Vec<Value> {
    EXECUTORS.iter().map(|e| {
        let (mcp_mode, skills_mode, models_mode) = match e.id {
            "dsh-acp" => ("native mcpServers (session/new+resume)", "DSH_AGENTS_HOME materialized skills", "ACP configOptions.model + session/set_config_option"),
            "opencode-acp" => ("OPENCODE_CONFIG_CONTENT mcp.servers", "instructions: generated skills index (opencode-skills.md)", "ACP configOptions.model + session/set_config_option"),
            "pi-rpc" => ("isolated --agent-dir mcp.json (built-in MCP, direct exposure)", "--no-skills + explicit --skill <skills root>", "pi RPC get_available_models + --provider/--model"),
            _ => ("per-run Codex profile mcp_servers (http/stdio)", "workspace .agents/skills native discovery", "codex debug models + --model/--effort"),
        };
        json!({"id": e.id, "label": e.label, "hint": e.hint,
            "platformMcp": true, "platformSkills": true, "modelCatalog": true, "modelApply": true,
            "capabilities": {"mcp": mcp_mode, "skills": skills_mode, "models": models_mode}})
    }).collect()
}

/// Short workflow-type label for task-list chips + the full (possibly customized) workflow name
/// from the task's creation-time snapshot. Purely derived from the task row, so every list
/// endpoint that returns `task_card` gets both fields.
fn task_workflow_labels(t: &Value) -> (String, String) {
    let id = { let w = get_value_str(t, "workflow"); if w.is_empty() { "standard".to_string() } else { w.to_string() } };
    let short = match id.as_str() {
        "standard" => "标准交付", "dev" => "开发", "review" => "评审 / 巡检", "doc" => "文档 / 方案 / 操作", "answer" => "快速问答", "diagnose" => "定位 / 排查", "ops_write" => "运维操作", "auto" => "自动识别", _ => "",
    };
    let snapshot_name = t.get("workflow_config").and_then(|v| v.as_str())
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|c| c.get("name").and_then(|v| v.as_str()).map(|x| x.trim().to_string()))
        .unwrap_or_default();
    let full = if snapshot_name.is_empty() { if short.is_empty() { id.clone() } else { short.to_string() } } else { snapshot_name };
    let label = if short.is_empty() { full.clone() } else { short.to_string() };
    (label, full)
}

/// Lightweight execution metadata for an in-flight run (no prompt / full tool dumps).
fn run_light_meta(meta: &Value) -> Value {
    json!({
        "executor": meta.get("executor").cloned().unwrap_or(Value::Null),
        "model": meta.get("model").cloned().unwrap_or(Value::Null),
        "reasoning": meta.get("reasoning").cloned().unwrap_or(Value::Null),
        "mcpServers": meta.get("mcpServers").cloned().unwrap_or(Value::Null),
        "skills": meta.get("skills").cloned().unwrap_or(Value::Null),
        "toolCalls": meta.get("toolCalls").cloned().unwrap_or(Value::Null),
        "thoughtChars": meta.get("thoughtChars").cloned().unwrap_or(Value::Null),
        "tokens": meta.get("tokens").cloned().unwrap_or(Value::Null),
        "metaCaptured": meta.get("mcpServers").is_some() || meta.get("skills").is_some() || meta.get("reasoning").is_some(),
    })
}

/// Current in-flight agent run for a task (role / CLI / model / thinking effort / MCP / skills),
/// enough for the 「执行中」 page and task cards to show who is executing and open the trace.
fn active_run_json(conn: &rusqlite::Connection, tid: &str) -> Value {
    let Some(r) = q1(conn, "SELECT id, role, status, started_at, ended_at, input_kind, external_session_id, context_used, context_window, context_pct, stop_reason, error, executor, model, meta FROM runs WHERE task_id=? AND status='running' ORDER BY started_at DESC, rowid DESC LIMIT 1", &[&tid]) else { return Value::Null; };
    let meta = r.get("meta").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(json!({}));
    let light = run_light_meta(&meta);
    let row_exec = get_value_str(&r, "executor");
    let row_model = get_value_str(&r, "model");
    let executor = if row_exec.is_empty() { light.get("executor").and_then(|v| v.as_str()).unwrap_or("").to_string() } else { row_exec.to_string() };
    let model = if row_model.is_empty() { light.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string() } else { row_model.to_string() };
    json!({
        "id": get_value_str(&r, "id"), "task_id": tid,
        "role": get_value_str(&r, "role"), "status": get_value_str(&r, "status"),
        "executor": executor, "model": model,
        "started_at": r.get("started_at").cloned().unwrap_or(Value::Null),
        "ended_at": r.get("ended_at").cloned().unwrap_or(Value::Null),
        "input_kind": get_value_str(&r, "input_kind"),
        "external_session_id": r.get("external_session_id").cloned().unwrap_or(Value::Null),
        "context_used": r.get("context_used").cloned().unwrap_or(Value::Null),
        "context_window": r.get("context_window").cloned().unwrap_or(Value::Null),
        "context_pct": r.get("context_pct").cloned().unwrap_or(Value::Null),
        "stop_reason": get_value_str(&r, "stop_reason"), "error": get_value_str(&r, "error"),
        "meta": light,
    })
}

fn task_card(conn: &rusqlite::Connection, t: &Value) -> Value {
    let mut t = t.clone();
    let tid = task_id(&t);
    let deliverables = q1(conn, "SELECT COUNT(*) AS n FROM artifacts WHERE task_id=? AND category='deliverable'", &[&tid]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    let verifications = q1(conn, "SELECT COUNT(*) AS n FROM artifacts WHERE task_id=? AND category='verification'", &[&tid]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    let active_run = active_run_json(conn, &tid);
    let label = routing::status_label(&get_value_str(&t, "status")).to_string();
    let wf_source = get_value_str(&t, "workflow_source").to_string();
    let wf_reason = get_value_str(&t, "workflow_reason").to_string();
    let wf_conf = t.get("workflow_confidence").cloned().unwrap_or(json!(0));
    let (mut wf_label, mut wf_name) = task_workflow_labels(&t);
    if wf_source == "auto" {
        wf_label = "自动识别中".into();
        wf_name = "自动识别中（主 Agent 语义分析）".into();
    }
    let proj_snap = crate::projects::snapshot_of_task(&t);
    let project_name = if proj_snap.is_object() { proj_snap.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string() } else { String::new() };
    let project_id_val = t.get("project_id").cloned().unwrap_or(Value::Null);
    let e2e_deploy_val = t.get("e2e_deploy").and_then(|v| v.as_str()).and_then(|x| serde_json::from_str::<Value>(x).ok()).unwrap_or(Value::Null);
    let project_source = get_value_str(&t, "project_source").to_string();
    let e2e_mode = { let m = get_value_str(&t, "e2e_mode").to_string(); if m.is_empty() { "local".to_string() } else { m } };
    let title_source = get_value_str(&t, "title_source").to_string();
    let title_updated_at = t.get("title_updated_at").cloned().unwrap_or(Value::Null);
    let title_note = get_value_str(&t, "title_note").to_string();
    let archived_at = t.get("archived_at").cloned().unwrap_or(Value::Null);
    let archived_from_status = get_value_str(&t, "archived_from_status").to_string();
    let workspace_compacted_at = t.get("workspace_compacted_at").cloned().unwrap_or(Value::Null);
    let workspace_freed_bytes = t.get("workspace_freed_bytes").cloned().unwrap_or(json!(0));
    let workspace_compact_skip_reason = get_value_str(&t, "workspace_compact_skip_reason").to_string();
    let schedule_id = get_value_str(&t, "schedule_id").to_string();
    let schedule_name = if schedule_id.is_empty() { String::new() } else {
        q1(conn, "SELECT name FROM schedules WHERE id=?", &[&schedule_id]).map(|r| get_value_str(&r, "name").to_string()).unwrap_or_default()
    };
    if let Some(o) = t.as_object_mut() {
        o.insert("statusLabel".into(), json!(label));
        o.insert("projectId".into(), project_id_val);
        o.insert("e2eDeploy".into(), e2e_deploy_val);
        o.insert("projectName".into(), json!(project_name));
        o.insert("projectSource".into(), json!(project_source));
        o.insert("e2eMode".into(), json!(e2e_mode));
        o.insert("workflowLabel".into(), json!(wf_label));
        o.insert("workflowName".into(), json!(wf_name));
        o.insert("workflowSource".into(), json!(wf_source));
        o.insert("workflowReason".into(), json!(wf_reason));
        o.insert("workflowConfidence".into(), wf_conf);
        o.insert("titleSource".into(), json!(title_source));
        o.insert("titleUpdatedAt".into(), title_updated_at);
        o.insert("titleNote".into(), json!(title_note));
        o.insert("archivedAt".into(), archived_at);
        o.insert("archivedFromStatus".into(), json!(archived_from_status));
        o.insert("workspaceCompactedAt".into(), workspace_compacted_at);
        o.insert("workspaceFreedBytes".into(), workspace_freed_bytes);
        o.insert("workspaceCompactSkipReason".into(), json!(workspace_compact_skip_reason));
        o.insert("scheduleId".into(), json!(schedule_id));
        o.insert("scheduleName".into(), json!(schedule_name));
        o.insert("deliverables".into(), json!(deliverables)); o.insert("verifications".into(), json!(verifications));
        o.insert("activeRun".into(), active_run);
    }
    t
}

fn todo_question_kind_label(kind: &str) -> &'static str {
    match kind { "deploy_gate" => "部署确认", "requirement_gate" => "需求确认", "gate" => "方案确认", "question" => "需要你回答", "escalation" => "升级确认", "blocked" => "环境阻塞", "fix_decision" => "是否跟进修复", _ => "需要你确认" }
}

/// Aggregate tasks that need a human: awaiting signoff, needs_input (with the actual open
/// questions + options), failed tasks, and anything with an open decision request.
fn build_todos(conn: &rusqlite::Connection, gid: &str) -> Value {
    let rows = q(conn, "SELECT * FROM tasks WHERE group_id=? AND COALESCE(schedule_id,'')='' AND status!='archived' AND (status IN ('needs_input','awaiting_signoff','failed') OR (status NOT IN ('cancelled','done') AND EXISTS (SELECT 1 FROM decision_requests d WHERE d.task_id=tasks.id AND d.status='open'))) ORDER BY CASE status WHEN 'needs_input' THEN 0 WHEN 'failed' THEN 1 ELSE 2 END, updated_at DESC", &[&gid]);
    let mut todos: Vec<Value> = vec![];
    let (mut n_input, mut n_signoff, mut n_failed) = (0i64, 0i64, 0i64);
    for t in rows {
        let card = task_card(conn, &t);
        let tid = task_id(&t);
        let status = get_value_str(&t, "status").to_string();
        let kind = if status == "awaiting_signoff" { "signoff" } else if status == "failed" { "failed" } else { "input" };
        match kind { "signoff" => n_signoff += 1, "failed" => n_failed += 1, _ => n_input += 1 }
        let d_rows = q(conn, "SELECT d.*, s.title AS stage_title, s.mode AS stage_mode FROM decision_requests d LEFT JOIN task_stages s ON s.id=d.stage_id WHERE d.task_id=? AND d.status='open' ORDER BY d.created_at ASC", &[&tid]);
        let mut questions: Vec<Value> = vec![];
        for d in &d_rows {
            let qkind = get_value_str(d, "kind").to_string();
            let options: Value = d.get("options").and_then(|v| v.as_str()).and_then(|x| serde_json::from_str::<Value>(x).ok()).unwrap_or(json!([]));
            questions.push(json!({
                "id": get_value_str(d, "id"), "kind": qkind, "kindLabel": todo_question_kind_label(&qkind),
                "question": get_value_str(d, "question"), "options": options,
                "stageId": d.get("stage_id").cloned().unwrap_or(Value::Null), "stageTitle": get_value_str(d, "stage_title"),
                "stageMode": get_value_str(d, "stage_mode"), "createdAt": d.get("created_at").cloned().unwrap_or(Value::Null)
            }));
        }
        let blocked = q1(conn, "SELECT * FROM task_stages WHERE task_id=? AND status='blocked' ORDER BY seq DESC LIMIT 1", &[&tid]);
        let stage_title = blocked.as_ref().map(|x| get_value_str(x, "title").to_string()).unwrap_or_default();
        let stage_mode = blocked.as_ref().map(|x| get_value_str(x, "mode").to_string()).unwrap_or_default();
        let summary = { let ts = get_value_str(&t, "test_summary"); let bs = get_value_str(&t, "builder_summary"); let raw = if !ts.trim().is_empty() { ts } else { bs }; raw.chars().take(1400).collect::<String>() };
        let error = get_value_str(&t, "error").to_string();
        let headline = match kind {
            "signoff" => "交付物已生成，请你验收并签收".to_string(),
            "failed" => if error.trim().is_empty() { "任务执行失败，等待你重试或处理".to_string() } else { format!("任务执行失败：{}", error.chars().take(120).collect::<String>()) },
            _ => if let Some(first) = questions.first() {
                let qk = first.get("kindLabel").and_then(|v| v.as_str()).unwrap_or("需要你确认");
                let qq = first.get("question").and_then(|v| v.as_str()).unwrap_or("");
                format!("{}：{}", qk, qq.chars().take(140).collect::<String>())
            } else if !stage_title.is_empty() { format!("「{}」正在等你处理", stage_title) } else { "任务正在等你回复".to_string() },
        };
        let deliverables: Vec<Value> = q(conn, "SELECT type, label, title, url, status FROM task_deliverables WHERE task_id=? AND status='verified' ORDER BY stage_seq ASC, created_at ASC LIMIT 8", &[&tid]).iter().map(|d| json!({"type": d.get("type").cloned().unwrap_or(Value::Null), "label": d.get("label").cloned().unwrap_or(Value::Null), "title": d.get("title").cloned().unwrap_or(Value::Null), "url": d.get("url").cloned().unwrap_or(Value::Null), "status": d.get("status").cloned().unwrap_or(Value::Null)})).collect();
        let mut o = card.as_object().cloned().unwrap_or_default();
        o.insert("todoKind".into(), json!(kind));
        o.insert("todoKindLabel".into(), json!(match kind { "signoff" => "待签收", "failed" => "待处理", _ => "待你确认" }));
        o.insert("todoHeadline".into(), json!(headline));
        o.insert("todoSummary".into(), json!(summary));
        o.insert("todoError".into(), json!(error));
        o.insert("todoQuestions".into(), json!(questions));
        o.insert("todoDeliverables".into(), json!(deliverables));
        o.insert("todoStageTitle".into(), json!(stage_title));
        o.insert("todoStageMode".into(), json!(stage_mode));
        todos.push(Value::Object(o));
    }
    json!({"todos": todos, "counts": {"total": todos.len(), "input": n_input, "signoff": n_signoff, "failed": n_failed}, "groupId": gid})
}

async fn api_todos(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    Json(build_todos(&conn, &gid))
}

fn health_payload(state: &AppState, conn: &rusqlite::Connection) -> Value {
    let ag = active_group_id(conn, &state.cfg);
    let main = active_main_session(conn, Some(&ag));
    let ag_name = q1(conn, "SELECT name FROM groups WHERE id=?", &[&ag]).map(|g| get_value_str(&g, "name").to_string()).unwrap_or_default();
    // Real per-group role executor/model configuration — the UI must show this, never a hardcoded "DSH ACP".
    let role_rows = q(conn, "SELECT role, executor, model, reasoning FROM role_configs WHERE group_id=?", &[&ag]);
    let mut role_executors: Vec<Value> = vec![];
    for role in ["main", "builder", "reviewer", "tester"] {
        let row = role_rows.iter().find(|r| get_value_str(r, "role") == role);
        let ex = row.map(|r| get_value_str(r, "executor").to_string()).filter(|x| !x.is_empty()).unwrap_or_else(|| "dsh-acp".to_string());
        let model = row.map(|r| get_value_str(r, "model").to_string()).unwrap_or_default();
        let reasoning = row.map(|r| get_value_str(r, "reasoning").to_string()).unwrap_or_default();
        role_executors.push(json!({"role": role, "executor": ex, "model": model, "reasoning": reasoning}));
    }
    let running: Vec<String> = q(conn, "SELECT code FROM tasks WHERE status IN ('building','reviewing','testing')", &[]).iter().map(|r| get_value_str(r, "code").to_string()).collect();
    let cfg = &state.cfg;
    json!({
        "ok": true, "time": now_ms(), "version": env!("CARGO_PKG_VERSION"), "product": "Puck",
        "runtime": runtimes_payload(conn, cfg),
        "activeGroup": {"id": ag, "name": ag_name},
        "roleExecutors": role_executors,
        "owner": {"name": cfg.owner_name, "username": cfg.owner_username},
        "acp": {"executor": "dsh-acp", "command": cfg.dsh_bin, "args": cfg.dsh_args, "model": if cfg.dsh_model.is_empty() { "DSH default".to_string() } else { cfg.dsh_model.clone() }, "profile": "acp"},
        "mainSession": main.map(|m| json!({"id": m.get("id"), "contextPct": m.get("context_pct"), "contextUsed": m.get("context_used"), "contextWindow": m.get("context_window")})),
        "runningTasks": running,
        "executors": executors_json(),
        "publicBaseUrl": cfg.public_base_url,
        "workspaceRoot": cfg.workspace_root.to_string_lossy(),
    })
}

fn groups_json(conn: &rusqlite::Connection) -> Value {
    let mut gs = list_groups(conn);
    // active marker is derived client-side from activeGroupId; ensure group has basic fields
    let _ = &mut gs;
    Value::Array(gs)
}


/// Human-readable label for a run's model value. `dsh-default` is the legacy placeholder
/// written before real DSH model names were recorded (old transcripts were removed by
/// workspace cleanup, so those runs cannot be backfilled; the pricing table skips this
/// placeholder and falls back to the executor `*` row).
fn usage_model_label(m: &str) -> String {
    match m.trim() {
        "" => "未指定模型".to_string(),
        "dsh-default" => "DSH 默认模型（历史未记录）".to_string(),
        other => other.to_string(),
    }
}

fn sum_usage(runs: &[Value]) -> Value {
    let mut input = 0i64; let mut output = 0i64; let mut cached = 0i64; let mut thought = 0i64; let mut total = 0i64; let mut cost = 0.0f64; let mut cost_cny = 0.0f64;
    for r in runs {
        input += r.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        output += r.get("output_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        cached += r.get("cached_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        thought += r.get("thought_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        total += r.get("total_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
        cost += r.get("cost_usd").and_then(|v| v.as_f64()).unwrap_or(0.0);
        cost_cny += r.get("cost_cny").and_then(|v| v.as_f64()).unwrap_or(0.0);
    }
    json!({"inputTokens": input, "outputTokens": output, "cachedTokens": cached, "thoughtTokens": thought, "totalTokens": total,
        "costUsd": (cost * 1_000_000.0).round() / 1_000_000.0, "costCny": (cost_cny * 1_000_000.0).round() / 1_000_000.0, "runs": runs.len()})
}

fn usage_overview(runs: &[Value]) -> Value {
    use std::collections::HashMap;
    let total = sum_usage(runs);
    let mut by_role: Vec<Value> = vec![];
    for role in ["builder", "reviewer", "tester"] {
        let rr: Vec<Value> = runs.iter().filter(|r| get_value_str(r, "role") == role).cloned().collect();
        let mut u = sum_usage(&rr); if let Some(o) = u.as_object_mut() { o.insert("role".into(), json!(role)); }
        by_role.push(u);
    }
    let mut groups: HashMap<String, Vec<Value>> = HashMap::new();
    for r in runs { let k = get_value_str(r, "task_id").to_string(); groups.entry(k).or_default().push(r.clone()); }
    let mut by_task: Vec<Value> = groups.into_iter().map(|(tid, rr)| {
        let mut u = sum_usage(&rr);
        if let Some(o) = u.as_object_mut() {
            o.insert("task_id".into(), json!(tid));
            o.insert("code".into(), json!(get_value_str(&rr[0], "task_code")));
            o.insert("title".into(), json!(get_value_str(&rr[0], "task_title")));
            o.insert("status".into(), json!(get_value_str(&rr[0], "task_status")));
        }
        u
    }).collect();
    by_task.sort_by(|a, b| b.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0).cmp(&a.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0)));
    by_task.truncate(8);
    // by model (same convention as /api/usage: empty -> "未指定模型", sorted by tokens)
    let mut by_model: Vec<Value> = grouped_usage(runs, |r| { let m = get_value_str(r, "model").trim().to_string(); if m.is_empty() { "__none__".into() } else { m } }).into_iter().map(|(k, mut u)| {
        if let Some(o) = u.as_object_mut() {
            let none = k == "__none__";
            o.insert("model".into(), json!(if none { "" } else { k.as_str() }));
            o.insert("label".into(), json!(if none { "未指定模型".to_string() } else { usage_model_label(&k) }));
        }
        u
    }).collect();
    by_model.sort_by(|a, b| b.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0).cmp(&a.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0)));
    let mut out = total; if let Some(o) = out.as_object_mut() { o.insert("byRole".into(), json!(by_role)); o.insert("byTask".into(), json!(by_task)); o.insert("byModel".into(), json!(by_model)); }
    out
}

// ---------------------------------------------------------------------------
// Workspace storage usage (read-only): sizes + archived-reclaim status.
// ---------------------------------------------------------------------------
async fn api_storage_usage(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let scope = qp.get("group").map(|g| g.trim().to_string()).filter(|g| !g.is_empty() && g != "all");
    let gid: Option<String> = scope.map(|want| {
        let conn = state.db.lock().unwrap();
        if want == "active" { return active_group_id(&conn, &state.cfg); }
        q1(&conn, "SELECT id FROM groups WHERE id=? OR slug=?", &[&want, &want]).map(|g| get_value_str(&g, "id").to_string()).unwrap_or(want)
    });
    Json(crate::storage::workspace_usage(&state.db, &state.cfg.workspace_root, gid.as_deref()))
}

// ---------------------------------------------------------------------------
// Health / overview / tasks
// ---------------------------------------------------------------------------
async fn api_health(State(state): State<Arc<AppState>>) -> Json<Value> { let conn = state.db.lock().unwrap(); Json(health_payload(&state, &conn)) }

async fn api_overview(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    // Scheduled executions are execution records under 定时任务, never task cards: exclude
    // them from dashboard counts/lists/activity and other task-facing views.
    let rows: Vec<Value> = if gid == "all" { q(&conn, "SELECT * FROM tasks WHERE COALESCE(schedule_id,'')='' ORDER BY CASE status WHEN 'building' THEN 1 WHEN 'reviewing' THEN 2 WHEN 'testing' THEN 3 WHEN 'queued' THEN 4 WHEN 'needs_input' THEN 5 WHEN 'awaiting_signoff' THEN 6 WHEN 'failed' THEN 7 WHEN 'done' THEN 8 WHEN 'archived' THEN 9 ELSE 10 END, updated_at DESC", &[]) } else { q(&conn, "SELECT * FROM tasks WHERE group_id=? AND COALESCE(schedule_id,'')='' ORDER BY CASE status WHEN 'building' THEN 1 WHEN 'reviewing' THEN 2 WHEN 'testing' THEN 3 WHEN 'queued' THEN 4 WHEN 'needs_input' THEN 5 WHEN 'awaiting_signoff' THEN 6 WHEN 'failed' THEN 7 WHEN 'done' THEN 8 WHEN 'archived' THEN 9 ELSE 10 END, updated_at DESC", &[&gid]) };
    let mut counts = json!({"total": 0, "active": 0, "awaiting_signoff": 0, "done": 0, "failed": 0, "needs_input": 0, "todo": 0, "archived": 0});
    for t in &rows {
        let st = get_value_str(t, "status");
        counts["total"] = json!(counts["total"].as_i64().unwrap_or(0) + 1);
        if ["building", "reviewing", "testing", "queued"].contains(&st) { counts["active"] = json!(counts["active"].as_i64().unwrap_or(0) + 1); }
        if st == "awaiting_signoff" { counts["awaiting_signoff"] = json!(counts["awaiting_signoff"].as_i64().unwrap_or(0) + 1); }
        if st == "done" { counts["done"] = json!(counts["done"].as_i64().unwrap_or(0) + 1); }
        if st == "failed" { counts["failed"] = json!(counts["failed"].as_i64().unwrap_or(0) + 1); }
        if st == "needs_input" { counts["needs_input"] = json!(counts["needs_input"].as_i64().unwrap_or(0) + 1); }
        if st == "archived" { counts["archived"] = json!(counts["archived"].as_i64().unwrap_or(0) + 1); }
        if ["needs_input", "awaiting_signoff", "failed"].contains(&st) { counts["todo"] = json!(counts["todo"].as_i64().unwrap_or(0) + 1); }
    }
    let tasks: Vec<Value> = rows.iter().take(8).map(|t| task_card(&conn, t)).collect();
    let activity = if gid == "all" {
        q(&conn, "SELECT e.*, t.code AS task_code, t.title AS task_title FROM events e LEFT JOIN tasks t ON t.id=e.task_id WHERE t.id IS NULL OR COALESCE(t.schedule_id,'')='' ORDER BY e.id DESC LIMIT 14", &[])
    } else {
        q(&conn, "SELECT e.*, t.code AS task_code, t.title AS task_title FROM events e JOIN tasks t ON t.id=e.task_id WHERE t.group_id=? AND COALESCE(t.schedule_id,'')='' ORDER BY e.id DESC LIMIT 14", &[&gid])
    };
    let sessions = q(&conn, "SELECT s.* FROM sessions s LEFT JOIN tasks t ON t.id=s.task_id WHERE (t.group_id=? OR (s.kind='main' AND (s.group_id=? OR (s.group_id IS NULL AND ?='default')))) AND (s.kind='main' OR COALESCE(t.schedule_id,'')='') ORDER BY s.created_at DESC", &[&gid, &gid, &gid]);
    let handoffs = q(&conn, "SELECT h.* FROM handoffs h LEFT JOIN tasks t ON t.id=h.task_id WHERE COALESCE(h.group_id, t.group_id, 'default')=? AND (t.id IS NULL OR COALESCE(t.schedule_id,'')='') ORDER BY h.created_at DESC LIMIT 8", &[&gid]);
    let total_runs = if gid == "all" { q1(&conn, "SELECT COUNT(*) AS n FROM runs", &[]) } else { q1(&conn, "SELECT COUNT(*) AS n FROM runs r JOIN tasks t ON t.id=r.task_id WHERE t.group_id=?", &[&gid]) }.and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    let run_rows: Vec<Value> = if gid == "all" { q(&conn, "SELECT r.*, t.code AS task_code, t.title AS task_title, t.status AS task_status FROM runs r JOIN tasks t ON t.id=r.task_id ORDER BY r.started_at DESC", &[]) } else { q(&conn, "SELECT r.*, t.code AS task_code, t.title AS task_title, t.status AS task_status FROM runs r JOIN tasks t ON t.id=r.task_id WHERE t.group_id=? ORDER BY r.started_at DESC", &[&gid]) };
    let usage = usage_overview(&run_rows);
    let agent_count = sessions.iter().filter(|s| get_value_str(s, "kind") == "agent").count();
    let active_agent = sessions.iter().filter(|s| get_value_str(s, "kind") == "agent" && get_value_str(s, "status") == "active").count();
    let mut out = health_payload(&state, &conn);
    if let Some(o) = out.as_object_mut() {
        o.insert("counts".into(), counts); o.insert("tasks".into(), json!(tasks));
        o.insert("activity".into(), json!(activity));
        o.insert("stats".into(), json!({"sessions": sessions.len(), "agentSessions": agent_count, "activeAgentSessions": active_agent, "handoffs": handoffs.len(), "runs": total_runs}));
        o.insert("groups".into(), groups_json(&conn)); o.insert("activeGroup".into(), active_group(&conn, &state.cfg).unwrap_or(Value::Null)); o.insert("activeGroupId".into(), json!(active_group_id(&conn, &state.cfg)));
        o.insert("settings".into(), json!(get_settings(&conn, &state.cfg)));
        o.insert("usage".into(), usage);
    }
    Json(out)
}


// ---------------------------------------------------------------------------
// Token usage analytics (separate 统计 menu): filters by time range / role / executor / creator / task
// ---------------------------------------------------------------------------
fn shanghai_date(ms: i64) -> String {
    // Asia/Shanghai = UTC+8, no DST. Civil date from days since epoch.
    let days = (ms / 1000 + 8 * 3600).div_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn grouped_usage(runs: &[Value], key_fn: impl Fn(&Value) -> String) -> Vec<(String, Value)> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for r in runs { map.entry(key_fn(r)).or_default().push(r.clone()); }
    map.into_iter().map(|(k, rr)| { let mut u = sum_usage(&rr); if let Some(o) = u.as_object_mut() { o.insert("key".into(), json!(k.clone())); } (k, u) }).collect()
}


// ---------------------------------------------------------------------------
// Runtime (execution plane) registry — platform/runtime separation
// ---------------------------------------------------------------------------
fn runtimes_payload(conn: &rusqlite::Connection, cfg: &Config) -> Value {
    let rows = q(conn, "SELECT * FROM runtimes ORDER BY updated_at DESC", &[]);
    let now = now_ms();
    let list: Vec<Value> = rows.into_iter().map(|r| {
        let hb = r.get("last_heartbeat_at").and_then(|v| v.as_i64()).unwrap_or(0);
        let mut o = r.as_object().cloned().unwrap_or_default();
        o.insert("online".into(), json!(now - hb < 35_000));
        o.insert("lastHeartbeatAgoSec".into(), json!(((now - hb).max(0)) / 1000));
        let ex: Vec<String> = r.get("executors").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
        o.insert("executors".into(), json!(ex));
        // Runtime-host CLI availability/version snapshot. Legacy rows (cli_info NULL) and
        // malformed JSON degrade gracefully to `clis: []` / `cliCheckedAt: null`.
        let clis: Vec<Value> = r.get("cli_info").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_array().cloned()).unwrap_or_default();
        let cli_checked_at: Option<i64> = clis.iter().filter_map(|c| c.get("checkedAt").and_then(|v| v.as_i64())).max();
        // Expose only the parsed `clis` array (not the raw DB JSON column string).
        o.remove("cli_info");
        o.insert("clis".into(), Value::Array(clis));
        o.insert("cliCheckedAt".into(), json!(cli_checked_at));
        Value::Object(o)
    }).collect();
    let url = cfg.runtime_url.trim().to_string();
    let mode = if url.is_empty() || url == "local" || url == "embedded" { "embedded" } else { "remote" };
    json!({"url": url, "mode": mode, "online": list.iter().any(|r| r.get("online").and_then(|v| v.as_bool()).unwrap_or(false)), "runtimes": list})
}



// ---------------------------------------------------------------------------
// Platform feedback inbox + platform self-iteration (convert feedback → task)
//
// Feedback is platform-level, not a workspace task. `feedback.group_id` is only the
// workspace it was reported from; the platform board is shared across workspaces and
// conversion targets an explicit/configured platform workspace + project.
// ---------------------------------------------------------------------------
fn feedback_row(r: &Value) -> Value {
    json!({"id": get_value_str(r,"id"), "group_id": get_value_str(r,"group_id"), "origin_group_id": get_value_str(r,"group_id"), "title": get_value_str(r,"title"), "detail": get_value_str(r,"detail"),
        "category": get_value_str(r,"category"), "page": get_value_str(r,"page"), "status": get_value_str(r,"status"),
        "votes": r.get("votes").and_then(|v| v.as_i64()).unwrap_or(1), "task_code": get_value_str(r,"task_code"), "task_id": get_value_str(r,"task_id"),
        "task_group_id": get_value_str(r,"task_group_id"), "reporter_id": get_value_str(r,"reporter_id"), "reporter_name": get_value_str(r,"reporter_name"),
        "created_at": r.get("created_at").cloned().unwrap_or(Value::Null), "updated_at": r.get("updated_at").cloned().unwrap_or(Value::Null), "resolved_at": r.get("resolved_at").cloned().unwrap_or(Value::Null)})
}

/// Attach workspace display names to a feedback row: origin (where reported) and target
/// (where its iteration task lives, once converted).
fn feedback_view(conn: &rusqlite::Connection, r: &Value) -> Value {
    let mut v = feedback_row(r);
    let og = get_value_str(r, "group_id");
    if !og.is_empty() {
        if let Some(g) = q1(conn, "SELECT name FROM groups WHERE id=?", &[&og]) { v["origin_group_name"] = json!(get_value_str(&g, "name")); }
    }
    let tg = get_value_str(r, "task_group_id");
    if !tg.is_empty() {
        if let Some(g) = q1(conn, "SELECT name FROM groups WHERE id=?", &[&tg]) { v["task_group_name"] = json!(get_value_str(&g, "name")); }
    }
    v
}

fn feedback_by_id(conn: &rusqlite::Connection, id: &str) -> Value {
    q1(conn, "SELECT * FROM feedback WHERE id=?", &[&id]).map(|r| feedback_view(conn, &r)).unwrap_or(Value::Null)
}

/// Platform feedback board: a shared inbox across workspaces. `?group=<gid>` remains an
/// explicit legacy filter on the origin workspace; the workbench no longer sends it.
async fn api_feedback(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let scope = qp.get("group").map(|g| g.trim().to_string()).filter(|g| !g.is_empty() && g != "all");
    let conn = state.db.lock().unwrap();
    let filter_gid: Option<String> = scope.map(|want| {
        if want == "active" { return active_group_id(&conn, &state.cfg); }
        q1(&conn, "SELECT id FROM groups WHERE id=? OR slug=?", &[&want, &want]).map(|g| get_value_str(&g, "id").to_string()).unwrap_or(want)
    });
    let order = "ORDER BY CASE status WHEN 'open' THEN 0 WHEN 'planned' THEN 1 WHEN 'in_progress' THEN 2 ELSE 3 END, created_at DESC";
    let rows = if let Some(gid) = &filter_gid {
        q(&conn, &format!("SELECT * FROM feedback WHERE COALESCE(group_id,'default')=? {}", order), &[gid])
    } else {
        q(&conn, &format!("SELECT * FROM feedback {}", order), &[])
    };
    let counts = if let Some(gid) = &filter_gid {
        q(&conn, "SELECT status, COUNT(*) AS n FROM feedback WHERE COALESCE(group_id,'default')=? GROUP BY status", &[gid])
    } else {
        q(&conn, "SELECT status, COUNT(*) AS n FROM feedback GROUP BY status", &[])
    };
    let items: Vec<Value> = rows.iter().map(|r| feedback_view(&conn, r)).collect();
    Json(json!({"items": items, "counts": counts, "scope": if filter_gid.is_some() { "origin" } else { "platform" }, "groupId": filter_gid.unwrap_or_else(|| "all".into())}))
}

async fn api_feedback_create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let gid = { let conn = state.db.lock().unwrap(); active_group_id(&conn, &state.cfg) };
    let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let title = body.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if detail.is_empty() && title.is_empty() { return Err(ApiError::bad("请写一下吐槽/建议内容")); }
    let title = if title.is_empty() { detail.lines().next().unwrap_or("未命名反馈").chars().take(60).collect::<String>() } else { title.chars().take(80).collect::<String>() };
    let category = match body.get("category").and_then(|v| v.as_str()).unwrap_or("idea") { "bug" | "idea" | "ux" | "other" => body.get("category").and_then(|v| v.as_str()).unwrap_or("idea").to_string(), _ => "idea".into() };
    let mut page = body.get("page").and_then(|v| v.as_str()).unwrap_or("").chars().take(120).collect::<String>();
    // Collapse the old `#` + `#/feedback` double-hash bug that produced `##/feedback`.
    while page.starts_with("##") { page.remove(0); }
    let id = new_id("fb"); let ts = now_ms();
    { let conn = state.db.lock().unwrap();
      conn.execute("INSERT INTO feedback(id, group_id, title, detail, category, page, status, votes, reporter_id, reporter_name, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, gid, title, detail, category, page, "open", 1, state.cfg.owner_username, state.cfg.owner_name, ts, ts]).map_err(|e| ApiError::from(e.to_string()))?; }
    let conn = state.db.lock().unwrap();
    let item = feedback_by_id(&conn, &id);
    Ok(Json(json!({"item": item})))
}

async fn api_feedback_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(body): Json<Value>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let cur = q1(&conn, "SELECT * FROM feedback WHERE id=?", &[&id]).ok_or_else(|| ApiError::not_found("反馈不存在"))?;
    let pick = |k: &str| body.get(k).and_then(|v| v.as_str()).map(|x| x.to_string()).unwrap_or_else(|| get_value_str(&cur, k).to_string());
    let title = pick("title").chars().take(80).collect::<String>();
    let detail = pick("detail");
    let category = pick("category").chars().take(20).collect::<String>();
    let page = pick("page").chars().take(120).collect::<String>();
    let status = match pick("status").as_str() { "open" | "planned" | "in_progress" | "done" | "wontfix" => pick("status"), _ => get_value_str(&cur, "status").to_string() };
    let votes = body.get("votes").and_then(|v| v.as_i64()).unwrap_or_else(|| cur.get("votes").and_then(|v| v.as_i64()).unwrap_or(1));
    let ts = now_ms();
    let resolved = if status == "done" { Some(ts) } else { None::<i64> };
    let _ = conn.execute("UPDATE feedback SET title=?, detail=?, category=?, page=?, status=?, votes=?, updated_at=?, resolved_at=COALESCE(?, resolved_at) WHERE id=?", rusqlite::params![title, detail, category, page, status, votes, ts, resolved, id]);
    let item = feedback_by_id(&conn, &id);
    Ok(Json(json!({"item": item})))
}

async fn api_feedback_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    let _ = conn.execute("DELETE FROM feedback WHERE id=?", &[&id]);
    Json(json!({"ok": true}))
}

/// Where a feedback → task conversion lands. `source` is only for diagnostics/tests.
#[derive(Debug, Clone, PartialEq)]
struct FeedbackTarget { group_id: String, group_name: String, project_id: String, project_name: String, source: String }

/// Resolve the fixed platform iteration target for a feedback task.
///
/// This is an implicit, platform-owned mapping: ordinary feedback users never pick a
/// workspace or project. It comes only from the platform settings (`feedbackTargetGroupId`
/// / `feedbackTargetProjectId`), and deliberately never falls back to the active workspace.
/// Missing configuration is an actionable error rather than a silent fallback.
fn resolve_feedback_target(conn: &rusqlite::Connection, cfg: &Config) -> Result<FeedbackTarget, String> {
    let st = get_settings(conn, cfg);
    let cfg_gid = st.get("feedbackTargetGroupId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let cfg_pid = st.get("feedbackTargetProjectId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if cfg_gid.is_empty() {
        return Err("还没有设置平台反馈的迭代目标，请联系平台管理员配置（设置 → 运行策略 → 平台反馈迭代）".into());
    }
    let g = q1(conn, "SELECT id, name FROM groups WHERE id=? OR slug=?", &[&cfg_gid, &cfg_gid]).ok_or_else(|| format!("平台反馈迭代目标工作空间不存在：{}", cfg_gid))?;
    let gid = get_value_str(&g, "id").to_string();
    let gname = get_value_str(&g, "name").to_string();
    let mut pname = String::new();
    if !cfg_pid.is_empty() {
        let p = q1(conn, "SELECT id, name FROM projects WHERE id=? AND group_id=?", &[&cfg_pid, &gid])
            .ok_or_else(|| format!("平台反馈迭代目标项目不属于目标工作空间：{}", cfg_pid))?;
        pname = get_value_str(&p, "name").to_string();
    }
    Ok(FeedbackTarget { group_id: gid, group_name: gname, project_id: cfg_pid, project_name: pname, source: "platform".into() })
}

/// Only accept a feedback target whose group exists and whose project belongs to that group.
fn validate_feedback_settings(conn: &rusqlite::Connection, cfg: &Config, patch: &Map<String, Value>) -> Result<(), String> {
    if !patch.contains_key("feedbackTargetGroupId") && !patch.contains_key("feedbackTargetProjectId") { return Ok(()); }
    let cur = get_settings(conn, cfg);
    let gid_raw = patch.get("feedbackTargetGroupId").and_then(|v| v.as_str()).map(|x| x.trim().to_string())
        .unwrap_or_else(|| cur.get("feedbackTargetGroupId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string());
    let pid = patch.get("feedbackTargetProjectId").and_then(|v| v.as_str()).map(|x| x.trim().to_string())
        .unwrap_or_else(|| cur.get("feedbackTargetProjectId").and_then(|v| v.as_str()).unwrap_or("").trim().to_string());
    let mut gid = String::new();
    if !gid_raw.is_empty() {
        let g = q1(conn, "SELECT id FROM groups WHERE id=? OR slug=?", &[&gid_raw, &gid_raw]).ok_or_else(|| format!("目标工作空间不存在：{}", gid_raw))?;
        gid = get_value_str(&g, "id").to_string();
    }
    if !pid.is_empty() {
        if gid.is_empty() { return Err("设置平台反馈目标项目前，请先选择目标工作空间".into()); }
        if q1(conn, "SELECT id FROM projects WHERE id=? AND group_id=?", &[&pid, &gid]).is_none() {
            return Err("目标项目不属于所选工作空间".into());
        }
    }
    Ok(())
}

async fn api_feedback_to_task(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult {
    // Serialize conversions: a double-click must not create two tasks. The lock is held
    // across the creation await; the second request then sees task_code and returns already.
    let _guard = state.feedback_lock.lock().await;

    let fb = { let conn = state.db.lock().unwrap(); q1(&conn, "SELECT * FROM feedback WHERE id=?", &[&id]).ok_or_else(|| ApiError::not_found("反馈不存在"))? };
    let existing_code = get_value_str(&fb, "task_code");
    if !existing_code.is_empty() {
        let conn = state.db.lock().unwrap();
        let fbtid = get_value_str(&fb, "task_id");
        let task = q1(&conn, "SELECT * FROM tasks WHERE id=? OR code=?", &[&fbtid, &existing_code]).unwrap_or(Value::Null);
        let tgid = { let g = get_value_str(&fb, "task_group_id"); if g.is_empty() { get_value_str(&task, "group_id") } else { g } };
        let tname = q1(&conn, "SELECT name FROM groups WHERE id=?", &[&tgid]).map(|g| get_value_str(&g, "name").to_string()).unwrap_or_default();
        let item = feedback_view(&conn, &fb);
        return Ok(Json(json!({"ok": true, "already": true, "task_code": existing_code, "task_id": fbtid,
            "item": item,
            "task": {"code": existing_code, "id": fbtid, "title": get_value_str(&task, "title"), "group_id": tgid, "group_name": tname},
            "workflow": "dev"})));
    }

    // Target is implicit/fixed by platform configuration. Any caller-supplied group/project
    // is ignored: ordinary feedback users must not choose the platform's internal target.
    let target = { let conn = state.db.lock().unwrap(); resolve_feedback_target(&conn, &state.cfg).map_err(ApiError::bad)? };
    let (origin_gid, origin_name) = {
        let conn = state.db.lock().unwrap();
        let og = get_value_str(&fb, "group_id");
        let on = q1(&conn, "SELECT name FROM groups WHERE id=?", &[&og]).map(|g| get_value_str(&g, "name").to_string()).unwrap_or_default();
        (og, on)
    };
    let title = get_value_str(&fb, "title");
    let detail = get_value_str(&fb, "detail");
    let category = get_value_str(&fb, "category");
    let page = get_value_str(&fb, "page");
    let prompt = format!("【平台反馈自迭代】用户反馈（{}）\n来源反馈：{}\n来源工作空间：{}\n标题：{}\n页面：{}\n详情：{}\n\n请按开发工作流处理：先出方案（PLAN.md）并审核，通过后实现修改；完成后交付可验证的结果并说明改了哪些文件、如何验证。",
        category, id, if origin_name.is_empty() { "未知" } else { &origin_name }, title, if page.is_empty() { "—" } else { &page }, if detail.is_empty() { "（无补充详情）" } else { &detail });
    let task_title = format!("迭代：{}", title.chars().take(40).collect::<String>());
    let pid = if target.project_id.is_empty() { None } else { Some(target.project_id.as_str()) };
    let task = routing::create_task_from_panel_in_group(&state, &prompt, Some(&task_title), true, None, Some("dev"), pid, Some(&target.group_id)).await.map_err(ApiError::from)?;
    let code = get_value_str(&task, "code"); let tid = get_value_str(&task, "id"); let tgroup = get_value_str(&task, "group_id");
    let ts = now_ms();
    {
        let conn = state.db.lock().unwrap();
        let _ = conn.execute("UPDATE feedback SET status='in_progress', task_code=?, task_id=?, task_group_id=?, updated_at=? WHERE id=?", rusqlite::params![code, tid, tgroup, ts, id]);
        add_event(&conn, &tid, "feedback_origin", &format!("来自平台反馈「{}」（来源：{} → 目标：{}）", title, if origin_name.is_empty() { "未知" } else { &origin_name }, target.group_name),
            Some(json!({"feedbackId": id, "originGroupId": origin_gid, "targetGroupId": tgroup, "targetProjectId": target.project_id, "operatorId": state.cfg.owner_username, "operatorName": state.cfg.owner_name})));
    }
    let item = { let conn = state.db.lock().unwrap(); feedback_by_id(&conn, &id) };
    let real_title = get_value_str(&task, "title");
    Ok(Json(json!({"ok": true, "item": item,
        "task": {"code": code, "id": tid, "title": real_title, "group_id": tgroup, "group_name": target.group_name, "project_id": target.project_id, "project_name": target.project_name},
        "workflow": "dev", "target": {"group_id": target.group_id, "group_name": target.group_name, "project_id": target.project_id, "project_name": target.project_name, "source": target.source}})))
}


// ---------------------------------------------------------------------------
// Model pricing v2: per-1M prices in USD/CNY, optional peak windows (Asia/Shanghai),
// thinking billed as output, observed-model rows, auto-query reconcile, historical recalc
// ---------------------------------------------------------------------------
fn pricing_note() -> &'static str {
    "按 1M tokens 计价：输入（未缓存）、输入（缓存）、输出三类；思考 tokens 按输出单价计，不单独计价。币种可按行选 USD 或 CNY（汇总时分别统计，不混加）。平时价即谷时价；每行可开关『峰谷定价』，峰时按北京时间判断：peak_days 为 ISO 星期（1=周一…7=周日，空=每天），peak_periods 为峰时时段（支持跨零点），峰时价留空则沿用平时价。中国法定节假日使用全局日历（holiday_calendar，来自国务院办公厅通知，启动后及每 24 小时自动刷新，可 POST /api/holidays/refresh 手动刷新），命中节假日的日期一律按谷时。DeepSeek 默认行已按官网人民币价校准（周一至周五 09:00-12:00、14:00-18:00 为峰时，周末及法定节假日为谷时，谷价=峰价一半）。成本按当前模型单价估算，执行器原生 cost 仅在无匹配单价时回退；改价后可「按单价重算历史成本」。「继承默认」行是尚未单独保存的观测模型，继承对应执行器 `*` 默认行；`*` 行为该执行器未单列模型的默认价。"
}

fn price_body_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

async fn api_pricing(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    let items = pricing_items(&conn);
    let observed = observed_models(&conn);
    let holidays = holidays::calendar_json(&conn);
    Json(json!({"items": items, "observed": observed, "unit": "per 1M tokens", "currencies": ["USD", "CNY"], "holidays": holidays, "note": pricing_note()}))
}

async fn api_pricing_save(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let executor = body.get("executor").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("*").trim().to_string();
    if executor.is_empty() || model.is_empty() { return Err(ApiError::bad("缺少 executor/model")); }
    let conn = state.db.lock().unwrap();
    let id = format!("{}|{}", executor, model);
    let existing = q1(&conn, "SELECT * FROM model_prices WHERE id=?", &[&id]);
    let ex_num = |k: &str| existing.as_ref().and_then(|r| r.get(k)).and_then(|v| v.as_f64());
    let currency_raw = body.get("currency").and_then(|v| v.as_str())
        .or_else(|| existing.as_ref().and_then(|r| r.get("currency")).and_then(|v| v.as_str())).unwrap_or("USD");
    let currency = normalize_currency(currency_raw).map_err(ApiError::bad)?;
    // Base prices: fall back to the existing row when a field is omitted (partial updates are safe).
    let base = |k: &str| -> Result<f64, ApiError> {
        match body.get(k) {
            None | Some(Value::Null) => Ok(ex_num(k).unwrap_or(0.0)),
            Some(v) => price_body_num(v).map(|x| x.max(0.0)).ok_or_else(|| ApiError::bad(format!("{} 必须是数字", k))),
        }
    };
    // Peak prices: explicit null / empty string => None (inherit base); omitted => keep existing.
    let peak = |k: &str| -> Result<Option<f64>, ApiError> {
        match body.get(k) {
            None => Ok(ex_num(k)),
            Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(v) => price_body_num(v).map(|x| Some(x.max(0.0))).ok_or_else(|| ApiError::bad(format!("{} 必须是数字或留空", k))),
        }
    };
    let periods_raw = match body.get("peak_periods") {
        None => existing.as_ref().and_then(|r| r.get("peak_periods")).and_then(|v| v.as_str()).unwrap_or("").to_string(),
        Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.iter().map(|x| match x {
            Value::String(s) => s.clone(),
            Value::Object(o) => format!("{}-{}", o.get("start").and_then(|v| v.as_str()).unwrap_or(""), o.get("end").and_then(|v| v.as_str()).unwrap_or("")),
            _ => String::new(),
        }).collect::<Vec<_>>().join(","),
        Some(_) => return Err(ApiError::bad("peak_periods 应为字符串或数组")),
    };
    let peak_periods = normalize_peak_periods(&periods_raw).map_err(ApiError::bad)?;
    let ex_flag = |k: &str| existing.as_ref().and_then(|r| r.get(k)).and_then(|v| v.as_i64()).map(|n| n != 0);
    let peak_enabled = match body.get("peak_enabled") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Some(Value::Null) => false,
        None => ex_flag("peak_enabled").unwrap_or(!peak_periods.is_empty()),
        Some(_) => return Err(ApiError::bad("peak_enabled 应为布尔值")),
    };
    if peak_enabled && peak_periods.is_empty() {
        return Err(ApiError::bad("启用峰谷定价时请填写峰时时段（HH:MM-HH:MM，如 09:00-12:00,14:00-18:00；按北京时间）"));
    }
    // String-list fields accept a string or an array of strings/numbers.
    let list_field = |k: &str| -> Result<String, ApiError> {
        match body.get(k) {
            None => Ok(existing.as_ref().and_then(|r| r.get(k)).and_then(|v| v.as_str()).unwrap_or("").to_string()),
            Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(Value::Array(a)) => Ok(a.iter().map(|x| match x {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            }).collect::<Vec<_>>().join(",")),
            Some(_) => Err(ApiError::bad(format!("{} 应为字符串或数组", k))),
        }
    };
    let peak_days = normalize_peak_days(&list_field("peak_days")?).map_err(ApiError::bad)?;
    let input = PriceInput {
        executor: executor.clone(), model: model.clone(), currency: currency.to_string(),
        input_per_m: base("input_per_m")?, output_per_m: base("output_per_m")?, cache_per_m: base("cache_per_m")?,
        peak_enabled, peak_days,
        peak_periods,
        peak_input_per_m: peak("peak_input_per_m")?, peak_output_per_m: peak("peak_output_per_m")?, peak_cache_per_m: peak("peak_cache_per_m")?,
        source: "manual".into(),
    };
    upsert_price(&conn, &input);
    let row = q1(&conn, "SELECT * FROM model_prices WHERE id=?", &[&id]).unwrap_or(Value::Null);
    Ok(Json(json!({"ok": true, "item": pricing_item_json(&row, false)})))
}

async fn api_pricing_delete(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let executor = body.get("executor").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if executor.is_empty() || model.is_empty() { return Err(ApiError::bad("缺少 executor/model")); }
    if model == "*" { return Err(ApiError::bad("默认（*）行不可删除，可直接编辑")); }
    let conn = state.db.lock().unwrap();
    let n = conn.execute("DELETE FROM model_prices WHERE executor=? AND model=?", rusqlite::params![executor, model]).unwrap_or(0);
    Ok(Json(json!({"ok": true, "deleted": n})))
}

/// Insert/update an auto-imported price unless the row was hand-edited. Returns true when written.
fn upsert_auto_price(conn: &rusqlite::Connection, ex: &str, model: &str, input: f64, output: f64, cache: f64, skipped_manual: &mut usize) -> bool {
    let exists = q1(conn, "SELECT source FROM model_prices WHERE id=?", &[&format!("{}|{}", ex, model)]);
    if let Some(r) = exists.as_ref() {
        if get_value_str(r, "source") == "manual" { *skipped_manual += 1; return false; }
    }
    upsert_price(conn, &PriceInput {
        executor: ex.to_string(), model: model.to_string(), currency: "USD".into(),
        input_per_m: input.max(0.0), output_per_m: output.max(0.0), cache_per_m: cache.max(0.0),
        peak_enabled: false, peak_days: String::new(),
        peak_periods: String::new(), peak_input_per_m: None, peak_output_per_m: None, peak_cache_per_m: None,
        source: "auto".into(),
    });
    true
}

async fn api_pricing_refresh(State(state): State<Arc<AppState>>) -> Json<Value> {
    // 1) pi-rpc: import the live model catalog (it exposes per-model cost in USD) and
    //    reconcile away stale auto rows for models that are no longer offered (e.g. after
    //    `pi logout <provider>`). Manual rows are never overwritten or deleted.
    // 2) opencode-acp: its ACP catalog has no cost, so read opencode's local model cache
    //    (`~/.cache/opencode/models.json`) for models actually observed in runs.
    // 3) dsh-acp: no cost metadata anywhere; observed models stay inherited/manual.
    let base = state.cfg.runtime_url.trim().trim_end_matches('/').to_string();
    let mut updated = 0usize; let mut removed = 0usize; let mut skipped_manual = 0usize;
    let mut errors: Vec<String> = vec![];

    // --- pi-rpc ---
    let v: Value = if base.is_empty() || base == "local" || base == "embedded" {
        crate::runtime::list_models("pi-rpc", &state.cfg.workspace_root.to_string_lossy(), &state.cfg.dsh_bin, &state.cfg.dsh_args).await
    } else {
        let url = format!("{}/v1/models?executor=pi-rpc&cwd={}&dsh_bin={}&dsh_args={}", base, urlencoding::encode(&state.cfg.workspace_root.to_string_lossy()), urlencoding::encode(&state.cfg.dsh_bin), urlencoding::encode(&state.cfg.dsh_args.join(",")));
        let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(20)).build().unwrap_or_else(|_| reqwest::Client::new());
        match client.get(&url).send().await { Ok(r) => r.json::<Value>().await.unwrap_or(Value::Null), Err(e) => { errors.push(format!("pi-rpc: {}", e)); Value::Null } }
    };
    let catalog_err = v.get("error").and_then(|e| e.as_str()).unwrap_or("").trim().to_string();
    let mut pi_seen: HashSet<String> = HashSet::new();
    if let Some(models) = v.get("models").and_then(|m| m.as_array()) {
        // Reconcile whenever the catalog request itself succeeded — including an empty
        // catalog (all providers logged out), which must clear every stale auto row.
        if catalog_err.is_empty() {
            let conn = state.db.lock().unwrap();
            for m in models {
                let Some(c) = m.get("cost").filter(|c| c.is_object()) else { continue; };
                let inp = c.get("input").and_then(|x| x.as_f64());
                let outp = c.get("output").and_then(|x| x.as_f64());
                if inp.is_none() && outp.is_none() { continue; }
                // Cached input price: cacheRead, falling back to cacheWrite when read is absent.
                let cache = c.get("cacheRead").and_then(|x| x.as_f64()).filter(|x| *x > 0.0)
                    .or_else(|| c.get("cacheWrite").and_then(|x| x.as_f64())).unwrap_or(0.0);
                let val = m.get("value").and_then(|x| x.as_str()).unwrap_or("").trim();
                if val.is_empty() { continue; }
                pi_seen.insert(val.to_string());
                if upsert_auto_price(&conn, "pi-rpc", val, inp.unwrap_or(0.0), outp.unwrap_or(0.0), cache, &mut skipped_manual) { updated += 1; }
            }
            // Reconcile: drop auto rows for models no longer in the live catalog.
            let stale: Vec<Value> = q(&conn, "SELECT id, model FROM model_prices WHERE executor='pi-rpc' AND source='auto'", &[]);
            for r in stale {
                let m = get_value_str(&r, "model");
                if m != "*" && !pi_seen.contains(m) {
                    if conn.execute("DELETE FROM model_prices WHERE id=?", rusqlite::params![get_value_str(&r, "id")]).unwrap_or(0) > 0 { removed += 1; }
                }
            }
        }
    }
    if !catalog_err.is_empty() { errors.push(format!("pi-rpc 目录获取失败：{}", catalog_err)); }

    // --- opencode-acp: cost from opencode's local cache for actually-used models ---
    let oc_costs = opencode_catalog_costs();
    if !oc_costs.is_empty() {
        let conn = state.db.lock().unwrap();
        let used: Vec<String> = q(&conn, "SELECT DISTINCT TRIM(COALESCE(model,'')) AS model FROM runs WHERE COALESCE(NULLIF(executor,''),'dsh-acp')='opencode-acp' AND TRIM(COALESCE(model,''))<>''", &[])
            .iter().map(|r| get_value_str(r, "model").to_string()).filter(|m| !m.is_empty()).collect();
        let mut desired: HashSet<String> = HashSet::new();
        for model in &used {
            if let Some((inp, outp, cache)) = oc_costs.get(model) {
                desired.insert(model.clone());
                if upsert_auto_price(&conn, "opencode-acp", model, *inp, *outp, *cache, &mut skipped_manual) { updated += 1; }
            }
        }
        let stale: Vec<Value> = q(&conn, "SELECT id, model FROM model_prices WHERE executor='opencode-acp' AND source='auto'", &[]);
        for r in stale {
            let m = get_value_str(&r, "model");
            if m != "*" && !desired.contains(m) {
                if conn.execute("DELETE FROM model_prices WHERE id=?", rusqlite::params![get_value_str(&r, "id")]).unwrap_or(0) > 0 { removed += 1; }
            }
        }
    }

    // --- codex-cli: seed auto rows for DeepSeek models exposed by the Codex catalog; the
    //     DeepSeek calibration below rewrites them to the official CNY peak/off-peak prices. ---
    { let conn = state.db.lock().unwrap(); updated += seed_codex_model_prices(&conn); }

    // Re-apply the official DeepSeek peak/off-peak calibration to imported auto rows (and the
    // DSH default row); hand-edited (manual) rows are never touched by the calibration.
    { let conn = state.db.lock().unwrap(); calibrate_deepseek_prices(&conn); }

    Json(json!({"ok": true, "updated": updated, "removed": removed, "skippedManual": skipped_manual, "errors": errors,
        "note": "已从 pi 当前模型目录与 opencode 本地模型缓存导入带 cost 的模型单价，并清理已不在目录中的旧 auto 行（手工配置保留）；DeepSeek 自动行已按官网峰谷价校准；DSH 目录无 cost，保留「继承默认」或手工配置。", "updatedAt": now_ms()}))
}

async fn api_pricing_recalc(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    let (updated, total_usd, total_cny) = recalculate_costs(&conn);
    Json(json!({"ok": true, "updated": updated, "totalCostUsd": total_usd, "totalCostCny": total_cny}))
}

async fn api_holidays(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    Json(holidays::calendar_json(&conn))
}

async fn api_holidays_refresh(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(holidays::refresh(state.as_ref()).await)
}

// ---------------------------------------------------------------------------
// Scheduled tasks (定时任务)
// ---------------------------------------------------------------------------
async fn api_schedules(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(schedules::list_payload(&state))
}

async fn api_schedule_create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let v = schedules::create_schedule(&state, &body).map_err(ApiError::bad)?;
    Ok(Json(json!({"schedule": v})))
}

async fn api_schedule_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(body): Json<Value>) -> ApiResult {
    let v = schedules::update_schedule(&state, &id, &body).map_err(ApiError::bad)?;
    Ok(Json(json!({"schedule": v})))
}

async fn api_schedule_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult {
    schedules::delete_schedule(&state, &id).map_err(ApiError::bad)?;
    Ok(Json(json!({"ok": true})))
}

async fn api_schedule_run(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult {
    let v = schedules::run_schedule_now(&state, &id).await.map_err(ApiError::bad)?;
    Ok(Json(v))
}

async fn api_schedule_runs(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let limit = qp.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(30).clamp(1, 100);
    let offset = qp.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let status = qp.get("status").map(|v| v.as_str()).unwrap_or("");
    schedules::runs_payload(&state, &id, limit, offset, status).map_err(ApiError::bad).map(Json)
}

async fn api_schedule_preview(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let v = schedules::preview(&state, &body).await.map_err(ApiError::bad)?;
    Ok(Json(v))
}


async fn api_artifacts(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let select = "SELECT a.*, t.code AS task_code, t.title AS task_title, t.status AS task_status, t.requester_name AS requester_name, t.group_id AS task_group_id, t.workflow AS task_workflow, t.schedule_id AS schedule_id, COALESCE(sc.name,'') AS schedule_name, t.created_at AS task_created_at FROM artifacts a JOIN tasks t ON t.id=a.task_id LEFT JOIN schedules sc ON sc.id=t.schedule_id";
    let rows = if gid == "all" {
        q(&conn, &format!("{} ORDER BY a.created_at DESC", select), &[])
    } else {
        q(&conn, &format!("{} WHERE COALESCE(t.group_id,'default')=? ORDER BY a.created_at DESC", select), &[&gid])
    };
    let base = state.cfg.public_base_url.trim_end_matches('/').to_string();
    let items: Vec<Value> = rows.into_iter().map(|a| {
        let id = get_value_str(&a, "id").to_string(); let code = get_value_str(&a, "task_code").to_string();
        let tg = get_value_str(&a, "task_group_id").to_string();
        let slug = q1(&conn, "SELECT slug FROM groups WHERE id=?", &[&tg]).map(|r| get_value_str(&r, "slug").to_string()).unwrap_or_default();
        let group_key = if slug.is_empty() { tg.clone() } else { slug };
        let gq = urlencoding::encode(&group_key).to_string();
        let schedule_id = get_value_str(&a, "schedule_id");
        let is_schedule = !schedule_id.is_empty();
        let workflow = { let w = get_value_str(&a, "task_workflow"); if w.is_empty() { "standard".to_string() } else { w.to_string() } };
        let task_status = get_value_str(&a, "task_status");
        // Task/artifact links always carry the owning group; never trust a stale stored preview_url.
        let preview = format!("{}/#/preview/{}?artifact={}&group={}", base, code, id, gq);
        json!({"id": id, "task_id": get_value_str(&a, "task_id"), "task_code": code, "task_title": get_value_str(&a, "task_title"), "task_status": get_value_str(&a, "task_status"),
            "task_status_label": routing::status_label(&task_status), "task_created_at": a.get("task_created_at").cloned().unwrap_or(Value::Null),
            "source": if is_schedule { "schedule" } else { "task" }, "is_schedule": is_schedule,
            "schedule_id": schedule_id, "schedule_name": get_value_str(&a, "schedule_name"),
            "workflow": workflow, "workflow_label": crate::pipeline::workflow_type_label(&workflow),
            "task_group_id": tg, "requester_name": get_value_str(&a, "requester_name"), "name": get_value_str(&a, "name"), "path": get_value_str(&a, "path"), "kind": get_value_str(&a, "kind"),
            "category": get_value_str(&a, "category"), "size": a.get("size").and_then(|v| v.as_i64()).unwrap_or(0), "role": get_value_str(&a, "role"),
            "created_at": a.get("created_at").cloned().unwrap_or(Value::Null), "preview_url": preview,
            "content_url": format!("/api/tasks/{}/artifacts/{}?group={}", code, id, gq), "download_url": format!("/api/tasks/{}/artifacts/{}?download=1&group={}", code, id, gq)})
    }).collect();
    let mut by_cat: HashMap<String, i64> = HashMap::new(); for it in &items { if let Some(c) = it.get("category").and_then(|v| v.as_str()) { *by_cat.entry(c.to_string()).or_insert(0) += 1; } }
    let mut by_kind: HashMap<String, i64> = HashMap::new(); for it in &items { if let Some(k) = it.get("kind").and_then(|v| v.as_str()) { *by_kind.entry(if k.is_empty() { "other".into() } else { k.to_string() }).or_insert(0) += 1; } }
    let mut by_source: HashMap<String, i64> = HashMap::new();
    let mut by_workflow: HashMap<String, i64> = HashMap::new();
    let mut by_status: HashMap<String, i64> = HashMap::new();
    for it in &items {
        if let Some(v) = it.get("source").and_then(|v| v.as_str()) { *by_source.entry(v.to_string()).or_insert(0) += 1; }
        if let Some(v) = it.get("workflow").and_then(|v| v.as_str()) { *by_workflow.entry(v.to_string()).or_insert(0) += 1; }
        if let Some(v) = it.get("task_status").and_then(|v| v.as_str()) { *by_status.entry(if v.is_empty() { "unknown".into() } else { v.to_string() }).or_insert(0) += 1; }
    }
    Json(json!({"items": items, "total": items.len(), "byCategory": by_cat, "byKind": by_kind,
        "bySource": by_source, "byWorkflow": by_workflow, "byStatus": by_status, "groupId": gid}))
}

fn artifact_filter_str(body: &Value, key: &str) -> String {
    body.get(key).and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
}

fn artifact_filter_i64(body: &Value, key: &str) -> Option<i64> {
    body.get(key).and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
}

/// Select artifacts matching the cleanup dialog's filters. The same predicate drives the
/// preview count and the actual deletion; the group scope always comes from the caller.
fn artifact_cleanup_rows(conn: &rusqlite::Connection, gid: &str, f: &Value) -> Vec<Value> {
    let mut conds: Vec<&str> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if gid != "all" {
        conds.push("COALESCE(t.group_id,'default')=?");
        params.push(Box::new(gid.to_string()));
    }
    match artifact_filter_str(f, "source").as_str() {
        "schedule" => conds.push("COALESCE(t.schedule_id,'')<>''"),
        "task" => conds.push("COALESCE(t.schedule_id,'')=''"),
        _ => {}
    }
    let category = artifact_filter_str(f, "category");
    if !category.is_empty() && category != "all" {
        conds.push("a.category=?");
        params.push(Box::new(category));
    }
    let kind = artifact_filter_str(f, "kind");
    if !kind.is_empty() && kind != "all" {
        conds.push("CASE WHEN COALESCE(a.kind,'')='' THEN 'other' ELSE a.kind END=?");
        params.push(Box::new(kind));
    }
    let workflow = artifact_filter_str(f, "workflow");
    if !workflow.is_empty() && workflow != "all" {
        conds.push("COALESCE(NULLIF(t.workflow,''),'standard')=?");
        params.push(Box::new(workflow));
    }
    let status = { let s = artifact_filter_str(f, "taskStatus"); if s.is_empty() { artifact_filter_str(f, "status") } else { s } };
    if !status.is_empty() && status != "all" {
        conds.push("t.status=?");
        params.push(Box::new(status));
    }
    if let Some(after) = artifact_filter_i64(f, "createdAfter") {
        conds.push("a.created_at>=?");
        params.push(Box::new(after));
    }
    if let Some(before) = artifact_filter_i64(f, "createdBefore") {
        conds.push("a.created_at<?");
        params.push(Box::new(before));
    }
    if f.get("excludeActive").and_then(|v| v.as_bool()).unwrap_or(false) {
        conds.push("t.status NOT IN ('queued','building','reviewing','testing')");
    }
    let qtext = artifact_filter_str(f, "q");
    if !qtext.is_empty() {
        let like = format!("%{}%", qtext);
        conds.push("(a.name LIKE ? OR a.path LIKE ? OR t.code LIKE ? OR t.title LIKE ? OR COALESCE(t.requester_name,'') LIKE ? OR COALESCE(sc.name,'') LIKE ?)");
        for _ in 0..6 { params.push(Box::new(like.clone())); }
    }
    let where_sql = if conds.is_empty() { "1=1".to_string() } else { conds.join(" AND ") };
    let sql = format!("SELECT a.id, a.name, a.path, a.size, a.category, a.kind, a.created_at, t.code AS task_code, t.title AS task_title, t.status AS task_status, t.workspace AS workspace, t.group_id AS task_group_id, COALESCE(t.schedule_id,'') AS schedule_id, COALESCE(sc.name,'') AS schedule_name FROM artifacts a JOIN tasks t ON t.id=a.task_id LEFT JOIN schedules sc ON sc.id=t.schedule_id WHERE {} ORDER BY a.created_at DESC", where_sql);
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
    q(conn, &sql, &refs)
}

/// Remove one artifact file from the task workspace. Paths are constrained to regular files
/// inside the workspace (no `..`, absolute paths, or symlinks). A missing workspace/file is
/// treated as already cleaned so stale artifact rows can still be removed.
fn remove_artifact_file(workspace: &str, rel: &str) -> Result<i64, String> {
    let rel = rel.trim();
    if rel.is_empty() { return Err("产物路径为空".into()); }
    let p = std::path::Path::new(rel);
    if p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_))) {
        return Err("非法产物路径".into());
    }
    if workspace.trim().is_empty() { return Ok(0); }
    let ws = std::path::PathBuf::from(workspace);
    if !ws.exists() { return Ok(0); }
    let root = ws.canonicalize().map_err(|e| format!("工作区不可读：{}", e))?;
    let abs = ws.join(p);
    match std::fs::symlink_metadata(&abs) {
        Ok(m) => {
            if !m.file_type().is_file() { return Err("产物不是普通文件".into()); }
            let canon = abs.canonicalize().map_err(|e| format!("解析产物路径失败：{}", e))?;
            if !canon.starts_with(&root) { return Err("非法产物路径".into()); }
            let size = m.len() as i64;
            std::fs::remove_file(&canon).map_err(|e| format!("删除文件失败：{}", e))?;
            Ok(size)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(format!("读取产物失败：{}", e)),
    }
}

fn delete_artifact_rows(state: &AppState, rows: Vec<Value>) -> (Vec<String>, Vec<Value>, i64) {
    let mut deleted = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut freed = 0i64;
    let mut ok_ids: Vec<String> = Vec::new();
    for row in &rows {
        let id = get_value_str(row, "id").to_string();
        let ws = get_value_str(row, "workspace");
        let rel = get_value_str(row, "path");
        match remove_artifact_file(&ws, &rel) {
            Ok(bytes) => { freed += bytes; ok_ids.push(id); }
            Err(e) => failed.push(json!({"id": id, "name": get_value_str(row, "name"), "error": e})),
        }
    }
    if !ok_ids.is_empty() {
        let conn = state.db.lock().unwrap();
        for id in &ok_ids {
            match conn.execute("DELETE FROM artifacts WHERE id=?", rusqlite::params![id]) {
                Ok(_) => deleted.push(id.clone()),
                Err(e) => failed.push(json!({"id": id, "error": format!("删除记录失败：{}", e)})),
            }
        }
    }
    (deleted, failed, freed)
}

async fn api_artifacts_cleanup(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let dry_run = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);
    let rows = { let conn = state.db.lock().unwrap(); artifact_cleanup_rows(&conn, &gid, &body) };
    if dry_run {
        let ids: Vec<String> = rows.iter().map(|r| get_value_str(r, "id").to_string()).collect();
        let total_bytes: i64 = rows.iter().map(|r| r.get("size").and_then(|v| v.as_i64()).unwrap_or(0)).sum();
        return Ok(Json(json!({"ok": true, "dryRun": true, "matched": rows.len(), "ids": ids, "totalBytes": total_bytes})));
    }
    let (deleted, failed, freed) = delete_artifact_rows(&state, rows.clone());
    Ok(Json(json!({"ok": failed.is_empty(), "matched": rows.len(), "deleted": deleted.len(), "failed": failed, "freedBytes": freed})))
}

async fn api_artifact_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let rows = {
        let conn = state.db.lock().unwrap();
        let Some(row) = q1(&conn, "SELECT a.id, a.name, a.path, a.size, t.workspace AS workspace, COALESCE(t.group_id,'default') AS group_id FROM artifacts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?", &[&id]) else {
            return Err(ApiError::not_found("产物不存在"));
        };
        if gid != "all" && get_value_str(&row, "group_id") != gid { return Err(ApiError::not_found("产物不存在")); }
        vec![row]
    };
    let (deleted, failed, freed) = delete_artifact_rows(&state, rows);
    if deleted.is_empty() {
        let msg = failed.first().and_then(|f| f.get("error")).and_then(|v| v.as_str()).unwrap_or("删除产物失败").to_string();
        return Err(ApiError::bad(msg));
    }
    Ok(Json(json!({"ok": true, "id": id, "deleted": deleted.len(), "freedBytes": freed})))
}

/// Periodic retention for scheduled-task outputs: each workspace can set
/// `schedule_artifact_retention_days` (0 = keep forever, default 30). Only scheduled task
/// artifacts are swept; normal task artifacts stay until the user deletes them explicitly.
fn sweep_schedule_artifacts(state: &AppState, now: i64) -> usize {
    let groups = { let conn = state.db.lock().unwrap(); q(&conn, "SELECT id, schedule_artifact_retention_days FROM groups", &[]) };
    let mut deleted = 0usize;
    for g in groups {
        let gid = get_value_str(&g, "id").to_string();
        let days = g.get("schedule_artifact_retention_days").and_then(|v| v.as_i64()).unwrap_or(30);
        if days <= 0 { continue; }
        let cutoff = now - days * 86_400_000;
        let rows = {
            let conn = state.db.lock().unwrap();
            artifact_cleanup_rows(&conn, &gid, &json!({"source": "schedule", "createdBefore": cutoff, "excludeActive": true}))
        };
        if rows.is_empty() { continue; }
        let (ok, failed, _) = delete_artifact_rows(state, rows);
        deleted += ok.len();
        if !failed.is_empty() { eprintln!("[artifact-retention] {} scheduled artifact(s) failed in group {}", failed.len(), gid); }
    }
    deleted
}

fn start_artifact_retention_sweeper(state: Arc<AppState>) {
    tokio::spawn(async move {
        let interval_ms = std::env::var("PUCK_ARTIFACT_RETENTION_INTERVAL_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(60 * 60 * 1000);
        tokio::time::sleep(Duration::from_secs(15)).await;
        loop {
            let n = sweep_schedule_artifacts(&state, now_ms());
            if n > 0 { eprintln!("[artifact-retention] deleted {} scheduled-task artifact(s)", n); }
            tokio::time::sleep(Duration::from_millis(interval_ms)).await;
        }
    });
}

async fn api_workflows(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    Json(json!({"workflows": workflows::list_workflows(&conn, &state.cfg, &gid), "groupId": gid}))
}
async fn api_workflow_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let Some(patch) = body.as_object() else { return Err(ApiError::bad("请求体必须是 JSON 对象")); };
    let conn = state.db.lock().unwrap();
    // 「自动识别」不是阶段模板，而是一组可配置的路由规则（关键词 → 工作流 + 回退）。
    if id == "auto" {
        let wf = workflows::save_auto_workflow(&conn, &state.cfg, &gid, patch).map_err(ApiError::from)?;
        return Ok(Json(json!({"workflow": wf, "workflows": workflows::list_workflows(&conn, &state.cfg, &gid), "groupId": gid})));
    }
    if !workflows::is_editable(&id) { return Err(ApiError::not_found("工作流不存在")); }
    let wf = workflows::save_workflow(&conn, &state.cfg, &gid, &id, patch).map_err(ApiError::from)?;
    Ok(Json(json!({"workflow": wf, "workflows": workflows::list_workflows(&conn, &state.cfg, &gid), "groupId": gid})))
}
async fn api_workflow_reset(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    if id == "auto" {
        let wf = workflows::reset_auto_workflow(&conn, &state.cfg, &gid).map_err(ApiError::from)?;
        return Ok(Json(json!({"workflow": wf, "workflows": workflows::list_workflows(&conn, &state.cfg, &gid), "groupId": gid})));
    }
    if !workflows::is_editable(&id) { return Err(ApiError::not_found("工作流不存在")); }
    let wf = workflows::reset_workflow(&conn, &state.cfg, &gid, &id).map_err(ApiError::from)?;
    Ok(Json(json!({"workflow": wf, "workflows": workflows::list_workflows(&conn, &state.cfg, &gid), "groupId": gid})))
}

/// 试匹配：「自动识别」对一句任务描述会选哪个工作流（不创建任务；可带未保存的规则）。
async fn api_workflow_auto_preview(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let prompt = body.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
    if prompt.trim().is_empty() { return Err(ApiError::bad("请输入要试匹配的任务描述")); }
    let body_obj = body.as_object().cloned().unwrap_or_default();
    // 语义识别是默认路径（主 Agent 分类）；传 `semantic:false` 或 `mode:"keyword"` 可只试关键词兜底规则。
    let semantic = body_obj.get("semantic").and_then(|v| v.as_bool()).unwrap_or(true)
        && body_obj.get("mode").and_then(|v| v.as_str()) != Some("keyword");
    let detail = routing::preview_auto_workflow_semantic(&state, &gid, prompt, Some(&body_obj), semantic).await.map_err(ApiError::from)?;
    Ok(Json(json!({"result": detail, "groupId": gid})))
}

async fn api_models(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let executor = qp.get("executor").cloned().unwrap_or_else(|| "dsh-acp".into());
    let base = state.cfg.runtime_url.trim().trim_end_matches('/').to_string();
    let cwd = state.cfg.workspace_root.to_string_lossy().to_string();
    let dsh_args = state.cfg.dsh_args.join(",");
    if base.is_empty() || base == "local" || base == "embedded" {
        return Json(runtime::list_models(&executor, &cwd, &state.cfg.dsh_bin, &state.cfg.dsh_args).await);
    }
    let url = format!("{}/v1/models?executor={}&cwd={}&dsh_bin={}&dsh_args={}", base, urlencoding::encode(&executor), urlencoding::encode(&cwd), urlencoding::encode(&state.cfg.dsh_bin), urlencoding::encode(&dsh_args));
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(25)).build().unwrap_or_else(|_| reqwest::Client::new());
    match client.get(&url).send().await {
        Ok(r) => match r.json::<Value>().await {
            Ok(v) => Json(v),
            Err(e) => Json(json!({"executor": executor, "models": [], "error": format!("Runtime 模型列表响应解析失败：{}", e)})),
        },
        Err(e) => Json(json!({"executor": executor, "models": [], "error": format!("连接 Runtime 获取模型列表失败：{}", e)})),
    }
}

async fn api_runtimes(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    Json(runtimes_payload(&conn, &state.cfg))
}

/// Insert or update one Runtime registry row from a register/heartbeat/refresh payload.
///
/// `clis` (when present as a JSON array) is persisted as JSON in `cli_info`. On UPDATE a payload
/// without `clis` (e.g. a heartbeat from an older Runtime) keeps the stored `cli_info` via
/// COALESCE. Every call marks the Runtime online and bumps `last_heartbeat_at` / `updated_at`.
fn upsert_runtime_row(conn: &rusqlite::Connection, body: &Value) -> String {
    let id = body.get("id").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).unwrap_or("rt-local").to_string();
    let now = now_ms();
    let started_at = body.get("startedAt").and_then(|v| v.as_i64()).unwrap_or(now);
    let execs = body.get("executors").cloned().unwrap_or(json!(["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"])).to_string();
    let cli_info: Option<String> = body.get("clis").filter(|v| v.is_array()).map(|v| v.to_string());
    let exists = q1(conn, "SELECT id FROM runtimes WHERE id=?", &[&id]).is_some();
    if exists {
        let _ = conn.execute("UPDATE runtimes SET name=?, endpoint=?, version=?, executors=?, host=?, pid=?, started_at=?, status='online', last_heartbeat_at=?, updated_at=?, cli_info=COALESCE(?, cli_info) WHERE id=?",
            rusqlite::params![get_value_str(body, "name"), get_value_str(body, "endpoint"), get_value_str(body, "version"), execs, get_value_str(body, "host"), body.get("pid").and_then(|v| v.as_i64()), started_at, now, now, cli_info, id]);
    } else {
        let _ = conn.execute("INSERT INTO runtimes(id, name, endpoint, version, executors, host, pid, started_at, status, last_heartbeat_at, created_at, updated_at, cli_info) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, get_value_str(body, "name"), get_value_str(body, "endpoint"), get_value_str(body, "version"), execs, get_value_str(body, "host"), body.get("pid").and_then(|v| v.as_i64()), started_at, "online", now, now, now, cli_info]);
    }
    id
}

async fn api_runtimes_register(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    let id = upsert_runtime_row(&conn, &body);
    Json(json!({"ok": true, "runtime": id}))
}

/// `POST /api/runtimes/cli/refresh` — ask the Runtime host to re-probe its executor CLIs now.
///
/// - Remote mode: `POST <PUCK_RUNTIME_URL>/v1/cli/refresh` (20s timeout), persist the returned
///   Runtime payload into `runtimes` (incl. `clis` -> `cli_info`), then return
///   `{ok:true, clis, checkedAt, runtime}`.
/// - Embedded mode (`PUCK_RUNTIME_URL` empty / `local` / `embedded`): probe on this host and
///   return `{ok:true, clis, checkedAt}` without writing the DB.
/// - Any Runtime failure returns `{ok:false, error}` with HTTP 200 (the UI shows the message).
async fn api_runtimes_cli_refresh(State(state): State<Arc<AppState>>) -> Json<Value> {
    let base = state.cfg.runtime_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() || base == "local" || base == "embedded" {
        let all = cli_probe::probe_all().await;
        return Json(json!({"ok": true, "clis": all.clis, "checkedAt": all.checked_at}));
    }
    let url = format!("{}/v1/cli/refresh", base);
    let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap_or_else(|_| reqwest::Client::new());
    let resp = match client.post(&url).send().await {
        Ok(r) => r,
        Err(e) => return Json(json!({"ok": false, "error": format!("连接 Runtime 刷新 CLI 失败（{}）：{}", url, e)})),
    };
    let status = resp.status();
    let text = match resp.text().await {
        Ok(t) => t,
        Err(e) => return Json(json!({"ok": false, "error": format!("读取 Runtime CLI 刷新响应失败（HTTP {}）：{}", status, e)})),
    };
    let body: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return Json(json!({"ok": false, "error": format!("Runtime CLI 刷新响应解析失败（HTTP {}）：{}（{}）", status, e, text.chars().take(200).collect::<String>())})),
    };
    if !status.is_success() {
        let msg: String = text.chars().take(300).collect();
        return Json(json!({"ok": false, "error": format!("Runtime CLI 刷新失败 HTTP {}：{}", status, msg)}));
    }
    let runtime = body.get("runtime").cloned().unwrap_or(Value::Null);
    if !runtime.is_object() {
        return Json(json!({"ok": false, "error": "Runtime CLI 刷新响应缺少 runtime 数据"}));
    }
    let clis: Vec<Value> = runtime.get("clis").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let checked_at: Option<i64> = runtime.get("cliCheckedAt").and_then(|v| v.as_i64())
        .or_else(|| clis.iter().filter_map(|c| c.get("checkedAt").and_then(|v| v.as_i64())).max());
    // Persist the fresh Runtime payload (including `clis` -> `cli_info`). The std MutexGuard is
    // confined to this block, and there is no `.await` after it.
    {
        let conn = state.db.lock().unwrap();
        upsert_runtime_row(&conn, &runtime);
    }
    Json(json!({"ok": true, "clis": clis, "checkedAt": checked_at, "runtime": runtime}))
}

async fn api_usage(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let role = qp.get("role").cloned().unwrap_or_default();
    let executor = qp.get("executor").cloned().unwrap_or_default();
    let model = qp.get("model").cloned().unwrap_or_default();
    let requester = qp.get("requester").cloned().unwrap_or_default();
    let task = qp.get("task").cloned().unwrap_or_default();
    let from_v: Option<i64> = qp.get("from").and_then(|s| s.parse().ok());
    let to_v: Option<i64> = qp.get("to").and_then(|s| s.parse().ok());
    let mut sql = String::from("SELECT r.*, t.code AS task_code, t.title AS task_title, t.status AS task_status, t.requester_id AS requester_id, t.requester_name AS requester_name, t.group_id AS task_group_id, t.schedule_id AS schedule_id, COALESCE(sc.name,'') AS schedule_name FROM runs r JOIN tasks t ON t.id=r.task_id LEFT JOIN schedules sc ON sc.id=t.schedule_id WHERE 1=1");
    let gid_bind: Option<String> = if gid == "all" { None } else { Some(gid.clone()) };
    let role_bind: Option<String> = if role.is_empty() { None } else { Some(role.clone()) };
    let exec_bind: Option<String> = if executor.is_empty() { None } else { Some(executor.clone()) };
    let model_bind: Option<String> = if model.is_empty() { None } else if model == "__none__" { Some("__none__".to_string()) } else { Some(model.trim().to_string()) };
    let req_bind: Option<String> = if requester.is_empty() { None } else { Some(requester.clone()) };
    let task_upper: Option<String> = if task.is_empty() { None } else { Some(task.to_uppercase()) };
    let task_bind: Option<String> = if task.is_empty() { None } else { Some(task.clone()) };
    let mut params: Vec<&dyn rusqlite::ToSql> = vec![];
    if let Some(g) = &gid_bind { sql.push_str(" AND t.group_id=?"); params.push(g); }
    if let Some(f) = &from_v { sql.push_str(" AND r.started_at >= ?"); params.push(f); }
    if let Some(t) = &to_v { sql.push_str(" AND r.started_at <= ?"); params.push(t); }
    if let Some(r) = &role_bind { sql.push_str(" AND r.role=?"); params.push(r); }
    if let Some(e) = &exec_bind { sql.push_str(" AND COALESCE(r.executor, 'dsh-acp')=?"); params.push(e); }
    if let Some(m) = &model_bind {
        if m == "__none__" { sql.push_str(" AND TRIM(COALESCE(r.model,''))=''"); }
        else { sql.push_str(" AND TRIM(COALESCE(r.model,''))=?"); params.push(m); }
    }
    if let Some(r) = &req_bind { sql.push_str(" AND (t.requester_id=? OR t.requester_name=?)"); params.push(r); params.push(r); }
    if let Some(c) = &task_upper { sql.push_str(" AND (t.code=? OR t.id=?)"); params.push(c); params.push(task_bind.as_ref().unwrap()); }
    sql.push_str(" ORDER BY r.started_at");
    let runs = q(&conn, &sql, &params);

    let mut totals = sum_usage(&runs);
    let mut task_ids: HashSet<String> = HashSet::new();
    for r in &runs { task_ids.insert(get_value_str(r, "task_id").to_string()); }
    if let Some(o) = totals.as_object_mut() { o.insert("tasks".into(), json!(task_ids.len())); }

    // by day (Asia/Shanghai)
    let by_day: Vec<Value> = grouped_usage(&runs, |r| shanghai_date(r.get("started_at").and_then(|v| v.as_i64()).unwrap_or(0))).into_iter().map(|(k, mut u)| { if let Some(o) = u.as_object_mut() { o.insert("date".into(), json!(k)); } u }).collect();

    // by role
    let mut by_role: Vec<Value> = vec![];
    for role_id in ["builder", "reviewer", "tester"] {
        let rr: Vec<Value> = runs.iter().filter(|r| get_value_str(r, "role") == role_id).cloned().collect();
        let mut u = sum_usage(&rr); if let Some(o) = u.as_object_mut() { o.insert("role".into(), json!(role_id)); }
        by_role.push(u);
    }

    // by executor
    let by_executor: Vec<Value> = grouped_usage(&runs, |r| { let e = get_value_str(r, "executor"); if e.is_empty() { "dsh-acp".into() } else { e.to_string() } }).into_iter().map(|(k, mut u)| { if let Some(o) = u.as_object_mut() { o.insert("executor".into(), json!(k)); } u }).collect();

    // by model (empty model -> "__none__"; sorted by total tokens desc)
    let mut by_model: Vec<Value> = grouped_usage(&runs, |r| { let m = get_value_str(r, "model").trim().to_string(); if m.is_empty() { "__none__".into() } else { m } }).into_iter().map(|(k, mut u)| {
        if let Some(o) = u.as_object_mut() {
            let none = k == "__none__";
            o.insert("model".into(), json!(if none { "" } else { k.as_str() }));
            o.insert("label".into(), json!(if none { "未指定模型".to_string() } else { usage_model_label(&k) }));
        }
        u
    }).collect();
    by_model.sort_by(|a, b| b.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0).cmp(&a.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0)));

    // by requester (task creator)
    let mut req_names: HashMap<String, String> = HashMap::new();
    for r in &runs {
        let rid = get_value_str(r, "requester_id");
        let rn = get_value_str(r, "requester_name");
        let entry = req_names.entry(rid.to_string()).or_insert_with(|| rn.to_string());
        if entry.is_empty() { if !rn.is_empty() { *entry = rn.to_string(); } }
    }
    let by_requester: Vec<Value> = grouped_usage(&runs, |r| get_value_str(r, "requester_id").to_string()).into_iter().map(|(k, mut u)| {
        let name = req_names.get(&k).cloned().filter(|x| !x.is_empty()).unwrap_or_else(|| if k.is_empty() { "未知".into() } else { k.clone() });
        if let Some(o) = u.as_object_mut() { o.insert("requester_id".into(), json!(k)); o.insert("requester_name".into(), json!(name)); }
        u
    }).collect();

    // by task
    let mut by_task: Vec<Value> = grouped_usage(&runs, |r| get_value_str(r, "task_id").to_string()).into_iter().map(|(k, mut u)| {
        let first = runs.iter().find(|r| get_value_str(r, "task_id") == k);
        if let Some(o) = u.as_object_mut() {
            o.insert("task_id".into(), json!(k));
            if let Some(f) = first {
                if !get_value_str(f, "schedule_id").is_empty() {
                    // Scheduled runs are execution records, not task cards: display the
                    // schedule name instead of the hidden internal task code.
                    let sname = get_value_str(f, "schedule_name");
                    o.insert("code".into(), json!("定时任务"));
                    o.insert("title".into(), json!(if sname.is_empty() { "定时任务执行".to_string() } else { sname.to_string() }));
                    o.insert("status".into(), json!("scheduled"));
                    o.insert("isSchedule".into(), json!(true));
                } else {
                    o.insert("code".into(), json!(get_value_str(f, "task_code")));
                    o.insert("title".into(), json!(get_value_str(f, "task_title")));
                    o.insert("status".into(), json!(get_value_str(f, "task_status")));
                    o.insert("requester_name".into(), json!(get_value_str(f, "requester_name")));
                }
            }
        }
        u
    }).collect();
    by_task.sort_by(|a, b| b.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0).cmp(&a.get("totalTokens").and_then(|v| v.as_i64()).unwrap_or(0)));

    // options for filters (whole group, not restricted by current filters)
    let opt_tasks: Vec<Value> = if gid == "all" { q(&conn, "SELECT code, title, status, requester_id, requester_name FROM tasks WHERE COALESCE(schedule_id,'')='' ORDER BY created_at DESC LIMIT 200", &[]) } else { q(&conn, "SELECT code, title, status, requester_id, requester_name FROM tasks WHERE group_id=? AND COALESCE(schedule_id,'')='' ORDER BY created_at DESC LIMIT 200", &[&gid]) };
    let mut requesters: Vec<(String, String)> = vec![];
    for t in &opt_tasks { let rid = get_value_str(t, "requester_id").to_string(); let rn = get_value_str(t, "requester_name").to_string(); if requesters.iter().all(|(id, _)| id != &rid) { requesters.push((rid, rn)); } }
    let fallback = state.cfg.owner_name.as_str();
    let requesters_json: Vec<Value> = requesters.into_iter().map(|(id, name)| json!({"id": id, "name": if name.is_empty() { fallback } else { name.as_str() }})).collect();
    let executors_present: HashSet<String> = q(&conn, "SELECT DISTINCT COALESCE(executor,'dsh-acp') AS e FROM runs", &[]).iter().map(|r| get_value_str(r, "executor").to_string()).collect();
    let model_rows: Vec<Value> = if gid == "all" {
        q(&conn, "SELECT TRIM(COALESCE(r.model,'')) AS m, COUNT(*) AS runs, COALESCE(SUM(r.total_tokens),0) AS tokens FROM runs r GROUP BY 1 ORDER BY tokens DESC, runs DESC", &[])
    } else {
        q(&conn, "SELECT TRIM(COALESCE(r.model,'')) AS m, COUNT(*) AS runs, COALESCE(SUM(r.total_tokens),0) AS tokens FROM runs r JOIN tasks t ON t.id=r.task_id WHERE t.group_id=? GROUP BY 1 ORDER BY tokens DESC, runs DESC", &[&gid])
    };
    let mut models_json: Vec<Value> = model_rows.iter().filter(|r| !get_value_str(r, "m").is_empty())
        .map(|r| json!({"id": get_value_str(r, "m"), "label": usage_model_label(get_value_str(r, "m")), "runs": r.get("runs"), "totalTokens": r.get("tokens")})).collect();
    if let Some(none_row) = model_rows.iter().find(|r| get_value_str(r, "m").is_empty()) {
        models_json.push(json!({"id": "__none__", "label": "未指定模型", "runs": none_row.get("runs"), "totalTokens": none_row.get("tokens")}));
    }

    Json(json!({
        "groupId": gid,
        "filters": {"from": from_v, "to": to_v, "role": role, "executor": executor, "model": model, "requester": requester, "task": task, "timezone": "Asia/Shanghai"},
        "totals": totals,
        "byDay": by_day, "byRole": by_role, "byExecutor": by_executor, "byModel": by_model, "byRequester": by_requester, "byTask": by_task,
        "options": {
            "roles": ["builder", "reviewer", "tester"],
            "executors": executors_json(),
            "presentExecutors": executors_present,
            "models": models_json,
            "requesters": requesters_json,
            "tasks": opt_tasks.iter().map(|t| json!({"code": get_value_str(t, "code"), "title": get_value_str(t, "title"), "status": get_value_str(t, "status")})).collect::<Vec<_>>(),
        },
        "generatedAt": now_ms(),
    }))
}

async fn api_tasks(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    // Archived tasks are hidden from the regular task list by default; the dedicated
    // archived list calls `?archived=1` (or legacy `?status=archived`). `includeArchived=1`
    // remains available for diagnostics/export use-cases.
    let truthy = |k: &str| qp.get(k).map(|v| matches!(v.as_str(), "1" | "true" | "yes")).unwrap_or(false);
    let archived_only = truthy("archived") || qp.get("status").map(|v| v == "archived").unwrap_or(false);
    let include_archived = archived_only || truthy("includeArchived") || truthy("include_archived");
    let order = "ORDER BY CASE status WHEN 'building' THEN 1 WHEN 'reviewing' THEN 2 WHEN 'testing' THEN 3 WHEN 'queued' THEN 4 WHEN 'needs_input' THEN 5 WHEN 'awaiting_signoff' THEN 6 WHEN 'failed' THEN 7 WHEN 'done' THEN 8 WHEN 'archived' THEN 9 ELSE 10 END, updated_at DESC";
    let archived_count: usize = if gid == "all" {
        q1(&conn, "SELECT COUNT(*) AS n FROM tasks WHERE status='archived' AND COALESCE(schedule_id,'')=''", &[]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0) as usize
    } else {
        q1(&conn, "SELECT COUNT(*) AS n FROM tasks WHERE group_id=? AND status='archived' AND COALESCE(schedule_id,'')=''", &[&gid]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0) as usize
    };
    let rows: Vec<Value> = if archived_only {
        if gid == "all" {
            q(&conn, &format!("SELECT * FROM tasks WHERE status='archived' AND COALESCE(schedule_id,'')='' {}", order), &[])
        } else {
            q(&conn, &format!("SELECT * FROM tasks WHERE group_id=? AND status='archived' AND COALESCE(schedule_id,'')='' {}", order), &[&gid])
        }
    } else if include_archived {
        if gid == "all" { q(&conn, &format!("SELECT * FROM tasks WHERE COALESCE(schedule_id,'')='' {}", order), &[]) }
        else { q(&conn, &format!("SELECT * FROM tasks WHERE group_id=? AND COALESCE(schedule_id,'')='' {}", order), &[&gid]) }
    } else if gid == "all" {
        q(&conn, &format!("SELECT * FROM tasks WHERE status!='archived' AND COALESCE(schedule_id,'')='' {}", order), &[])
    } else {
        q(&conn, &format!("SELECT * FROM tasks WHERE group_id=? AND status!='archived' AND COALESCE(schedule_id,'')='' {}", order), &[&gid])
    };
    let tasks: Vec<Value> = rows.iter().map(|t| task_card(&conn, t)).collect();
    let count = |f: fn(&str) -> bool| rows.iter().filter(|t| f(get_value_str(t, "status"))).count();
    Json(json!({"tasks": tasks, "archivedOnly": archived_only, "counts": {"total": rows.len(), "active": count(|s| ["building","reviewing","testing","queued"].contains(&s)), "awaiting_signoff": count(|s| s == "awaiting_signoff"), "done": count(|s| s == "done"), "failed": count(|s| s == "failed"), "archived": archived_count}}))
}

async fn api_running(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let order = "ORDER BY CASE status WHEN 'building' THEN 1 WHEN 'reviewing' THEN 2 WHEN 'testing' THEN 3 WHEN 'queued' THEN 4 ELSE 9 END, updated_at DESC";
    let rows = if gid == "all" {
        q(&conn, &format!("SELECT * FROM tasks WHERE COALESCE(schedule_id,'')='' AND status IN ('queued','building','reviewing','testing') {}", order), &[])
    } else {
        q(&conn, &format!("SELECT * FROM tasks WHERE COALESCE(schedule_id,'')='' AND group_id=? AND status IN ('queued','building','reviewing','testing') {}", order), &[&gid])
    };
    let tasks: Vec<Value> = rows.iter().map(|t| task_card(&conn, t)).collect();
    let schedule_runs = schedules::running_schedule_runs(&conn, &gid);
    Json(json!({"tasks": tasks, "total": tasks.len(), "scheduleRuns": schedule_runs, "scheduleTotal": schedule_runs.len(), "now": now_ms()}))
}

async fn api_task_detail(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let Some(mut d) = get_task_detail(&conn, &id) else { return Err(ApiError::not_found("任务不存在")); };
    let task = d.get("task").cloned().unwrap_or(Value::Null);
    if task_group_id(&task) != gid { return Err(ApiError::not_found("任务不存在")); }
    let tid = task_id(&task);
    let main = active_main_session(&conn, Some(&gid));
    let main_handoffs = q(&conn, "SELECT * FROM handoffs WHERE role='main' AND (group_id=? OR (group_id IS NULL AND ?='default')) ORDER BY created_at DESC LIMIT 10", &[&gid, &gid]);
    let settings = get_settings(&conn, &state.cfg);
    let repos = resolve_task_repos(&conn, &task);
    let role_configs = list_role_configs(&conn, &gid);
    let card = task_card(&conn, &task);
    let mut labels = Map::new();
    for st in ["queued","building","reviewing","testing","awaiting_signoff","needs_input","done","failed","cancelled","archived"] { labels.insert(st.into(), json!(routing::status_label(st))); }
    let run_list_for_usage = d.get("runs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let wf_spec = workflows::workflow_for_task(&conn, &state.cfg, &task);
    let stage_view = crate::stage_engine::stage_engine_view(&conn, &tid);
    let proj_snap = crate::projects::snapshot_of_task(&task);
    let project_list = crate::projects::list_projects(&conn, &gid);
    if let Some(o) = d.as_object_mut() {
        o.insert("project".into(), proj_snap);
        o.insert("projects".into(), json!(project_list));
        o.insert("stageEngine".into(), stage_view);
        o.insert("task".into(), card); o.insert("workflowSpec".into(), wf_spec); o.insert("mainSession".into(), main.unwrap_or(Value::Null)); o.insert("mainHandoffs".into(), json!(main_handoffs));
        o.insert("settings".into(), json!(settings));
        o.insert("repos".into(), json!(repos)); o.insert("roleConfigs".into(), json!(role_configs)); o.insert("labels".into(), Value::Object(labels));
        o.insert("workflows".into(), json!(workflows::list_workflows(&conn, &state.cfg, &gid)));
        o.insert("taskUsage".into(), sum_usage(&run_list_for_usage));
    }
    let _ = tid;
    drop(conn);
    if let Ok(vs) = verify::task_verify_state(&state, &id) { if let Some(o) = d.as_object_mut() { o.insert("verify".into(), vs); } }
    Ok(Json(d))
}

async fn api_task_stages(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let Some(task) = get_task(&conn, &id) else { return Err(ApiError::not_found("任务不存在")); };
    if task_group_id(&task) != gid { return Err(ApiError::not_found("任务不存在")); }
    let tid = task_id(&task);
    let mut v = crate::stage_engine::stage_engine_view(&conn, &tid);
    v["taskId"] = json!(tid);
    v["workflow"] = json!(get_value_str(&task, "workflow"));
    Ok(Json(v))
}

async fn api_create_task(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let prompt = body.get("prompt").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if prompt.is_empty() { return Err(ApiError::bad("请输入任务内容")); }
    let title = body.get("title").and_then(|v| v.as_str()).map(|x| x.to_string());
    let notify = body.get("notify").and_then(|v| v.as_bool()).unwrap_or(true);
    let repo_ids: Option<Vec<String>> = body.get("repoIds").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect());
    let workflow = body.get("workflow").and_then(|v| v.as_str()).map(|x| x.to_string());
    let project_id = body.get("projectId").or_else(|| body.get("project_id")).and_then(|v| v.as_str()).map(|x| x.to_string());
    // Optional `?group=<id|slug>` lets callers create a task in an explicit workspace (used by
    // automation / verification); omitted or `active` keeps the default active-workspace behavior.
    let target_group = qp.get("group").map(|g| g.trim().to_string()).filter(|g| !g.is_empty() && g != "active");
    let task = match target_group.as_deref() {
        Some(g) => routing::create_task_from_panel_in_group(&state, &prompt, title.as_deref(), notify, repo_ids.as_ref(), workflow.as_deref(), project_id.as_deref(), Some(g)).await.map_err(ApiError::from)?,
        None => routing::create_task_from_panel(&state, &prompt, title.as_deref(), notify, repo_ids.as_ref(), workflow.as_deref(), project_id.as_deref()).await.map_err(ApiError::from)?,
    };
    let conn = state.db.lock().unwrap();
    let card = task_card(&conn, &task);
    Ok(Json(json!({"task": card})))
}

async fn api_task_deploy_confirm(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    { let conn = state.db.lock().unwrap();
      let task = get_task(&conn, &id).ok_or_else(|| ApiError::not_found("任务不存在"))?;
      if task_group_id(&task) != gid { return Err(ApiError::not_found("任务不存在")); }
      ensure_task_editable(&task)?;
    }
    let r = crate::stage_engine::confirm_deploy(&state, &id, &body).map_err(ApiError::bad)?;
    let conn = state.db.lock().unwrap();
    let task = r.get("task").cloned().unwrap_or(Value::Null);
    Ok(Json(json!({"task": task_card(&conn, &task), "deploy": r.get("deploy").cloned().unwrap_or(Value::Null)})))
}
async fn api_task_verify(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    verify::task_verify_state(&state, &id).map(Json).map_err(ApiError::from)
}

async fn api_task_verify_env_start(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_write_guard(&state, &id, &qp)?;
    let env = verify::start_env(&state, &id).await.map_err(ApiError::from)?;
    Ok(Json(json!({"env": env})))
}

async fn api_task_verify_env_get(State(state): State<Arc<AppState>>, Path((id, env_id)): Path<(String, String)>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    verify::get_env(&state, &id, &env_id).map(|e| Json(json!({"env": e}))).map_err(ApiError::from)
}

async fn api_task_verify_env_stop(State(state): State<Arc<AppState>>, Path((id, env_id)): Path<(String, String)>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_write_guard(&state, &id, &qp)?;
    let env = verify::stop_env(&state, &id, &env_id).await.map_err(ApiError::from)?;
    Ok(Json(json!({"env": env})))
}

async fn api_task_verify_env_logs(State(state): State<Arc<AppState>>, Path((id, env_id)): Path<(String, String)>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    let service = qp.get("service").map(|s| s.as_str());
    let tail = qp.get("tail").and_then(|v| v.parse::<usize>().ok()).unwrap_or(200);
    verify::env_logs(&state, &id, &env_id, service, tail).map(Json).map_err(ApiError::from)
}

async fn api_task_verify_run(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    verify_task_write_guard(&state, &id, &qp)?;
    let run = verify::start_run(&state, &id, &body).map_err(ApiError::from)?;
    Ok(Json(json!({"run": run})))
}

async fn api_task_verify_run_get(State(state): State<Arc<AppState>>, Path((id, run_id)): Path<(String, String)>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    verify::get_run(&state, &id, &run_id).map(|r| Json(json!({"run": r}))).map_err(ApiError::from)
}

async fn api_task_verify_run_log(State(state): State<Arc<AppState>>, Path((id, run_id)): Path<(String, String)>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    let tail = qp.get("tail").and_then(|v| v.parse::<usize>().ok()).unwrap_or(200);
    verify::run_log(&state, &id, &run_id, tail).map(Json).map_err(ApiError::from)
}

async fn api_task_subagent(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    verify_task_write_guard(&state, &id, &qp)?;
    let r = pipeline::run_subagent(&state, &id, &body).await.map_err(ApiError::from)?;
    Ok(Json(r))
}

async fn api_task_action(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let payload = body.as_object().cloned().unwrap_or_default();
    let r = routing::handle_panel_action(&state, &id, action, &payload).await.map_err(ApiError::from)?;
    Ok(Json(r))
}

/// Dedicated archive endpoint (also available as `POST /api/tasks/{id}/actions` with
/// `{"action":"archive"}`). Archiving is idempotent; archived tasks reject all other mutations.
async fn api_task_archive(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    verify_task_guard(&state, &id, &qp)?;
    let task = crate::pipeline::archive_task(&state, &id).await.map_err(ApiError::from)?;
    let conn = state.db.lock().unwrap();
    Ok(Json(json!({"ok": true, "task": task_card(&conn, &task)})))
}

async fn api_artifact(State(state): State<Arc<AppState>>, Path((id, aid)): Path<(String, String)>, Query(qp): Query<HashMap<String, String>>) -> Response {
    let gid = active_gid(&state, &qp);
    let (task, art) = {
        let conn = state.db.lock().unwrap();
        let Some(task) = get_task(&conn, &id) else { return (StatusCode::NOT_FOUND, Json(json!({"error": "任务不存在"}))).into_response(); };
        if task_group_id(&task) != gid { return (StatusCode::NOT_FOUND, Json(json!({"error": "任务不存在"}))).into_response(); }
        let Some(art) = q1(&conn, "SELECT * FROM artifacts WHERE id=? AND task_id=?", &[&aid, &task_id(&task)]) else { return (StatusCode::NOT_FOUND, Json(json!({"error": "产物不存在"}))).into_response(); };
        (task, art)
    };
    let workspace = std::path::PathBuf::from(get_value_str(&task, "workspace"));
    let abs = workspace.join(get_value_str(&art, "path"));
    let canon_ws = workspace.canonicalize().unwrap_or(workspace.clone());
    let canon = abs.canonicalize().unwrap_or(abs.clone());
    if !canon.starts_with(&canon_ws) { return (StatusCode::BAD_REQUEST, Json(json!({"error": "非法路径"}))).into_response(); }
    if !canon.exists() { return (StatusCode::NOT_FOUND, Json(json!({"error": "文件已不存在"}))).into_response(); }
    let name = get_value_str(&art, "name").to_string();
    if qp.get("download").map(|x| x == "1").unwrap_or(false) {
        let bytes = std::fs::read(&canon).unwrap_or_default();
        let disp = format!("attachment; filename*=UTF-8''{}", urlencoding::encode(&name));
        return Response::builder().status(200).header(header::CONTENT_TYPE, "application/octet-stream").header(header::CONTENT_DISPOSITION, disp).body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let kind = get_value_str(&art, "kind").to_string();
    let ext = std::path::Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    // Raw inline fetch for browser-side viewers (PDF.js, docx/xlsx/pptx parsers).
    // Unlike `download=1` this keeps Content-Disposition inline and labels the MIME type.
    if qp.get("raw").map(|x| x == "1").unwrap_or(false) {
        let bytes = std::fs::read(&canon).unwrap_or_default();
        let ct = match ext.as_str() {
            "pdf" => "application/pdf",
            "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "xls" => "application/vnd.ms-excel",
            "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "html" | "htm" => "text/html; charset=utf-8",
            "csv" => "text/csv; charset=utf-8",
            "tsv" => "text/tab-separated-values; charset=utf-8",
            "json" | "jsonc" => "application/json; charset=utf-8",
            "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "gif" => "image/gif", "webp" => "image/webp", "svg" => "image/svg+xml",
            _ => "application/octet-stream",
        };
        return Response::builder().status(200).header(header::CONTENT_TYPE, ct).header(header::CONTENT_DISPOSITION, "inline").body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    if kind == "image" {
        let bytes = std::fs::read(&canon).unwrap_or_default();
        let ct = match ext.as_str() { "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "gif" => "image/gif", "webp" => "image/webp", "svg" => "image/svg+xml", _ => "application/octet-stream" };
        return Response::builder().status(200).header(header::CONTENT_TYPE, ct).body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    if ["md","txt","json","jsonc","csv","tsv","html","htm","xml","yaml","yml","toml","drawio","dio","js","mjs","cjs","ts","tsx","jsx","py","sh","css","log","sql","go","rs"].contains(&ext.as_str()) || kind == "code" || kind == "markdown" || kind == "text" || kind == "json" || kind == "yaml" || kind == "toml" || kind == "drawio" || kind == "csv" || kind == "tsv" {
        let max = 400_000usize;
        let st_size = std::fs::metadata(&canon).map(|m| m.len() as i64).unwrap_or(0);
        let raw = std::fs::read(&canon).unwrap_or_default();
        let truncated = raw.len() > max;
        let content = String::from_utf8_lossy(&raw[..raw.len().min(max)]).to_string();
        return (StatusCode::OK, Json(json!({"artifact": art, "content": content, "truncated": truncated, "size": st_size}))).into_response();
    }
    let size = std::fs::metadata(&canon).map(|m| m.len() as i64).unwrap_or(0);
    (StatusCode::OK, Json(json!({"artifact": art, "content": null, "note": "二进制文件请在本地下载查看", "size": size}))).into_response()
}

// ---------------------------------------------------------------------------
// Groups / capabilities
// ---------------------------------------------------------------------------
async fn api_groups(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    Json(json!({"groups": groups_json(&conn), "activeGroupId": active_group_id(&conn, &state.cfg), "activeGroup": active_group(&conn, &state.cfg).unwrap_or(Value::Null)}))
}
async fn api_group_create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let desc = body.get("description").and_then(|v| v.as_str()).unwrap_or("");
    let requested_slug = body.get("slug").and_then(|v| v.as_str()).map(|x| x.trim()).filter(|x| !x.is_empty());
    let conn = state.db.lock().unwrap();
    if let Some(slug) = requested_slug { validate_group_slug(&conn, slug, None)?; }
    let g = create_group(&conn, &state.cfg, name, desc).map_err(ApiError::from)?;
    if let Some(slug) = requested_slug {
        let gid = g.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut patch = Map::new(); patch.insert("slug".into(), json!(slug));
        let updated = update_group(&conn, &gid, &patch).map_err(ApiError::from)?;
        return Ok(Json(json!({"group": updated, "groups": groups_json(&conn), "activeGroupId": active_group_id(&conn, &state.cfg)})));
    }
    Ok(Json(json!({"group": g, "groups": groups_json(&conn), "activeGroupId": active_group_id(&conn, &state.cfg)})))
}
async fn api_group_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(body): Json<Value>) -> ApiResult {
    let g = {
        let conn = state.db.lock().unwrap();
        update_group(&conn, &id, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?
    };
    // Apply an updated 自动归档周期 immediately instead of waiting for the next hourly tick.
    let _ = pipeline::auto_archive_stale(&state, now_ms(), None);
    let conn = state.db.lock().unwrap();
    Ok(Json(json!({"group": g, "groups": groups_json(&conn)})))
}
async fn api_group_activate(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let g = set_active_group(&conn, &state.cfg, &id).map_err(ApiError::from)?;
    Ok(Json(json!({"group": g, "activeGroupId": active_group_id(&conn, &state.cfg)})))
}

/// Logo uploads arrive as a data URL (or `{data, mime}` base64) because the workbench
/// already speaks JSON everywhere. Keep the on-disk name versioned so `logoUrl` is a
/// stable cache-busted URL and replacing a logo is atomic from the browser's point of view.
fn decode_logo_upload(body: &Value) -> Result<(String, Vec<u8>), String> {
    let (mime, b64) = if let Some(du) = body.get("dataUrl").and_then(|v| v.as_str()) {
        let (head, payload) = du.split_once(',').ok_or("Logo 上传数据格式无效")?;
        let mime = head.trim_start_matches("data:").split(';').next().unwrap_or("").to_ascii_lowercase();
        if !head.contains(";base64") { return Err("Logo 上传数据需为 base64 编码".into()); }
        (mime, payload.to_string())
    } else if let Some(data) = body.get("data").and_then(|v| v.as_str()) {
        (body.get("mime").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase(), data.to_string())
    } else {
        return Err("请选择要上传的 Logo 图片".into());
    };
    let ext = match mime.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        _ => return Err("仅支持 PNG、JPG、WebP、GIF、SVG 格式的 Logo".into()),
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| "Logo 图片 base64 解码失败")?;
    if bytes.is_empty() { return Err("Logo 图片为空".into()); }
    if bytes.len() > 2 * 1024 * 1024 { return Err("Logo 图片不能超过 2 MB".into()); }
    let magic_ok = match ext {
        "png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "jpg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "svg" => {
            let text = std::str::from_utf8(&bytes).map_err(|_| "SVG 需为 UTF-8 文本")?;
            let low = text.to_ascii_lowercase();
            let has_script = low.contains("<script") || low.contains("<foreignobject") || low.contains("javascript:") || low.contains("<iframe") || low.contains("<embed") || low.contains("<object");
            let has_event = regex::Regex::new(r"(?i)\son[a-z]+\s*=").map(|r| r.is_match(text)).unwrap_or(true);
            if !low.contains("<svg") || has_script || has_event { return Err("SVG 含有不安全内容，请移除脚本/事件后再上传".into()); }
            true
        }
        _ => false,
    };
    if !magic_ok { return Err("文件内容与图片类型不匹配".into()); }
    Ok((ext.to_string(), bytes))
}

fn logo_content_type(filename: &str) -> &'static str {
    match filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png", "jpg" | "jpeg" => "image/jpeg", "webp" => "image/webp",
        "gif" => "image/gif", "svg" => "image/svg+xml", _ => "application/octet-stream",
    }
}

async fn api_group_logo_get(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let logo = {
        let conn = state.db.lock().unwrap();
        q1(&conn, "SELECT logo FROM groups WHERE id=?", &[&id]).and_then(|g| g.get("logo").and_then(|v| v.as_str()).map(|x| x.to_string())).filter(|x| !x.is_empty())
    };
    let Some(logo) = logo else { return (StatusCode::NOT_FOUND, Json(json!({"error": "该工作空间未上传 Logo"}))).into_response(); };
    if logo.contains('/') || logo.contains('\\') || logo.contains("..") { return (StatusCode::NOT_FOUND, Json(json!({"error": "Logo 不存在"}))).into_response(); }
    let path = state.cfg.data_dir.join("group-logos").join(&logo);
    let Ok(bytes) = std::fs::read(&path) else { return (StatusCode::NOT_FOUND, Json(json!({"error": "Logo 文件不存在"}))).into_response(); };
    let mut builder = Response::builder().status(200)
        .header(header::CONTENT_TYPE, logo_content_type(&logo))
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header("X-Content-Type-Options", "nosniff");
    if logo.ends_with(".svg") { builder = builder.header("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'; img-src data:"); }
    builder.body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn api_group_logo_upload(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(body): Json<Value>) -> ApiResult {
    let (ext, bytes) = decode_logo_upload(&body).map_err(ApiError::bad)?;
    let conn = state.db.lock().unwrap();
    let Some(g) = q1(&conn, "SELECT * FROM groups WHERE id=?", &[&id]) else { return Err(ApiError::not_found("工作空间不存在")); };
    let old = g.get("logo").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let dir = state.cfg.data_dir.join("group-logos");
    std::fs::create_dir_all(&dir).map_err(|e| ApiError::bad(format!("无法创建 Logo 目录：{}", e)))?;
    let safe_id: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_micros()).unwrap_or(0);
    let fname = format!("{}-{}.{}", safe_id, stamp, ext);
    std::fs::write(dir.join(&fname), &bytes).map_err(|e| ApiError::bad(format!("Logo 保存失败：{}", e)))?;
    conn.execute("UPDATE groups SET logo=?, updated_at=? WHERE id=?", rusqlite::params![fname, now_ms(), id]).map_err(|e| ApiError::bad(e.to_string()))?;
    if !old.is_empty() && old != fname { let _ = std::fs::remove_file(dir.join(&old)); }
    let g2 = q1(&conn, "SELECT * FROM groups WHERE id=?", &[&id]).map(decorate_group).unwrap_or(Value::Null);
    Ok(Json(json!({"group": g2, "groups": groups_json(&conn)})))
}

async fn api_group_logo_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let Some(g) = q1(&conn, "SELECT * FROM groups WHERE id=?", &[&id]) else { return Err(ApiError::not_found("工作空间不存在")); };
    let old = g.get("logo").and_then(|v| v.as_str()).unwrap_or("").to_string();
    conn.execute("UPDATE groups SET logo=NULL, updated_at=? WHERE id=?", rusqlite::params![now_ms(), id]).map_err(|e| ApiError::bad(e.to_string()))?;
    if !old.is_empty() && !old.contains('/') && !old.contains("..") { let _ = std::fs::remove_file(state.cfg.data_dir.join("group-logos").join(&old)); }
    let g2 = q1(&conn, "SELECT * FROM groups WHERE id=?", &[&id]).map(decorate_group).unwrap_or(Value::Null);
    Ok(Json(json!({"group": g2, "groups": groups_json(&conn)})))
}

async fn api_capabilities(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    Json(json!({
        "groupId": gid, "group": q1(&conn, "SELECT * FROM groups WHERE id=?", &[&gid]).unwrap_or(Value::Null), "groups": groups_json(&conn),
        "roles": list_role_configs(&conn, &gid), "executors": executors_json(), "mcp": list_mcp_servers(&conn, &gid, true),
        "skills": list_skills(&conn, &gid), "repos": list_repositories(&conn, &gid), "projects": crate::projects::list_projects(&conn, &gid),
        "runtime": {"skillsDir": state.cfg.runtime_skills_dir.to_string_lossy(), "mcpConfig": state.cfg.runtime_mcp_config.to_string_lossy()},
        "activeGroupId": active_group_id(&conn, &state.cfg),
    }))
}

async fn api_roles(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    Json(json!({"roles": list_role_configs(&conn, &gid), "executors": executors_json(), "groupId": gid}))
}
async fn api_role_update(State(state): State<Arc<AppState>>, Path(role): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let r = update_role_config(&conn, &gid, &role, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"role": r})))
}
async fn api_role_reset(State(state): State<Arc<AppState>>, Path(role): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let r = reset_role_config(&conn, &gid, &role).map_err(ApiError::from)?;
    Ok(Json(json!({"role": r})))
}

/// Preview what the Main Agent (LLM) decides for a message, without creating/mutating tasks.

async fn api_mcp(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    Json(json!({"servers": list_mcp_servers(&conn, &gid, true), "groupId": gid}))
}
async fn api_mcp_create(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let server = create_mcp_server(&conn, &gid, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"server": server, "servers": list_mcp_servers(&conn, &gid, true)})))
}
async fn api_mcp_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let server = update_mcp_server(&conn, &gid, &id, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"server": server, "servers": list_mcp_servers(&conn, &gid, true)})))
}
async fn api_mcp_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    delete_mcp_server(&conn, &gid, &id)?;
    Ok(Json(json!({"ok": true, "servers": list_mcp_servers(&conn, &gid, true)})))
}
async fn api_mcp_import(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let result = import_runtime_mcp(&conn, &state.cfg, &gid);
    Ok(Json(json!({"result": result, "servers": list_mcp_servers(&conn, &gid, true)})))
}

async fn api_browser_logins(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    let user_id = state.cfg.owner_username.as_str();
    Json(json!({"browserLogins": crate::browser_credentials::list_browser_logins(&conn, user_id), "userId": user_id, "userName": state.cfg.owner_name}))
}
async fn api_browser_login_create(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let user_id = state.cfg.owner_username.as_str();
    let login = crate::browser_credentials::create_browser_login(&conn, &state.cfg.data_dir, user_id, &body)?;
    let browser_logins = crate::browser_credentials::list_browser_logins(&conn, user_id);
    Ok(Json(json!({"login": login, "browserLogins": browser_logins})))
}
async fn api_browser_login_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let user_id = state.cfg.owner_username.as_str();
    let login = crate::browser_credentials::update_browser_login(&conn, &state.cfg.data_dir, user_id, &id, &body)?;
    let browser_logins = crate::browser_credentials::list_browser_logins(&conn, user_id);
    Ok(Json(json!({"login": login, "browserLogins": browser_logins})))
}
async fn api_browser_login_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let user_id = state.cfg.owner_username.as_str();
    crate::browser_credentials::delete_browser_login(&conn, &state.cfg.data_dir, user_id, &id)?;
    let browser_logins = crate::browser_credentials::list_browser_logins(&conn, user_id);
    Ok(Json(json!({"ok": true, "browserLogins": browser_logins})))
}
/// Probe a saved MCP server (by id) with the same handshake DSH ACP uses:
/// `server/discover` → `initialize` → `tools/list`. Never mutates config.
async fn api_mcp_test_saved(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let cfg = {
        let conn = state.db.lock().unwrap();
        let mut patch = Map::new();
        patch.insert("id".into(), json!(id));
        resolve_mcp_test_config(&conn, &gid, &patch)?
    };
    let result = mcp_probe::probe(&mcp_probe::ProbeConfig::from_value(&cfg)).await;
    Ok(Json(json!({"result": result, "serverId": id})))
}
/// Probe an unsaved MCP form config (or a saved one via body.id for masked secrets).
async fn api_mcp_test(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let cfg = {
        let conn = state.db.lock().unwrap();
        resolve_mcp_test_config(&conn, &gid, body.as_object().unwrap_or(&Map::new()))?
    };
    let result = mcp_probe::probe(&mcp_probe::ProbeConfig::from_value(&cfg)).await;
    Ok(Json(json!({"result": result})))
}

async fn api_skills(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    Json(json!({"skills": list_skills(&conn, &gid), "groupId": gid}))
}
async fn api_skill_get(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    get_skill(&conn, &gid, &id).map(|s| Json(json!({"skill": s}))).ok_or_else(|| ApiError::not_found("Skill 不存在"))
}
async fn api_skill_create(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let skill = create_skill(&conn, &gid, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"skill": skill, "skills": list_skills(&conn, &gid)})))
}
async fn api_skill_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let skill = update_skill(&conn, &gid, &id, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"skill": skill, "skills": list_skills(&conn, &gid)})))
}
async fn api_skill_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    delete_skill(&conn, &gid, &id);
    Ok(Json(json!({"ok": true, "skills": list_skills(&conn, &gid)})))
}
async fn api_skill_sync(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let result = sync_runtime_skills(&conn, &state.cfg, &gid);
    Ok(Json(json!({"result": result, "skills": list_skills(&conn, &gid)})))
}

async fn api_repos(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    Json(json!({"repos": list_repositories(&conn, &gid), "groupId": gid}))
}
async fn api_repo_create(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let repo = create_repository(&conn, &gid, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"repo": repo, "repos": list_repositories(&conn, &gid)})))
}
async fn api_repo_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    let repo = update_repository(&conn, &gid, &id, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::from)?;
    Ok(Json(json!({"repo": repo, "repos": list_repositories(&conn, &gid)})))
}
async fn api_repo_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp); let conn = state.db.lock().unwrap();
    delete_repository(&conn, &gid, &id);
    Ok(Json(json!({"ok": true, "repos": list_repositories(&conn, &gid)})))
}

// ---------------------------------------------------------------------------
// Projects (项目)
// ---------------------------------------------------------------------------
async fn api_projects(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    Json(json!({"projects": crate::projects::list_projects(&conn, &gid), "groupId": gid}))
}
async fn api_project_create(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    let project = crate::projects::create_project(&conn, &gid, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::bad)?;
    Ok(Json(json!({"project": project, "projects": crate::projects::list_projects(&conn, &gid)})))
}
async fn api_project_update(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    let project = crate::projects::update_project(&conn, &gid, &id, body.as_object().unwrap_or(&Map::new())).map_err(ApiError::bad)?;
    Ok(Json(json!({"project": project, "projects": crate::projects::list_projects(&conn, &gid)})))
}
async fn api_project_delete(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = group_id(&state, &qp);
    let conn = state.db.lock().unwrap();
    crate::projects::delete_project(&conn, &gid, &id).map_err(ApiError::bad)?;
    Ok(Json(json!({"ok": true, "projects": crate::projects::list_projects(&conn, &gid)})))
}
async fn api_task_set_project(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, &id).ok_or_else(|| ApiError::not_found("任务不存在"))?;
    if task_group_id(&task) != gid { return Err(ApiError::not_found("任务不存在")); }
    ensure_task_editable(&task)?;
    let tid = task_id(&task);
    let pid = body.get("projectId").or_else(|| body.get("project_id")).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if pid.is_empty() {
        let _ = conn.execute("UPDATE tasks SET project_id=NULL, project_source='unassigned', project_snapshot=NULL, updated_at=? WHERE id=?", rusqlite::params![now_ms(), tid]);
        add_event(&conn, &tid, "project_changed", "取消项目归属", None);
    } else {
        let p = crate::projects::get_project(&conn, &gid, &pid).ok_or_else(|| ApiError::bad("项目不存在"))?;
        crate::projects::apply_project_to_task(&conn, &tid, &p, "manual").map_err(ApiError::bad)?;
        add_event(&conn, &tid, "project_changed", &format!("任务归属项目：{}（手动指定）", get_value_str(&p, "name")), Some(json!({"projectId": pid, "project": get_value_str(&p, "name"), "source": "manual", "e2eMode": get_value_str(&p, "e2eMode")})));
    }
    let fresh = get_task(&conn, &tid).unwrap_or(task);
    Ok(Json(json!({"task": task_card(&conn, &fresh), "project": crate::projects::snapshot_of_task(&fresh)})))
}

async fn api_task_set_workflow(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>, Json(body): Json<Value>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    {
        let conn = state.db.lock().unwrap();
        let task = get_task(&conn, &id).ok_or_else(|| ApiError::not_found("任务不存在"))?;
        if task_group_id(&task) != gid { return Err(ApiError::not_found("任务不存在")); }
        ensure_task_editable(&task)?;
    }
    let workflow = body.get("workflow").or_else(|| body.get("workflowId")).and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
    if workflow.is_empty() { return Err(ApiError::bad("请指定任务类型")); }
    let task = crate::pipeline::change_task_workflow(&state, &id, &workflow).await.map_err(ApiError::bad)?;
    let conn = state.db.lock().unwrap();
    Ok(Json(json!({"task": task_card(&conn, &task)})))
}

async fn api_trace(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let Some(mut run) = q1(&conn, "SELECT * FROM runs WHERE id=?", &[&id]) else { return Err(ApiError::not_found("运行记录不存在")); };
    let Some(task) = get_task(&conn, get_value_str(&run, "task_id")) else { return Err(ApiError::not_found("运行记录不存在")); };
    if task_group_id(&task) != gid { return Err(ApiError::not_found("运行记录不存在")); }
    let meta = run.get("meta").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null);
    run["meta"] = meta;
    if let Some(o) = run.as_object_mut() {
        o.insert("task_code".into(), json!(get_value_str(&task, "code")));
        o.insert("task_title".into(), json!(get_value_str(&task, "title")));
        o.insert("requester_name".into(), json!(get_value_str(&task, "requester_name")));
        o.insert("schedule_id".into(), task.get("schedule_id").cloned().unwrap_or(Value::Null));
    }
    let events = q(&conn, "SELECT * FROM run_events WHERE run_id=? ORDER BY seq, id", &[&id]);
    Ok(Json(json!({"run": run, "events": events})))
}

// ---------------------------------------------------------------------------
// Conversations / sessions / settings
// ---------------------------------------------------------------------------



async fn api_sessions(State(state): State<Arc<AppState>>, Query(qp): Query<HashMap<String, String>>) -> Json<Value> {
    let gid = active_gid(&state, &qp); let conn = state.db.lock().unwrap();
    let sessions: Vec<Value> = if gid == "all" { q(&conn, "SELECT s.*, t.code AS task_code, t.title AS task_title FROM sessions s LEFT JOIN tasks t ON t.id=s.task_id WHERE t.id IS NULL OR COALESCE(t.schedule_id,'')='' ORDER BY s.created_at DESC", &[]) } else { q(&conn, "SELECT s.*, t.code AS task_code, t.title AS task_title FROM sessions s LEFT JOIN tasks t ON t.id=s.task_id WHERE (s.kind='main' OR t.group_id=?) AND (t.id IS NULL OR COALESCE(t.schedule_id,'')='') ORDER BY s.created_at DESC", &[&gid]) };
    let handoffs = if gid == "all" { q(&conn, "SELECT h.*, t.code AS task_code FROM handoffs h LEFT JOIN tasks t ON t.id=h.task_id WHERE t.id IS NULL OR COALESCE(t.schedule_id,'')='' ORDER BY h.created_at DESC LIMIT 40", &[]) } else { q(&conn, "SELECT h.*, t.code AS task_code FROM handoffs h LEFT JOIN tasks t ON t.id=h.task_id WHERE COALESCE(h.group_id, t.group_id, 'default')=? AND (t.id IS NULL OR COALESCE(t.schedule_id,'')='') ORDER BY h.created_at DESC LIMIT 40", &[&gid]) };
    let runs = if gid == "all" { q(&conn, "SELECT r.id, r.task_id, r.role, r.status, r.context_pct, r.started_at, r.ended_at FROM runs r JOIN tasks t ON t.id=r.task_id WHERE COALESCE(t.schedule_id,'')='' ORDER BY r.started_at DESC LIMIT 60", &[]) } else { q(&conn, "SELECT r.id, r.task_id, r.role, r.status, r.context_pct, r.started_at, r.ended_at FROM runs r JOIN tasks t ON t.id=r.task_id WHERE t.group_id=? AND COALESCE(t.schedule_id,'')='' ORDER BY r.started_at DESC LIMIT 60", &[&gid]) };
    let main: Vec<Value> = if gid == "all" { q(&conn, "SELECT * FROM sessions WHERE kind='main' ORDER BY created_at DESC", &[]) } else { q(&conn, "SELECT * FROM sessions WHERE kind='main' AND (group_id=? OR (group_id IS NULL AND ?='default')) ORDER BY created_at DESC", &[&gid, &gid]) };
    let task_sessions: Vec<Value> = sessions.iter().filter(|s| get_value_str(s, "kind") == "task").cloned().collect();
    let agent_sessions: Vec<Value> = sessions.iter().filter(|s| get_value_str(s, "kind") == "agent").cloned().collect();
    Json(json!({"main": main, "taskSessions": task_sessions, "agentSessions": agent_sessions, "handoffs": handoffs, "runs": runs, "groups": groups_json(&conn), "activeGroupId": active_group_id(&conn, &state.cfg), "settings": get_settings(&conn, &state.cfg)}))
}

/// Full detail for one Session (main / task / agent): every session column plus handoff
/// records, runs (agent), the group's main-session chain and stats.
async fn api_session_detail(State(state): State<Arc<AppState>>, Path(id): Path<String>, Query(qp): Query<HashMap<String, String>>) -> ApiResult {
    let gid = active_gid(&state, &qp);
    let conn = state.db.lock().unwrap();
    let Some(mut sess) = q1(&conn, "SELECT * FROM sessions WHERE id=?", &[&id]) else { return Err(ApiError::not_found("会话不存在")); };
    let task = sess.get("task_id").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).and_then(|tid| q1(&conn, "SELECT * FROM tasks WHERE id=?", &[&tid]));
    let sgid = { let g = get_value_str(&sess, "group_id").to_string(); if g.is_empty() { task.as_ref().map(|t| get_value_str(t, "group_id").to_string()).unwrap_or_default() } else { g } };
    let sgid_eff = if sgid.is_empty() { "default".to_string() } else { sgid };
    if gid != "all" && sgid_eff != gid { return Err(ApiError::not_found("会话不存在")); }
    let group = q1(&conn, "SELECT id, name, slug, task_prefix FROM groups WHERE id=?", &[&sgid_eff]).unwrap_or(Value::Null);
    let kind = get_value_str(&sess, "kind").to_string();
    let role = { let r = get_value_str(&sess, "role").to_string(); if r.is_empty() && kind == "main" { "main".to_string() } else { r } };
    let task_code = task.as_ref().map(|t| get_value_str(t, "code").to_string()).unwrap_or_default();
    let task_title = task.as_ref().map(|t| get_value_str(t, "title").to_string()).unwrap_or_default();
    let handoffs = q(&conn, "SELECT h.*, t.code AS task_code, t.title AS task_title FROM handoffs h LEFT JOIN tasks t ON t.id=h.task_id WHERE h.from_session_id=? OR h.to_session_id=? ORDER BY h.created_at DESC", &[&id, &id]);
    let routing: Vec<Value> = vec![];
    let runs = if kind != "main" {
        q(&conn, "SELECT id, task_id, role, status, input_kind, started_at, ended_at, context_pct, executor, model, error, stop_reason, substr(COALESCE(prompt,''),1,1200) AS prompt_preview, substr(COALESCE(output,''),1,4000) AS output_preview FROM runs WHERE session_id=? ORDER BY started_at DESC", &[&id])
    } else { vec![] };
    let chain = if kind == "main" {
        q(&conn, "SELECT id, status, context_pct, created_at, last_active_at, handoff_from, handoff_reason FROM sessions WHERE kind='main' AND (group_id=? OR (group_id IS NULL AND ?='default')) ORDER BY created_at", &[&sgid_eff, &sgid_eff])
    } else { vec![] };
    let role_runtime = if kind == "main" {
        let rc = crate::resources::get_role_config(&conn, &sgid_eff, "main");
        json!({"executor": get_value_str(&rc, "executor"), "model": rc.get("model").cloned().unwrap_or(Value::Null), "reasoning": rc.get("reasoning").cloned().unwrap_or(Value::Null)})
    } else { Value::Null };
    let stats = json!({"handoffCount": handoffs.len()});
    if let Some(o) = sess.as_object_mut() {
        o.insert("kindLabel".into(), json!(if kind == "main" { "主 Agent Session" } else if kind == "task" { "任务 Session" } else { "Agent Session" }));
        o.insert("role".into(), json!(role));
        o.insert("groupName".into(), json!(get_value_str(&group, "name")));
        o.insert("taskCode".into(), json!(task_code));
        o.insert("taskTitle".into(), json!(task_title));
        o.insert("roleRuntime".into(), role_runtime);
    }
    Ok(Json(json!({"session": sess, "group": group, "handoffs": handoffs, "routing": routing, "runs": runs, "chain": chain, "stats": stats})))
}

async fn api_settings(State(state): State<Arc<AppState>>) -> Json<Value> {
    let conn = state.db.lock().unwrap();
    Json(json!({"settings": get_settings(&conn, &state.cfg), "health": health_payload(&state, &conn)}))
}
async fn api_settings_put(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> ApiResult {
    let conn = state.db.lock().unwrap();
    let mut patch = body.as_object().cloned().unwrap_or_default();
    validate_feedback_settings(&conn, &state.cfg, &patch).map_err(ApiError::bad)?;
    let settings = update_settings(&conn, &state.cfg, &patch).map_err(ApiError::from)?;
    Ok(Json(json!({"settings": settings})))
}
async fn api_main_rotate(State(state): State<Arc<AppState>>) -> ApiResult {
    let gid = { let conn = state.db.lock().unwrap(); active_group_id(&conn, &state.cfg) };
    let r = routing::rotate_main(&state, &gid, "手动轮替（工作台触发）").map_err(ApiError::from)?;
    let mut out = r;
    if let Some(o) = out.as_object_mut() { o.insert("mainSession".into(), active_main_session(&state.db.lock().unwrap(), Some(&gid)).unwrap_or(Value::Null)); }
    Ok(Json(out))
}

fn log_line(state: &AppState, line: &str) {
    let dir = state.cfg.data_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("server.log")).and_then(|mut f| { use std::io::Write; writeln!(f, "[{}] {}", ts, line) });
}

async fn api_events(State(state): State<Arc<AppState>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.sse_tx.subscribe();
    let stream = stream::unfold((rx, true), |(mut rx, first)| async move {
        if first { return Some((Ok(Event::default().event("hello").data(json!({"ts": now_ms()}).to_string())), (rx, false))); }
        loop {
            match rx.recv().await {
                Ok(()) => return Some((Ok(Event::default().event("tick").data(json!({"ts": now_ms()}).to_string())), (rx, false))),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn healthz() -> Json<Value> { Json(json!({"ok": true, "service": "puck-rs", "ts": now_ms()})) }

// ---------------------------------------------------------------------------
// Static SPA
// ---------------------------------------------------------------------------
fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "html" => "text/html; charset=utf-8", "js" | "mjs" => "text/javascript; charset=utf-8", "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8", "svg" => "image/svg+xml", "png" => "image/png", "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp", "gif" => "image/gif", "ico" => "image/x-icon", "woff2" => "font/woff2", "woff" => "font/woff", "map" => "application/json", _ => "application/octet-stream",
    }
}

/// Legacy `/puck/...` URL compatibility for deployments that used a sub-path mount.
fn legacy_puck_redirect_target(path: &str, query: Option<&str>) -> Option<String> {
    let rest = if path == "/puck" { "" } else { path.strip_prefix("/puck/")? };
    let mut target = if rest.is_empty() { "/".to_string() } else { format!("/{}", rest) };
    if let Some(q) = query { if !q.is_empty() { target.push('?'); target.push_str(q); } }
    Some(target)
}

async fn static_handler(State(state): State<Arc<AppState>>, method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if let Some(target) = legacy_puck_redirect_target(path, uri.query()) {
        return Response::builder().status(StatusCode::PERMANENT_REDIRECT).header(header::LOCATION, target).body(Body::empty()).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    // API/internal paths never fall back to the SPA shell (removed webhook callbacks return 404).
    if path.starts_with("/api/") || path.starts_with("/internal/") {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, Json(json!({"error": "method not allowed"}))).into_response();
    }
    let dist = &state.cfg.web_dist;
    if !dist.exists() { return (StatusCode::OK, "Puck 服务已启动；前端尚未构建（cd web && npm install && npm run build）。").into_response(); }
    let rel = path.trim_start_matches('/');
    let candidate = dist.join(rel);
    if !rel.is_empty() && !rel.contains("..") && candidate.is_file() {
        let bytes = std::fs::read(&candidate).unwrap_or_default();
        return Response::builder().status(200).header(header::CONTENT_TYPE, content_type(rel)).header(header::CACHE_CONTROL, static_asset_cache_control(rel)).body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let index = dist.join("index.html");
    match std::fs::read(&index) {
        Ok(bytes) => Response::builder().status(200).header(header::CONTENT_TYPE, "text/html; charset=utf-8").header(header::CACHE_CONTROL, "no-cache").body(Body::from(bytes)).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => (StatusCode::NOT_FOUND, "index.html not found").into_response(),
    }
}

/// Content-hashed Vite assets can be cached forever. Lazy viewer chunks use a
/// stable filename (so already-open tabs survive a deploy) and must revalidate;
/// non-hashed public assets are revalidated too.
fn static_asset_cache_control(rel: &str) -> &'static str {
    if !rel.starts_with("assets/") { return "no-cache"; }
    let file = rel.rsplit('/').next().unwrap_or(rel);
    let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
    let bytes = stem.as_bytes();
    let hashed = bytes.len() >= 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-');
    if hashed { "public, max-age=31536000, immutable" } else { "no-cache" }
}

#[cfg(test)]
mod static_cache_tests {
    use super::static_asset_cache_control;

    #[test]
    fn hashed_assets_are_immutable_while_stable_lazy_chunks_revalidate() {
        assert_eq!(static_asset_cache_control("assets/index-DOyr8JiE.js"), "public, max-age=31536000, immutable");
        assert_eq!(static_asset_cache_control("assets/pdf.worker.min-GB3t0DcA.mjs"), "public, max-age=31536000, immutable");
        assert_eq!(static_asset_cache_control("assets/pdf.js"), "no-cache");
        assert_eq!(static_asset_cache_control("assets/pptx-preview.es.js"), "no-cache");
        assert_eq!(static_asset_cache_control("assets/pdf.worker.min.js"), "no-cache");
        assert_eq!(static_asset_cache_control("index.html"), "no-cache");
        assert_eq!(static_asset_cache_control("brand/logo.png"), "no-cache");
    }
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------
#[tokio::main]
async fn main() {
    let cfg = Arc::new(Config::load());
    cfg.ensure_dirs();
    let conn = open_db(&cfg);
    let (sse_tx, _) = broadcast::channel(64);
    let state = Arc::new(AppState { cfg: cfg.clone(), db: Arc::new(Mutex::new(conn)), active_tasks: Arc::new(Mutex::new(HashSet::new())), cancels: Arc::new(Mutex::new(HashMap::new())), workflow_change_lock: Arc::new(tokio::sync::Mutex::new(())), feedback_lock: Arc::new(tokio::sync::Mutex::new(())), repo_cache_locks: Arc::new(Mutex::new(HashMap::new())), sse_tx: sse_tx.clone() });
    pipeline::init_orchestrator(&state);
    schedules::init(&state);
    { let conn = state.db.lock().unwrap(); let n = crate::projects::backfill_task_projects(&conn); if n > 0 { eprintln!("[projects] backfilled {} historical tasks", n); } }
    verify::on_startup(&state).await;
    pipeline::init_auto_archiver(&state);
    storage::init_workspace_gc(&state);
    start_artifact_retention_sweeper(state.clone());
    let gids: Vec<String> = { let conn = state.db.lock().unwrap(); let gs: Vec<String> = q(&conn, "SELECT id FROM groups", &[]).iter().map(|g| get_value_str(g, "id").to_string()).collect(); for g in &gs { ensure_main_session(&conn, &cfg, g); } gs };
    for g in &gids { let _ = routing::refresh_main_context(&state, g); }
    // Global statutory-holiday calendar: fetch official notices after startup, then every 24h.
    holidays::start_auto_refresh(state.clone());
    // Scheduled tasks: seed presets (once), restore alarms, then tick every ~15s.
    schedules::start_scheduler(state.clone());

    // SSE tick broadcaster
    let tick_tx = sse_tx.clone();
    tokio::spawn(async move { let mut iv = tokio::time::interval(Duration::from_millis(1500)); loop { iv.tick().await; let _ = tick_tx.send(()); } });

    let app = Router::new()
        .route("/api/health", get(api_health))
        .route("/api/events", get(api_events))
        .route("/api/overview", get(api_overview))
        .route("/api/usage", get(api_usage))
        .route("/api/storage/usage", get(api_storage_usage))
        .route("/api/todos", get(api_todos))
        .route("/api/tasks", get(api_tasks).post(api_create_task))
        .route("/api/running", get(api_running))
        .route("/api/tasks/{id}", get(api_task_detail))
        .route("/api/tasks/{id}/actions", post(api_task_action))
        .route("/api/tasks/{id}/archive", post(api_task_archive))
        .route("/api/tasks/{id}/subagent", post(api_task_subagent))
        .route("/api/tasks/{id}/stages", get(api_task_stages))
    .route("/api/tasks/{id}/verify", get(api_task_verify))
        .route("/api/tasks/{id}/verify/env", post(api_task_verify_env_start))
        .route("/api/tasks/{id}/verify/env/{env_id}", get(api_task_verify_env_get))
        .route("/api/tasks/{id}/verify/env/{env_id}/stop", post(api_task_verify_env_stop))
        .route("/api/tasks/{id}/verify/env/{env_id}/logs", get(api_task_verify_env_logs))
        .route("/api/tasks/{id}/verify/run", post(api_task_verify_run))
        .route("/api/tasks/{id}/verify/run/{run_id}", get(api_task_verify_run_get))
        .route("/api/tasks/{id}/verify/run/{run_id}/log", get(api_task_verify_run_log))
        .route("/api/tasks/{id}/artifacts/{aid}", get(api_artifact))
        .route("/api/groups", get(api_groups).post(api_group_create))
        .route("/api/groups/{id}", put(api_group_update))
        .route("/api/groups/{id}/activate", post(api_group_activate))
        .route("/api/groups/{id}/logo", get(api_group_logo_get).post(api_group_logo_upload).delete(api_group_logo_delete)
            .layer(axum::extract::DefaultBodyLimit::max(4 * 1024 * 1024)))
        .route("/api/capabilities", get(api_capabilities))
        .route("/api/roles", get(api_roles))
        .route("/api/roles/{role}", put(api_role_update))
        .route("/api/roles/{role}/reset", post(api_role_reset))
        .route("/api/mcp", get(api_mcp).post(api_mcp_create))
        .route("/api/mcp/import-runtime", post(api_mcp_import))
        .route("/api/mcp/test", post(api_mcp_test))
        .route("/api/mcp/{id}/test", post(api_mcp_test_saved))
        .route("/api/mcp/{id}", put(api_mcp_update).delete(api_mcp_delete))
        .route("/api/browser-logins", get(api_browser_logins).post(api_browser_login_create))
        .route("/api/browser-logins/{id}", put(api_browser_login_update).delete(api_browser_login_delete))
        .route("/api/skills", get(api_skills).post(api_skill_create))
        .route("/api/skills/sync-runtime", post(api_skill_sync))
        .route("/api/skills/{id}", get(api_skill_get).put(api_skill_update).delete(api_skill_delete))
        .route("/api/repos", get(api_repos).post(api_repo_create))
        .route("/api/repos/{id}", put(api_repo_update).delete(api_repo_delete))
        .route("/api/projects", get(api_projects).post(api_project_create))
        .route("/api/projects/{id}", put(api_project_update).delete(api_project_delete))
    .route("/api/tasks/{id}/project", post(api_task_set_project))
        .route("/api/tasks/{id}/workflow", post(api_task_set_workflow))
        .route("/api/tasks/{id}/deploy-confirm", post(api_task_deploy_confirm))
        .route("/api/runs/{id}/trace", get(api_trace))
        .route("/api/sessions", get(api_sessions))
        .route("/api/sessions/{id}", get(api_session_detail))
        .route("/api/settings", get(api_settings).put(api_settings_put))
        .route("/api/main/rotate", post(api_main_rotate))
        .route("/api/artifacts", get(api_artifacts))
        .route("/api/artifacts/cleanup", post(api_artifacts_cleanup))
        .route("/api/artifacts/{id}", delete(api_artifact_delete))
        .route("/api/workflows", get(api_workflows))
        .route("/api/workflows/auto/preview", post(api_workflow_auto_preview))
        .route("/api/workflows/{id}", put(api_workflow_update))
        .route("/api/workflows/{id}/reset", post(api_workflow_reset))
        .route("/api/pricing", get(api_pricing).post(api_pricing_save))
        .route("/api/pricing/delete", post(api_pricing_delete))
        .route("/api/pricing/refresh", post(api_pricing_refresh))
        .route("/api/pricing/recalculate", post(api_pricing_recalc))
        .route("/api/holidays", get(api_holidays))
        .route("/api/holidays/refresh", post(api_holidays_refresh))
        .route("/api/schedules", get(api_schedules).post(api_schedule_create))
        .route("/api/schedules/preview", post(api_schedule_preview))
        .route("/api/schedules/{id}", put(api_schedule_update).delete(api_schedule_delete))
        .route("/api/schedules/{id}/run", post(api_schedule_run))
        .route("/api/schedules/{id}/runs", get(api_schedule_runs))
        .route("/api/feedback", get(api_feedback).post(api_feedback_create))
        .route("/api/feedback/{id}", put(api_feedback_update).delete(api_feedback_delete))
        .route("/api/feedback/{id}/to-task", post(api_feedback_to_task))
        .route("/api/models", get(api_models))
        .route("/api/runtimes", get(api_runtimes))
        .route("/api/runtimes/register", post(api_runtimes_register))
        .route("/api/runtimes/cli/refresh", post(api_runtimes_cli_refresh))
        .route("/", get(static_handler))
        .route("/healthz", get(healthz))
        .fallback(static_handler)
        .with_state(state.clone());

    let bind_host = std::env::var("PUCK_BIND_HOST").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "127.0.0.1".to_string());
    let addr = format!("{}:{}", bind_host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind");
    let msg = format!("Puck (Rust) listening on http://{} · executors: dsh-acp/opencode-acp/pi-rpc/codex-cli", addr);
    println!("{}", msg);
    log_line(&state, &format!("BOOT {}", msg));
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.expect("serve");
}

#[cfg(test)]
mod workflow_label_tests {
    use super::*;


    #[test]
    fn task_card_exposes_short_workflow_label_and_snapshot_name() {
        let row = json!({"workflow": "review", "workflow_config": json!({"id": "review", "name": "Code Review / 评审 / 巡检（仅 Reviewer）"}).to_string()});
        let (label, name) = task_workflow_labels(&row);
        assert_eq!(label, "评审 / 巡检");
        assert_eq!(name, "Code Review / 评审 / 巡检（仅 Reviewer）");
    }

    #[test]
    fn workflow_label_falls_back_for_legacy_rows_without_snapshot() {
        let row = json!({"workflow": "answer"});
        assert_eq!(task_workflow_labels(&row), ("快速问答".to_string(), "快速问答".to_string()));
        let empty = json!({});
        assert_eq!(task_workflow_labels(&empty), ("标准交付".to_string(), "标准交付".to_string()));
        let custom = json!({"workflow": "doc", "workflow_config": json!({"name": "我的文档流程"}).to_string()});
        assert_eq!(task_workflow_labels(&custom), ("文档 / 方案 / 操作".to_string(), "我的文档流程".to_string()));
        // ops_write is merged into doc; the legacy mapping stays only for old snapshots (PUCK-29).
        let ops = json!({"workflow": "ops_write"});
        assert_eq!(task_workflow_labels(&ops), ("运维操作".to_string(), "运维操作".to_string()));
        let ops_custom = json!({"workflow": "ops_write", "workflow_config": json!({"name": "我的运维流程"}).to_string()});
        assert_eq!(task_workflow_labels(&ops_custom), ("运维操作".to_string(), "我的运维流程".to_string()));
    }
}

#[cfg(test)]
mod runtime_registry_tests {
    use super::*;

    fn sample_clis() -> Value {
        json!([
            {"executor":"dsh-acp","label":"DSH ACP","command":"dsh","args":["--version"],"available":true,"version":"0.3.0-rc.4","versionRaw":"0.3.0-rc.4","path":"/usr/local/bin/dsh","error":null,"checkedAt":1000,"durationMs":12},
            {"executor":"opencode-acp","label":"opencode ACP","command":"opencode","args":["--version"],"available":false,"version":null,"versionRaw":null,"path":null,"error":"未找到可执行文件：opencode（未安装或不在 PATH 中）","checkedAt":1500,"durationMs":1},
            {"executor":"pi-rpc","label":"pi RPC","command":"pi","args":["--version"],"available":true,"version":"1.2.3","versionRaw":"pi 1.2.3","path":"/usr/local/bin/pi","error":null,"checkedAt":1200,"durationMs":5},
            {"executor":"codex-cli","label":"Codex CLI","command":"codex","args":["--version"],"available":true,"version":"0.180.0","versionRaw":"codex-cli 0.180.0","path":"/usr/local/bin/codex","error":null,"checkedAt":1300,"durationMs":9}
        ])
    }

    #[test]
    fn legacy_runtime_rows_expose_empty_clis_and_null_checked_at() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        init_schema(&conn);
        let now = now_ms();
        conn.execute(
            "INSERT INTO runtimes(id, name, endpoint, version, executors, host, pid, started_at, status, last_heartbeat_at, created_at, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["rt-legacy", "legacy", "http://127.0.0.1:8011", "0.3.2", r#"["dsh-acp","opencode-acp","pi-rpc","codex-cli"]"#, "host-a", 1i64, now, "online", now, now, now],
        ).unwrap();
        let payload = runtimes_payload(&conn, &Config::load());
        let list = payload.get("runtimes").and_then(|v| v.as_array()).unwrap();
        let rt = list.iter().find(|r| r.get("id").and_then(|v| v.as_str()) == Some("rt-legacy")).expect("legacy runtime row");
        assert_eq!(rt.get("clis").and_then(|v| v.as_array()).map(|a| a.len()), Some(0));
        assert!(rt.get("cliCheckedAt").map(|v| v.is_null()).unwrap_or(false), "legacy cliCheckedAt must be null: {}", rt["cliCheckedAt"]);
        assert_eq!(rt.get("executors").and_then(|v| v.as_array()).map(|a| a.len()), Some(4));
        assert_eq!(rt["executors"][0], "dsh-acp");
        assert_eq!(rt["executors"][3], "codex-cli");
        assert_eq!(rt["name"], "legacy");
        assert_eq!(rt["endpoint"], "http://127.0.0.1:8011");
        assert!(rt.get("online").and_then(|v| v.as_bool()).unwrap_or(false));
        assert!(rt.get("lastHeartbeatAgoSec").is_some());
    }

    #[test]
    fn upsert_runtime_row_persists_clis_and_preserves_it_when_heartbeat_omits_clis() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        init_schema(&conn);
        let id = upsert_runtime_row(&conn, &json!({
            "id": "rt-1", "name": "Runtime 1", "endpoint": "http://127.0.0.1:8011", "version": "0.3.2",
            "executors": ["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"], "host": "host-a", "pid": 42, "startedAt": 900,
            "clis": sample_clis()
        }));
        assert_eq!(id, "rt-1");

        let payload = runtimes_payload(&conn, &Config::load());
        let rt = payload["runtimes"].as_array().unwrap().iter().find(|r| r["id"] == "rt-1").expect("rt-1 row").clone();
        assert_eq!(rt["clis"].as_array().unwrap().len(), 4);
        assert_eq!(rt["clis"][0]["executor"], "dsh-acp");
        assert_eq!(rt["clis"][0]["version"], "0.3.0-rc.4");
        assert_eq!(rt["clis"][1]["available"], false);
        assert_eq!(rt["clis"][3]["executor"], "codex-cli");
        assert_eq!(rt["cliCheckedAt"], 1500, "cliCheckedAt must be max item.checkedAt");
        assert_eq!(rt["name"], "Runtime 1");
        assert_eq!(rt["pid"], 42);

        // Heartbeat payload without `clis` (older Runtime): existing cli_info must be preserved.
        upsert_runtime_row(&conn, &json!({
            "id": "rt-1", "name": "Runtime 1 renamed", "endpoint": "http://127.0.0.1:8011", "version": "0.3.2",
            "executors": ["dsh-acp"], "host": "host-a", "pid": 43, "startedAt": 900
        }));
        let payload2 = runtimes_payload(&conn, &Config::load());
        let rt2 = payload2["runtimes"].as_array().unwrap().iter().find(|r| r["id"] == "rt-1").unwrap().clone();
        assert_eq!(rt2["clis"].as_array().unwrap().len(), 4, "COALESCE must keep cli_info on heartbeat without clis");
        assert_eq!(rt2["cliCheckedAt"], 1500);
        assert_eq!(rt2["name"], "Runtime 1 renamed");
        assert_eq!(rt2["executors"].as_array().unwrap().len(), 1);
        assert_eq!(rt2["pid"], 43);

        // Explicit empty array is a real value: persist [] and report cliCheckedAt null.
        upsert_runtime_row(&conn, &json!({
            "id": "rt-1", "name": "Runtime 1", "endpoint": "http://127.0.0.1:8011", "version": "0.3.2",
            "executors": ["dsh-acp", "opencode-acp", "pi-rpc", "codex-cli"], "host": "host-a", "pid": 44, "startedAt": 900,
            "clis": []
        }));
        let payload3 = runtimes_payload(&conn, &Config::load());
        let rt3 = payload3["runtimes"].as_array().unwrap().iter().find(|r| r["id"] == "rt-1").unwrap().clone();
        assert_eq!(rt3["clis"].as_array().unwrap().len(), 0);
        assert!(rt3["cliCheckedAt"].is_null());
    }

    #[test]
    fn malformed_cli_info_degrades_to_empty_clis() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        init_schema(&conn);
        let now = now_ms();
        conn.execute(
            "INSERT INTO runtimes(id, name, endpoint, version, executors, host, pid, started_at, status, last_heartbeat_at, created_at, updated_at, cli_info) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["rt-bad", "bad", "", "", "not-json", "host", 1i64, now, "online", now, now, now, "{not valid json"],
        ).unwrap();
        let payload = runtimes_payload(&conn, &Config::load());
        let rt = payload["runtimes"].as_array().unwrap().iter().find(|r| r["id"] == "rt-bad").unwrap().clone();
        assert_eq!(rt["clis"], json!([]));
        assert!(rt["cliCheckedAt"].is_null());
        assert_eq!(rt["executors"], json!([]));
    }
}

#[cfg(test)]
mod feedback_target_tests {
    use super::*;

    fn db_with_target(target_gid: &str, target_pid: &str) -> (rusqlite::Connection, Config) {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        init_schema(&conn);
        let ts = now_ms();
        for (id, name, prefix) in [("default", "默认空间", "PUCK"), ("grp_other", "团队空间", "TEAM")] {
            conn.execute("INSERT INTO groups(id,name,description,color,created_at,updated_at,task_prefix,slug) VALUES(?,?,?,?,?,?,?,?)",
                rusqlite::params![id, name, "", "#c2542c", ts, ts, prefix, prefix.to_ascii_lowercase()]).unwrap();
        }
        conn.execute("INSERT INTO projects(id,group_id,name,slug,description,aliases,default_workflow,e2e_mode,e2e_config,e2e_guide,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params!["proj_puck", "grp_other", "Puck 平台", "puck-platform", "", "[]", "", "local", "{}", "", ts, ts]).unwrap();
        let cfg = Config::load();
        let mut patch = Map::new();
        patch.insert("activeGroupId".into(), json!("default"));
        patch.insert("feedbackTargetGroupId".into(), json!(target_gid));
        patch.insert("feedbackTargetProjectId".into(), json!(target_pid));
        update_settings(&conn, &cfg, &patch).unwrap();
        (conn, cfg)
    }

    #[test]
    fn feedback_target_uses_configured_platform_space_not_active_group() {
        let (conn, cfg) = db_with_target("grp_other", "proj_puck");
        let t = resolve_feedback_target(&conn, &cfg).unwrap();
        assert_eq!(t.group_id, "grp_other", "must not fall back to activeGroupId=default");
        assert_eq!(t.group_name, "团队空间");
        assert_eq!(t.project_id, "proj_puck");
        assert_eq!(t.project_name, "Puck 平台");
        assert_eq!(t.source, "platform");
    }

    #[test]
    fn feedback_target_never_silently_falls_back_to_active_workspace() {
        let (conn, cfg) = db_with_target("", "");
        let err = resolve_feedback_target(&conn, &cfg).unwrap_err();
        assert!(err.contains("还没有设置平台反馈的迭代目标"), "unexpected: {err}");
    }

    #[test]
    fn feedback_target_is_fixed_to_settings_and_ignores_active_group() {
        // There is no explicit-target parameter anymore: the only input is platform settings.
        // `activeGroupId` may be any workspace and must never influence the result.
        let (conn, cfg) = db_with_target("grp_other", "proj_puck");
        for active in ["default", "grp_other"] {
            let mut patch = Map::new();
            patch.insert("activeGroupId".into(), json!(active));
            update_settings(&conn, &cfg, &patch).unwrap();
            let t = resolve_feedback_target(&conn, &cfg).unwrap();
            assert_eq!(t.group_id, "grp_other");
            assert_eq!(t.project_id, "proj_puck");
        }
    }

    #[test]
    fn feedback_target_rejects_misconfigured_project_from_another_workspace() {
        // `validate_feedback_settings` blocks this at save time; resolve still fails closed
        // if settings were edited out of band.
        let (conn, cfg) = db_with_target("default", "proj_puck");
        let err = resolve_feedback_target(&conn, &cfg).unwrap_err();
        assert!(err.contains("平台反馈迭代目标项目不属于目标工作空间"), "unexpected: {err}");
    }

    #[test]
    fn feedback_target_accepts_group_slug_and_matches_configured_project() {
        let (conn, cfg) = db_with_target("grp_other", "proj_puck");
        let mut patch = Map::new();
        patch.insert("feedbackTargetGroupId".into(), json!("team"));
        update_settings(&conn, &cfg, &patch).unwrap();
        let t = resolve_feedback_target(&conn, &cfg).unwrap();
        assert_eq!(t.group_id, "grp_other");
        assert_eq!(t.project_id, "proj_puck");
    }

    #[test]
    fn feedback_settings_validation_checks_group_and_project() {
        let (conn, cfg) = db_with_target("grp_other", "proj_puck");
        let mut ok = Map::new();
        ok.insert("feedbackTargetGroupId".into(), json!("grp_other"));
        ok.insert("feedbackTargetProjectId".into(), json!("proj_puck"));
        assert!(validate_feedback_settings(&conn, &cfg, &ok).is_ok());

        let mut cross = Map::new();
        cross.insert("feedbackTargetGroupId".into(), json!("default"));
        cross.insert("feedbackTargetProjectId".into(), json!("proj_puck"));
        assert!(validate_feedback_settings(&conn, &cfg, &cross).is_err());

        let mut missing_group = Map::new();
        missing_group.insert("feedbackTargetGroupId".into(), json!("grp_missing"));
        assert!(validate_feedback_settings(&conn, &cfg, &missing_group).is_err());

        let mut project_only = Map::new();
        project_only.insert("feedbackTargetGroupId".into(), json!(""));
        project_only.insert("feedbackTargetProjectId".into(), json!("proj_puck"));
        assert!(validate_feedback_settings(&conn, &cfg, &project_only).is_err());
    }
}
