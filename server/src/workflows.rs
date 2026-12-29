// Per-group editable workflow templates (能力 → 工作流).
//
// Built-in workflow ids still drive the pipeline's phase code, but the template's
// descriptive fields and its gates (Reviewer / Tester participation and max rework
// rounds) can be overridden per group. An override stores only the fields that
// differ from the built-in default / current global settings, so edits keep
// following 「设置 → 运行策略」 until the user actually changes something.
//
// Every task snapshots the effective workflow config at creation time
// (tasks.workflow_config), so editing a template never changes an in-flight task.

use serde_json::{json, Map, Value};
use std::collections::HashMap;

use crate::config::Config;
use crate::db::{get_settings, now_ms, q1};

pub const EDITABLE_IDS: [&str; 6] = ["standard", "dev", "review", "doc", "answer", "diagnose"];
const GATE_KEYS: [&str; 4] = ["reviewer", "tester", "maxReviewRounds", "maxTestRounds"];
const TEXT_KEYS: [&str; 3] = ["name", "desc", "note"];
const STAGE_KINDS: [&str; 5] = ["agent", "rework", "deliver", "gate", "artifact"];
const STAGE_ROLES: [&str; 3] = ["builder", "reviewer", "tester"];

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn steps_of(v: &Value) -> Vec<String> {
    v.get("steps")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}

fn stages_of(v: &Value) -> Vec<Value> {
    v.get("stages")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
}

/// Infer a node kind/role for legacy string-only step lists (pre-v0.4.3 overrides).
fn infer_kind_role(title: &str) -> (&'static str, Option<&'static str>) {
    let t = title.to_lowercase();
    if title.contains("返工") { return ("rework", None); }
    if title.contains("交付签收") || title.contains("签收") { return ("deliver", None); }
    if title.contains("review-report") || title.contains("输出") || title.contains("产物") { return ("artifact", None); }
    if title.contains("人工") || title.contains("审批") || title.contains("确认") { return ("gate", None); }
    if t.contains("builder") || title.contains("产出") || title.contains("开发实现") || title.contains("方案（") {
        return ("agent", Some("builder"));
    }
    if t.contains("reviewer") || title.contains("审核") || title.contains("评审") || t.contains("code review") {
        return ("agent", Some("reviewer"));
    }
    if t.contains("tester") || title.contains("验收") { return ("agent", Some("tester")); }
    ("artifact", None)
}

fn legacy_stages_from_steps(v: &Value) -> Vec<Value> {
    v.get("steps").and_then(|x| x.as_array()).map(|items| {
        items.iter().filter_map(|it| {
            let title = it.as_str()?.trim();
            if title.is_empty() { return None; }
            let (kind, role) = infer_kind_role(title);
            Some(json!({"title": title, "kind": kind, "role": role}))
        }).collect()
    }).unwrap_or_default()
}


// ---------------------------------------------------------------------------
// Stage engine v1: compile the editable stage canvas into an executable plan.
//
// The canvas is the single source of truth for the *order* of agent stages and
// their role; `gates` still decides whether Reviewer / Tester run at all. A gate
// enabled with no matching canvas node (doc + Tester, answer + Reviewer) appends
// the missing stage so the gate keeps its old meaning.
// ---------------------------------------------------------------------------
pub const STAGE_ENGINE_VERSION: &str = "stages-v1";

#[derive(Clone, Debug, PartialEq)]
pub struct PlanStage {
    pub seq: i64,
    pub key: String,
    pub title: String,
    pub detail: String,
    pub role: String,
    /// Prompt mode selected from the stage's title: plan / implement / build /
    /// plan_review / review / review_only / test / diagnose / diagnose_review / fix /
    /// fix_decision (human gate).
    pub mode: String,
    /// 0 = unlimited (Builder stages); Reviewer / Tester use gates.maxReviewRounds / maxTestRounds.
    pub max_attempts: i64,
    /// External deliverables this stage must produce & get verified (Builder only).
    /// Values: `git_branch`.
    pub requires: Vec<String>,
    /// Optional trigger condition for a human gate node. Empty = always stop and ask.
    /// `plan_pending` = only stop when PLAN.md lists pending-confirmation items;
    /// otherwise the gate auto-passes. `fix_decision` = only for the diagnose lane:
    /// ask the user whether to follow up with a fix after the diagnosis review passed.
    pub when_cond: String,
    /// `""` or `"fix"`: stages after the `fix_decision` gate belong to the fix branch
    /// (diagnose lane only). Derived at compile time, never persisted on the canvas.
    pub branch: String,
}

fn stage_mode(role: &str, wfid: &str, title: &str) -> String {
    let t = title.to_lowercase();
    match role {
        // diagnose lane: the first Builder only investigates (read-only), the Builder after
        // the fix gate only implements the confirmed fix. Neither uses plan/implement.
        "builder" if wfid == "diagnose" => {
            if t.contains("定位") || t.contains("排查") || t.contains("诊断") { "diagnose".into() }
            else if t.contains("修复") { "fix".into() }
            else { "build".into() }
        }
        "builder" => {
            if t.contains("需求对齐") || t.contains("需求澄清") { "align".into() }
            else if t.contains("方案") || t.contains("计划") || t.contains("plan") { "plan".into() }
            else if t.contains("实现") || t.contains("开发") || t.contains("代码") || t.contains("修复") || t.contains("implement") || t.contains("develop") { "implement".into() }
            else { "build".into() }
        }
        "reviewer" if wfid == "diagnose" && (t.contains("复核") || t.contains("结论") || t.contains("诊断")) => "diagnose_review".into(),
        "reviewer" => {
            if wfid == "review" { "review_only".into() }
            else if t.contains("方案") || t.contains("计划") || t.contains("plan") { "plan_review".into() }
            else { "review".into() }
        }
        "tester" => "test".into(),
        _ => "generic".into(),
    }
}

/// Compile a workflow snapshot (`stages` + `gates` + `id`) into ordered executable stages.
pub fn compile_stage_plan(wf: &Value) -> Vec<PlanStage> {
    compile_stage_plan_mode(wf, "local")
}

/// Compile with the project E2E mode. For `deploy` projects every Tester stage is expanded
/// into: Tester precheck (non-E2E) -> human deploy gate -> Tester E2E on the deployed env.
/// `local` keeps the existing single Tester stage.
pub fn compile_stage_plan_mode(wf: &Value, e2e_mode: &str) -> Vec<PlanStage> {
    let id = s(wf, "id");
    let gates = wf.get("gates").cloned().unwrap_or(Value::Null);
    let reviewer_on = gates.get("reviewer").and_then(|v| v.as_bool()).unwrap_or(true);
    let tester_on = gates.get("tester").and_then(|v| v.as_bool()).unwrap_or(true);
    let max_review = gates.get("maxReviewRounds").and_then(|v| v.as_i64()).unwrap_or(2).clamp(1, 5);
    let max_test = gates.get("maxTestRounds").and_then(|v| v.as_i64()).unwrap_or(1).clamp(1, 5);

    let mut stages = stages_of(wf);
    if stages.is_empty() { stages = legacy_stages_from_steps(wf); }

    // (role, title, detail, mode, requires, when_cond, branch)
    let mut picked: Vec<(String, String, String, String, Vec<String>, String, String)> = vec![];
    // Set once the `fix_decision` human gate is seen: every agent stage compiled after it
    // belongs to the fix branch (diagnose lane).
    let mut in_fix_branch = false;
    for st in &stages {
        let kind = s(st, "kind");
        let title = s(st, "title");
        let detail = s(st, "detail");
        // 人工门 is executable: the engine stops at it, opens a DecisionRequest and
        // waits for a human reply before continuing (same inbox as escalation/questions).
        if kind == "gate" {
            let when_raw = s(st, "when");
            let when_cond = if when_raw == "plan_pending" || when_raw == "fix_decision" || when_raw == "requirement_confirm" { when_raw } else { String::new() };
            let mode = if when_cond == "fix_decision" { "fix_decision".into() } else { "gate".into() };
            if when_cond == "fix_decision" { in_fix_branch = true; }
            picked.push(("human".into(), title, detail, mode, vec![], when_cond, String::new()));
            continue;
        }
        if kind != "agent" { continue; }
        let role = s(st, "role");
        let allowed = match role.as_str() { "builder" => true, "reviewer" => reviewer_on, "tester" => tester_on, _ => false };
        if !allowed { continue; }
        let mode = stage_mode(&role, &id, &title);
        // Legacy semantics: `dev` with Reviewer off degenerates to Builder → Tester
        // (no requirement alignment / plan / plan-review phase at all).
        if id == "dev" && !reviewer_on && role == "builder" && (mode == "align" || mode == "plan") { continue; }
        let requires = if role == "builder" { crate::deliverables::requires_from_stage(st) } else { vec![] };
        let branch = if in_fix_branch { "fix".to_string() } else { String::new() };
        picked.push((role, title, detail, mode, requires, String::new(), branch));
    }

    // A gate switched on whose role has no canvas node appends a stage. `doc` can
    // enable Tester, `answer` can enable Reviewer/Tester; both existed before the
    // canvas existed and must keep working.
    if reviewer_on && !picked.iter().any(|p| p.0 == "reviewer") {
        let pos = picked.iter().position(|p| p.0 == "tester").unwrap_or(picked.len());
        let branch = if in_fix_branch { "fix".to_string() } else { String::new() };
        picked.insert(pos, ("reviewer".into(), "Reviewer 审核".into(), "独立审核交付物；FAIL 退回 Builder 返工。".into(), "review".into(), vec![], String::new(), branch));
    }
    if tester_on && !picked.iter().any(|p| p.0 == "tester") {
        let branch = if in_fix_branch { "fix".to_string() } else { String::new() };
        picked.push(("tester".into(), "Tester 验收".into(), "逐项验收；FAIL 退回 Builder 返工。".into(), "test".into(), vec![], String::new(), branch));
    }

    // A `plan_pending` gate only makes sense when the plan actually runs; with Reviewer
    // off the dev lane has no plan phase, so drop the gate too (Builder → Tester).
    // The `requirement_confirm` gate belongs to the requirement alignment phase: drop it
    // when that phase (or the plan it protects) is not part of the compiled plan.
    let has_plan = picked.iter().any(|p| p.3 == "plan");
    let has_align = picked.iter().any(|p| p.3 == "align");
    let picked: Vec<_> = picked.into_iter().filter(|p| {
        if p.0 == "human" && p.5 == "plan_pending" && !has_plan { return false; }
        if p.0 == "human" && p.5 == "requirement_confirm" && (!has_plan || !has_align) { return false; }
        true
    }).collect();

    // Deploy-mode E2E: split each Tester stage into precheck -> human deploy gate -> remote E2E.
    // Canvas edits are preserved; the split is synthesized at compile time so projects can use the
    // same `dev` workflow while simple projects keep the single local Tester stage.
    let picked: Vec<_> = if e2e_mode == "deploy" {
        let mut out = vec![];
        for (role, title, detail, mode, requires, when_cond, branch) in picked {
            if role == "tester" && mode == "test" {
                // The whole synthesized Tester block belongs to the same branch as the
                // Tester stage it replaces (precheck / deploy gate / remote E2E all "fix"
                // inside the diagnose lane, all "" elsewhere).
                out.push(("tester".into(), "Tester 预验收（本地 / 非 E2E）".into(), "本轮不是 E2E：做代码/单测/集成/契约/静态预验收，产出 precheck.md 与 EFFECT_PLAN/DEPLOY_REQUEST；不要尝试搭建完整测试环境。".into(), "test_pre".into(), requires, String::new(), branch.clone()));
                out.push(("human".into(), "部署到测试环境（你）".into(), "部署本轮交付 commit 到专用测试环境，确认环境 URL、逐 repo 部署 commit、测试账号与数据范围；Tester 随后在指定环境做真实 E2E。".into(), "deploy_gate".into(), vec![], String::new(), branch.clone()));
                out.push(("tester".into(), "Tester E2E 验收（指定测试环境）".into(), "在部署门确认的真实测试环境执行浏览器/API/效果验收并写结构化报告；FAIL 退回 Builder，环境过期回到部署门。".into(), "test_e2e_remote".into(), vec![], String::new(), branch));
            } else {
                out.push((role, title, detail, mode, requires, when_cond, branch));
            }
        }
        out
    } else { picked };

    picked.into_iter().enumerate().map(|(i, (role, title, detail, mode, requires, when_cond, branch))| {
        let seq = i as i64 + 1;
        let title = if title.trim().is_empty() { crate::prompts::role_title(&role).to_string() } else { title };
        // Builder stages are otherwise unlimited (driven by review/test rework); a
        // stage with 交付要求 gets a 3-attempt deliverables budget. Diagnose Builder
        // gets 3 attempts for the read-only report gate; a fix Builder stays unlimited
        // (controlled by Code Review / Tester rework).
        let max_attempts = match role.as_str() {
            "reviewer" => max_review,
            "tester" => max_test,
            "builder" if mode == "diagnose" => 3,
            "builder" if mode == "fix" => 0,
            _ => if requires.is_empty() { 0 } else { 3 },
        };
        let key_role = if role == "tester" && mode == "test_pre" { "tester-pre".to_string() }
            else if role == "tester" && mode == "test_e2e_remote" { "tester-e2e".to_string() }
            else { role.clone() };
        PlanStage {
            seq,
            key: format!("s{}-{}", seq, key_role),
            title, detail, role: role.clone(), mode, requires, max_attempts, when_cond, branch,
        }
    }).collect()
}

/// Validate one structured stage object from an API edit payload.
fn validate_stage(index: usize, item: &Value) -> Result<Value, String> {
    let Some(obj) = item.as_object() else {
        return Err(format!("第 {} 个阶段必须是对象", index + 1));
    };
    let title = obj.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if title.is_empty() { return Err(format!("第 {} 个阶段缺少名称", index + 1)); }
    if utf8_len(&title) > 100 { return Err("阶段名称最多 100 个字符".into()); }
    let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("agent");
    if !STAGE_KINDS.contains(&kind) { return Err(format!("第 {} 个阶段的类型未知：{}", index + 1, kind)); }
    let role = obj.get("role").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if kind == "agent" && !STAGE_ROLES.contains(&role.as_str()) {
        return Err(format!("第 {} 个阶段是 Agent 阶段，需要选择 Builder / Reviewer / Tester", index + 1));
    }
    if kind != "agent" && !role.is_empty() && !STAGE_ROLES.contains(&role.as_str()) {
        return Err(format!("第 {} 个阶段的角色未知：{}", index + 1, role));
    }
    let detail = obj.get("detail").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if utf8_len(&detail) > 200 { return Err("阶段说明最多 200 个字符".into()); }
    // Optional external deliverables contract (Builder stages only).
    let mut requires: Vec<String> = vec![];
    match obj.get("requires") {
        None | Some(Value::Null) => {}
        Some(Value::Array(a)) => {
            for x in a {
                let Some(t) = x.as_str() else { return Err(format!("第 {} 个阶段的交付要求必须是字符串数组", index + 1)); };
                let t = t.trim();
                if !crate::deliverables::is_type(t) { return Err(format!("第 {} 个阶段声明了未知交付要求：{}", index + 1, t)); }
                if !requires.iter().any(|y| y == t) { requires.push(t.to_string()); }
            }
        }
        Some(_) => return Err(format!("第 {} 个阶段的交付要求必须是字符串数组", index + 1)),
    }
    if !requires.is_empty() && !(kind == "agent" && role == "builder") {
        return Err(format!("第 {} 个阶段：只有 Builder 阶段可以声明交付要求（git_branch）", index + 1));
    }
    // Optional trigger condition (human gates only). `plan_pending`: stop only when
    // PLAN.md has pending-confirmation items; auto-pass otherwise. `fix_decision`:
    // diagnose lane's "follow up with a fix?" gate. `requirement_confirm`: the dev
    // lane's mandatory requirement-alignment confirmation (always stops).
    let when = obj.get("when").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if !when.is_empty() {
        if kind != "gate" { return Err(format!("第 {} 个阶段：只有人工门可以设置触发条件", index + 1)); }
        if !["plan_pending", "fix_decision", "requirement_confirm"].contains(&when.as_str()) { return Err(format!("第 {} 个阶段：未知触发条件 {}", index + 1, when)); }
    }
    let mut out = Map::new();
    out.insert("title".into(), json!(title));
    out.insert("kind".into(), json!(kind));
    out.insert("role".into(), if kind == "agent" { json!(role) } else { Value::Null });
    if !detail.is_empty() { out.insert("detail".into(), json!(detail)); }
    if !requires.is_empty() { out.insert("requires".into(), json!(requires)); }
    if !when.is_empty() { out.insert("when".into(), json!(when)); }
    Ok(Value::Object(out))
}

fn builtin(id: &str) -> Option<Value> {
    crate::prompts::workflows_json()
        .into_iter()
        .find(|w| w.get("id").and_then(|v| v.as_str()) == Some(id))
}

/// The gates a workflow follows when it has no explicit override.
/// Standard/dev/diagnose follow the global settings; doc (文档 / 方案 / 操作) follows the
/// global reviewer switch with Tester always off; answer/review only use the roles that
/// make sense for their built-in phase code.
pub fn default_gates(id: &str, settings: &HashMap<String, Value>) -> Value {
    let sb = |k: &str, d: bool| settings.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
    let si = |k: &str, d: i64| settings.get(k).and_then(|v| v.as_i64()).unwrap_or(d);
    let reviewer = sb("reviewer", true);
    let tester = sb("tester", true);
    let mr = si("maxReviewRounds", 2);
    let mt = si("maxTestRounds", 1);
    match id {
        "standard" | "dev" | "diagnose" => json!({"reviewer": reviewer, "tester": tester, "maxReviewRounds": mr, "maxTestRounds": mt}),
        "doc" => json!({"reviewer": reviewer, "tester": false, "maxReviewRounds": mr, "maxTestRounds": mt}),
        "answer" => json!({"reviewer": false, "tester": false, "maxReviewRounds": mr, "maxTestRounds": mt}),
        "review" => json!({"reviewer": true, "tester": false, "maxReviewRounds": mr, "maxTestRounds": mt}),
        _ => json!({"reviewer": reviewer, "tester": tester, "maxReviewRounds": mr, "maxTestRounds": mt}),
    }
}

/// Role chips displayed on the card and in the new-task modal; derived from gates.
pub fn derive_roles(id: &str, gates: &Value) -> Vec<String> {
    if id == "review" {
        return vec!["reviewer".to_string()];
    }
    let mut roles = vec!["builder".to_string()];
    if gates.get("reviewer").and_then(|v| v.as_bool()).unwrap_or(false) {
        roles.push("reviewer".to_string());
    }
    if gates.get("tester").and_then(|v| v.as_bool()).unwrap_or(false) {
        roles.push("tester".to_string());
    }
    roles
}

fn stored_override(conn: &rusqlite::Connection, gid: &str, id: &str) -> Option<(Value, i64)> {
    let row = q1(
        conn,
        "SELECT spec, updated_at FROM workflow_configs WHERE group_id=? AND workflow_id=?",
        &[&gid, &id],
    )?;
    let spec: Value = serde_json::from_str(&s(&row, "spec")).ok()?;
    if !spec.is_object() {
        return None;
    }
    let ts = row.get("updated_at").and_then(|v| v.as_i64()).unwrap_or(0);
    Some((spec, ts))
}

fn build_view(id: &str, base: &Value, settings: &HashMap<String, Value>, spec: &Value, updated_at: Option<i64>) -> Value {
    let mut out = base.clone();
    let default_gates = default_gates(id, settings);

    if let Some(o) = out.as_object_mut() {
        for k in TEXT_KEYS {
            if let Some(v) = spec.get(k).and_then(|x| x.as_str()) {
                o.insert(k.to_string(), json!(v));
            }
        }
        if let Some(v) = spec.get("stages").and_then(|x| x.as_array()) {
            o.insert("stages".to_string(), Value::Array(v.clone()));
        } else if let Some(v) = spec.get("steps").and_then(|x| x.as_array()) {
            // legacy string-only override: upgrade to structured stages in the response
            let legacy = legacy_stages_from_steps(&json!({"steps": v}));
            if !legacy.is_empty() { o.insert("stages".to_string(), Value::Array(legacy)); }
        }
    }
    // `steps` stays as a derived string list for older consumers (new-task modal, task detail, smoke).
    let stage_titles: Vec<Value> = stages_of(&out).iter().filter_map(|st| st.get("title").and_then(|t| t.as_str()).map(|t| json!(t))).collect();
    if !stage_titles.is_empty() { out["steps"] = Value::Array(stage_titles); }

    let mut gates = default_gates.clone();
    if let Some(g) = spec.get("gates").and_then(|v| v.as_object()) {
        for k in GATE_KEYS {
            if let Some(v) = g.get(k) {
                gates[k] = v.clone();
            }
        }
    }

    let mut fields: Vec<String> = vec![];
    for k in ["name", "desc", "stages", "steps", "note"] {
        if spec.get(k).is_some() {
            fields.push(k.to_string());
        }
    }
    if let Some(g) = spec.get("gates").and_then(|v| v.as_object()) {
        for k in GATE_KEYS {
            if g.get(k).is_some() {
                fields.push(format!("gates.{}", k));
            }
        }
    }

    let defaults = json!({
        "name": base.get("name").cloned().unwrap_or(Value::Null),
        "desc": base.get("desc").cloned().unwrap_or(Value::Null),
        "steps": base.get("steps").cloned().unwrap_or(Value::Null),
        "stages": base.get("stages").cloned().unwrap_or(Value::Null),
        "note": base.get("note").cloned().unwrap_or(Value::Null),
        "gates": default_gates.clone(),
        "roles": derive_roles(id, &default_gates),
    });

    if let Some(o) = out.as_object_mut() {
        o.insert("gates".into(), gates.clone());
        o.insert("defaultGates".into(), default_gates);
        o.insert("roles".into(), json!(derive_roles(id, &gates)));
        o.insert("defaults".into(), defaults);
        o.insert("customized".into(), json!(!fields.is_empty()));
        o.insert("customizedFields".into(), json!(fields));
        o.insert("updatedAt".into(), json!(updated_at));
        o.insert("editable".into(), json!(id != "auto"));
    }
    out
}

pub fn get_workflow(conn: &rusqlite::Connection, cfg: &Config, gid: &str, id: &str) -> Option<Value> {
    let base = builtin(id)?;
    if id == "auto" {
        return Some(auto_view(conn, gid, base));
    }
    let settings = get_settings(conn, cfg);
    match stored_override(conn, gid, id) {
        Some((spec, ts)) => Some(build_view(id, &base, &settings, &spec, Some(ts))),
        None => Some(build_view(id, &base, &settings, &Value::Object(Map::new()), None)),
    }
}

pub fn list_workflows(conn: &rusqlite::Connection, cfg: &Config, gid: &str) -> Vec<Value> {
    let settings = get_settings(conn, cfg);
    crate::prompts::workflows_json()
        .into_iter()
        .map(|base| {
            let id = s(&base, "id");
            if id == "auto" {
                return auto_view(conn, gid, base);
            }
            match stored_override(conn, gid, &id) {
                Some((spec, ts)) => build_view(&id, &base, &settings, &spec, Some(ts)),
                None => build_view(&id, &base, &settings, &Value::Object(Map::new()), None),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 「自动识别」工作流配置：有序关键词规则 + 回退工作流（按组隔离）。
// 复用 workflow_configs 表，workflow_id = "auto"；不修改任何工作流模板本体。
// ---------------------------------------------------------------------------
pub const AUTO_RULES_MAX: usize = 12;
pub const AUTO_KEYWORDS_MAX: usize = 40;
pub const AUTO_KEYWORD_CHARS_MAX: usize = 60;

fn auto_view(conn: &rusqlite::Connection, gid: &str, mut base: Value) -> Value {
    let defaults = crate::prompts::default_auto_workflow_config();
    let stored = stored_override(conn, gid, "auto");
    let (rules, fallback, customized, updated_at) = match stored {
        Some((spec, ts)) => {
            // Specs were validated on save; still sanitize on read defensively.
            let clean = sanitize_auto_config(&spec).unwrap_or_else(|_| defaults.clone());
            (clean["rules"].clone(), clean["fallback"].clone(), true, json!(ts))
        }
        None => (defaults["rules"].clone(), defaults["fallback"].clone(), false, Value::Null),
    };
    if let Some(o) = base.as_object_mut() {
        o.insert("rules".into(), rules);
        o.insert("fallback".into(), fallback);
        o.insert("customized".into(), json!(customized));
        o.insert("updatedAt".into(), updated_at);
        o.insert("defaults".into(), defaults);
        o.insert("configurable".into(), json!(true));
        o.insert("semantic".into(), json!(true));
        o.insert("semanticRole".into(), json!("main"));
        o.insert("fallbackMode".into(), json!("keyword"));
    }
    base
}

/// Validate + normalize a stored/submitted auto config: ordered rules, each with a
/// valid workflow id and at least one keyword, plus a valid fallback workflow.
fn sanitize_auto_config(v: &Value) -> Result<Value, String> {
    let rules_raw = v.get("rules").and_then(|x| x.as_array()).ok_or_else(|| "rules 必须是数组".to_string())?;
    if rules_raw.len() > AUTO_RULES_MAX { return Err(format!("自动识别规则最多 {} 条", AUTO_RULES_MAX)); }
    let mut rules: Vec<Value> = vec![];
    for (i, r) in rules_raw.iter().enumerate() {
        let wf = r.get("workflow").and_then(|x| x.as_str()).unwrap_or("").trim().to_lowercase();
        if !EDITABLE_IDS.contains(&wf.as_str()) { return Err(format!("第 {} 条规则的交付流程无效：{}", i + 1, if wf.is_empty() { "（空）" } else { wf.as_str() })); }
        let kws_raw = r.get("keywords").and_then(|x| x.as_array()).ok_or_else(|| format!("第 {} 条规则的关键词必须是数组", i + 1))?;
        let mut kws: Vec<String> = vec![];
        for k in kws_raw {
            let kw = k.as_str().unwrap_or("").trim();
            if kw.is_empty() { continue; }
            if kw.chars().count() > AUTO_KEYWORD_CHARS_MAX { return Err(format!("第 {} 条规则的关键词过长（最多 {} 字）：{}", i + 1, AUTO_KEYWORD_CHARS_MAX, kw.chars().take(20).collect::<String>())); }
            let lk = kw.to_lowercase();
            if !kws.iter().any(|x| x.to_lowercase() == lk) { kws.push(kw.to_string()); }
        }
        if kws.is_empty() { return Err(format!("第 {} 条规则至少填写一个关键词", i + 1)); }
        if kws.len() > AUTO_KEYWORDS_MAX { return Err(format!("第 {} 条规则关键词最多 {} 个", i + 1, AUTO_KEYWORDS_MAX)); }
        rules.push(json!({"workflow": wf, "keywords": kws}));
    }
    let fb = v.get("fallback").and_then(|x| x.as_str()).unwrap_or("standard").trim().to_lowercase();
    let fb = if fb.is_empty() { "standard".to_string() } else { fb };
    if !EDITABLE_IDS.contains(&fb.as_str()) { return Err(format!("回退工作流无效：{}", fb)); }
    Ok(json!({"rules": rules, "fallback": fb}))
}

/// Effective auto-workflow config for a group (built-in defaults when not customized).
pub fn auto_workflow_config(conn: &rusqlite::Connection, gid: &str) -> Value {
    match stored_override(conn, gid, "auto").and_then(|(spec, _)| sanitize_auto_config(&spec).ok()) {
        Some(v) => v,
        None => crate::prompts::default_auto_workflow_config(),
    }
}

/// Resolve the workflow for a new task: explicit id wins; "auto"/empty matches the
/// group's configured auto rules (fallback included); unknown explicit ids → standard.
pub fn resolve_workflow_for_task(conn: &rusqlite::Connection, gid: &str, requested: Option<&str>, prompt: &str) -> String {
    let r = requested.unwrap_or("").trim().to_lowercase();
    if EDITABLE_IDS.contains(&r.as_str()) { return r; }
    if r == "auto" || r.is_empty() {
        let cfg = auto_workflow_config(conn, gid);
        return crate::prompts::normalize_workflow_with_config(requested, prompt, &cfg);
    }
    "standard".into()
}

/// Preview which workflow an "auto" task would get for `prompt`, without creating
/// a task. Uses the group's saved config merged with any `rules` / `fallback`
/// fields supplied by the editor (so the modal can try unsaved changes).
pub fn preview_auto_workflow(conn: &rusqlite::Connection, gid: &str, prompt: &str, patch: Option<&Map<String, Value>>) -> Result<Value, String> {
    let mut cfg = auto_workflow_config(conn, gid);
    if let Some(p) = patch {
        if p.contains_key("rules") || p.contains_key("fallback") {
            if let Some(o) = cfg.as_object_mut() {
                if let Some(r) = p.get("rules") { o.insert("rules".into(), r.clone()); }
                if let Some(f) = p.get("fallback") { o.insert("fallback".into(), f.clone()); }
            }
            cfg = sanitize_auto_config(&cfg)?;
        }
    }
    let mut detail = crate::prompts::match_auto_workflow_detail(prompt, &cfg);
    if let Some(o) = detail.as_object_mut() {
        o.insert("rules".into(), cfg["rules"].clone());
        o.insert("fallback".into(), cfg["fallback"].clone());
    }
    Ok(detail)
}

/// Save a group's auto-workflow rules. A config equal to the built-in defaults
/// removes the override (so it follows future default changes).
pub fn save_auto_workflow(conn: &rusqlite::Connection, cfg: &Config, gid: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    if q1(conn, "SELECT id FROM groups WHERE id=?", &[&gid]).is_none() { return Err("工作空间不存在".into()); }
    let clean = sanitize_auto_config(&Value::Object(patch.clone()))?;
    if clean == crate::prompts::default_auto_workflow_config() {
        conn.execute("DELETE FROM workflow_configs WHERE group_id=? AND workflow_id='auto'", rusqlite::params![gid]).map_err(|e| e.to_string())?;
    } else {
        conn.execute(
            "INSERT INTO workflow_configs(group_id, workflow_id, spec, updated_at) VALUES(?, 'auto', ?, ?) \
             ON CONFLICT(group_id, workflow_id) DO UPDATE SET spec=excluded.spec, updated_at=excluded.updated_at",
            rusqlite::params![gid, clean.to_string(), now_ms()],
        ).map_err(|e| e.to_string())?;
    }
    Ok(get_workflow(conn, cfg, gid, "auto").unwrap_or(Value::Null))
}

/// Reset a group's auto-workflow rules to the built-in defaults.
pub fn reset_auto_workflow(conn: &rusqlite::Connection, cfg: &Config, gid: &str) -> Result<Value, String> {
    if q1(conn, "SELECT id FROM groups WHERE id=?", &[&gid]).is_none() { return Err("工作空间不存在".into()); }
    conn.execute("DELETE FROM workflow_configs WHERE group_id=? AND workflow_id='auto'", rusqlite::params![gid]).map_err(|e| e.to_string())?;
    Ok(get_workflow(conn, cfg, gid, "auto").unwrap_or(Value::Null))
}

fn utf8_len(v: &str) -> usize {
    v.chars().count()
}

/// Validate and save a per-group workflow override. Only differences from the
/// built-in template / current global gate defaults are stored, so an untouched
/// field keeps inheriting (e.g. a name-only edit does not pin gate settings).
pub fn save_workflow(conn: &rusqlite::Connection, cfg: &Config, gid: &str, id: &str, patch: &Map<String, Value>) -> Result<Value, String> {
    if !EDITABLE_IDS.contains(&id) {
        return Err("未知或不支持编辑的工作流".into());
    }
    if q1(conn, "SELECT id FROM groups WHERE id=?", &[&gid]).is_none() {
        return Err("工作空间不存在".into());
    }
    let base = builtin(id).ok_or_else(|| "工作流不存在".to_string())?;
    let settings = get_settings(conn, cfg);
    let def_gates = default_gates(id, &settings);
    let cur = get_workflow(conn, cfg, gid, id).ok_or_else(|| "工作流不存在".to_string())?;
    let cur_gates = cur.get("gates").cloned().unwrap_or_else(|| def_gates.clone());

    let text_field = |key: &str| -> Result<String, String> {
        match patch.get(key) {
            None => Ok(cur.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()),
            Some(Value::String(x)) => Ok(x.trim().to_string()),
            Some(_) => Err(format!("{} 必须是字符串", key)),
        }
    };
    let name = text_field("name")?;
    if name.is_empty() {
        return Err("请填写工作流名称".into());
    }
    if utf8_len(&name) > 60 {
        return Err("工作流名称最多 60 个字符".into());
    }
    let desc = text_field("desc")?;
    if utf8_len(&desc) > 300 {
        return Err("工作流说明最多 300 个字符".into());
    }
    let note = text_field("note")?;
    if utf8_len(&note) > 300 {
        return Err("门禁说明最多 300 个字符".into());
    }

    // Prefer structured nodes (`stages`); legacy `steps: string[]` calls are upgraded.
    let stages: Vec<Value> = if let Some(value) = patch.get("stages") {
        let Some(items) = value.as_array() else {
            return Err("stages 必须是阶段对象数组".into());
        };
        if items.is_empty() { return Err("至少保留一个阶段步骤".into()); }
        if items.len() > 12 { return Err("阶段步骤最多 12 步".into()); }
        let mut out = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            out.push(validate_stage(i, item)?);
        }
        out
    } else if let Some(value) = patch.get("steps") {
        let Some(items) = value.as_array() else {
            return Err("steps 必须是字符串数组".into());
        };
        let mut out: Vec<Value> = vec![];
        for item in items {
            let Some(raw) = item.as_str() else {
                return Err("步骤必须是字符串数组".into());
            };
            let t = raw.trim();
            if t.is_empty() { continue; }
            if utf8_len(t) > 100 { return Err("单个步骤最多 100 个字符".into()); }
            let (kind, role) = infer_kind_role(t);
            out.push(json!({"title": t, "kind": kind, "role": role}));
        }
        if out.is_empty() { return Err("至少保留一个阶段步骤".into()); }
        if out.len() > 12 { return Err("阶段步骤最多 12 步".into()); }
        out
    } else {
        stages_of(&cur)
    };

    let mut gates = cur_gates;
    if let Some(g) = patch.get("gates") {
        let Some(go) = g.as_object() else {
            return Err("gates 必须是对象".into());
        };
        for k in go.keys() {
            if !GATE_KEYS.contains(&k.as_str()) {
                return Err(format!("未知门禁字段：{}", k));
            }
        }
        for k in ["reviewer", "tester"] {
            if let Some(v) = go.get(k) {
                let Some(b) = v.as_bool() else {
                    return Err(format!("gates.{} 必须是布尔值", k));
                };
                gates[k] = json!(b);
            }
        }
        for k in ["maxReviewRounds", "maxTestRounds"] {
            if let Some(v) = go.get(k) {
                let Some(n) = v.as_i64() else {
                    return Err(format!("{} 必须是 0–5 的整数", k));
                };
                if !(0..=5).contains(&n) {
                    return Err(format!("{} 必须是 0–5 的整数", k));
                }
                gates[k] = json!(n);
            }
        }
    }
    if id == "review" && gates != def_gates {
        return Err("「Code Review / 评审 / 巡检」固定为仅 Reviewer 参与，仅可编辑名称、说明、步骤与门禁说明".into());
    }

    // Store only differences from the built-in template + current global gate defaults.
    let mut spec = Map::new();
    if name != s(&base, "name") {
        spec.insert("name".into(), json!(name));
    }
    if desc != s(&base, "desc") {
        spec.insert("desc".into(), json!(desc));
    }
    if note != s(&base, "note") {
        spec.insert("note".into(), json!(note));
    }
    if stages != stages_of(&base) {
        spec.insert("stages".into(), json!(stages));
    }
    let mut gate_diff = Map::new();
    for k in GATE_KEYS {
        if gates.get(k) != def_gates.get(k) {
            gate_diff.insert(k.to_string(), gates.get(k).cloned().unwrap_or(Value::Null));
        }
    }
    if !gate_diff.is_empty() {
        spec.insert("gates".into(), Value::Object(gate_diff));
    }

    if spec.is_empty() {
        conn.execute(
            "DELETE FROM workflow_configs WHERE group_id=? AND workflow_id=?",
            rusqlite::params![gid, id],
        )
        .map_err(|e| e.to_string())?;
    } else {
        conn.execute(
            "INSERT INTO workflow_configs(group_id, workflow_id, spec, updated_at) VALUES(?,?,?,?) \
             ON CONFLICT(group_id, workflow_id) DO UPDATE SET spec=excluded.spec, updated_at=excluded.updated_at",
            rusqlite::params![gid, id, Value::Object(spec).to_string(), now_ms()],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(get_workflow(conn, cfg, gid, id).unwrap_or(Value::Null))
}

pub fn reset_workflow(conn: &rusqlite::Connection, cfg: &Config, gid: &str, id: &str) -> Result<Value, String> {
    if !EDITABLE_IDS.contains(&id) {
        return Err("未知或不支持编辑的工作流".into());
    }
    if q1(conn, "SELECT id FROM groups WHERE id=?", &[&gid]).is_none() {
        return Err("工作空间不存在".into());
    }
    conn.execute(
        "DELETE FROM workflow_configs WHERE group_id=? AND workflow_id=?",
        rusqlite::params![gid, id],
    )
    .map_err(|e| e.to_string())?;
    get_workflow(conn, cfg, gid, id).ok_or_else(|| "工作流不存在".to_string())
}

/// Effective workflow for a task: its creation-time snapshot when present,
/// otherwise computed from the task group's current workflow config.
pub fn workflow_for_task(conn: &rusqlite::Connection, cfg: &Config, task: &Value) -> Value {
    if let Some(raw) = task.get("workflow_config").and_then(|v| v.as_str()) {
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            if v.get("gates").and_then(|g| g.get("reviewer")).and_then(|x| x.as_bool()).is_some() {
                return v;
            }
        }
    }
    let id = {
        let w = s(task, "workflow");
        if w.is_empty() { "standard".to_string() } else { w }
    };
    let gid = {
        let g = s(task, "group_id");
        if g.is_empty() { crate::resources::active_group_id(conn, cfg) } else { g }
    };
    get_workflow(conn, cfg, &gid, &id).unwrap_or_else(|| {
        json!({
            "id": id,
            "name": id,
            "gates": default_gates(&id, &get_settings(conn, cfg)),
        })
    })
}

/// JSON snapshot stored on tasks.workflow_config when a task is created.
/// New tasks opt into the Stage engine; tasks created before this marker keep
/// the legacy pipeline until they finish (task status + snapshot are immutable).
pub fn snapshot_for_new_task(conn: &rusqlite::Connection, cfg: &Config, gid: &str, id: &str) -> Option<String> {
    get_workflow(conn, cfg, gid, id).map(|mut v| {
        v["engine"] = json!(STAGE_ENGINE_VERSION);
        v["engineVersion"] = json!(1);
        v.to_string()
    })
}

/// Exposed for read-only API/debug use: the list of editable workflow ids.
pub fn is_editable(id: &str) -> bool {
    EDITABLE_IDS.contains(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(reviewer: bool, tester: bool, mr: i64, mt: i64) -> HashMap<String, Value> {
        let mut m = HashMap::new();
        m.insert("reviewer".to_string(), json!(reviewer));
        m.insert("tester".to_string(), json!(tester));
        m.insert("maxReviewRounds".to_string(), json!(mr));
        m.insert("maxTestRounds".to_string(), json!(mt));
        m
    }

    fn base(id: &str) -> Value {
        // A builtin snapshot as a task actually sees it: the default gates (global
        // reviewer/tester on, 2 review rounds, 1 test round) merged in. Builtin
        // templates themselves do not carry `gates`; `get_workflow` adds default_gates.
        let mut wf = builtin(id).expect("builtin workflow");
        wf["gates"] = default_gates(id, &st(true, true, 2, 1));
        wf
    }

    #[test]
    fn default_gates_follow_global_for_standard_and_dev() {
        let ks = st(false, false, 4, 3);
        let g = default_gates("standard", &ks);
        assert_eq!(g["reviewer"], json!(false));
        assert_eq!(g["tester"], json!(false));
        assert_eq!(g["maxReviewRounds"], json!(4));
        assert_eq!(g["maxTestRounds"], json!(3));
        assert_eq!(default_gates("dev", &ks)["reviewer"], json!(false));
        // diagnose follows the global reviewer/tester switches and round budgets too.
        assert_eq!(default_gates("diagnose", &ks)["reviewer"], json!(false));
        assert_eq!(default_gates("diagnose", &ks)["tester"], json!(false));
        assert_eq!(default_gates("diagnose", &ks)["maxReviewRounds"], json!(4));
        assert_eq!(default_gates("diagnose", &ks)["maxTestRounds"], json!(3));
        let on = default_gates("diagnose", &st(true, true, 2, 1));
        assert_eq!(on, json!({"reviewer": true, "tester": true, "maxReviewRounds": 2, "maxTestRounds": 1}));
    }

    #[test]
    fn default_gates_keep_builtin_shape_for_doc_answer_and_review() {
        let ks = st(true, true, 2, 1);
        assert_eq!(default_gates("doc", &ks)["tester"], json!(false));
        assert_eq!(default_gates("doc", &ks)["reviewer"], json!(true));
        assert_eq!(default_gates("answer", &ks), json!({"reviewer": false, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1}));
        assert_eq!(default_gates("review", &ks), json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1}));
    }

    #[test]
    fn doc_lane_follows_global_reviewer_but_never_enables_tester() {
        // doc now covers docs / plans / one-off ops; Tester stays off even when globally on.
        let off = default_gates("doc", &st(false, true, 4, 3));
        assert_eq!(off, json!({"reviewer": false, "tester": false, "maxReviewRounds": 4, "maxTestRounds": 3}));
        let on = default_gates("doc", &st(true, true, 2, 1));
        assert_eq!(on, json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1}));
        assert_eq!(default_gates("doc", &st(true, false, 5, 4))["tester"], json!(false));
    }

    #[test]
    fn roles_are_derived_from_gates() {
        let g = default_gates("doc", &st(true, true, 2, 1));
        assert_eq!(derive_roles("doc", &g), vec!["builder", "reviewer"]);
        let open = json!({"reviewer": true, "tester": true});
        assert_eq!(derive_roles("answer", &open), vec!["builder", "reviewer", "tester"]);
        assert_eq!(derive_roles("review", &open), vec!["reviewer"]);
        // doc lane (docs / plans / one-off ops): reviewer follows the gate; no Tester by default.
        let doc_off = default_gates("doc", &st(false, true, 2, 1));
        assert_eq!(derive_roles("doc", &doc_off), vec!["builder"]);
    }

    #[test]
    fn build_view_merges_override_and_marks_customized() {
        let ks = st(true, true, 2, 1);
        let spec = json!({"name": "我的文档流程", "gates": {"tester": true, "maxReviewRounds": 4}});
        let v = build_view("doc", &base("doc"), &ks, &spec, Some(123));
        assert_eq!(v["name"], json!("我的文档流程"));
        assert_eq!(v["gates"]["tester"], json!(true));
        assert_eq!(v["gates"]["reviewer"], json!(true));
        assert_eq!(v["gates"]["maxReviewRounds"], json!(4));
        assert_eq!(v["gates"]["maxTestRounds"], json!(1));
        assert_eq!(v["customized"], json!(true));
        assert_eq!(v["customizedFields"], json!(["name", "gates.tester", "gates.maxReviewRounds"]));
        assert_eq!(v["roles"], json!(["builder", "reviewer", "tester"]));
        assert_eq!(v["updatedAt"], json!(123));
        assert_eq!(v["editable"], json!(true));
        // no override => defaults, not customized
        let plain = build_view("doc", &base("doc"), &ks, &json!({}), None);
        assert_eq!(plain["customized"], json!(false));
        assert_eq!(plain["roles"], json!(["builder", "reviewer"]));
        assert_eq!(plain["updatedAt"], json!(null));
        assert_eq!(plain["defaults"]["name"], json!(base("doc")["name"]));
    }

    #[test]
    fn builtin_stages_are_structured_and_match_legacy_step_titles() {
        for id in ["standard", "dev", "diagnose", "review", "doc", "answer"] {
            let b = base(id);
            let ss = stages_of(&b);
            assert!(!ss.is_empty(), "{id} has stages");
            let titles: Vec<String> = ss.iter().map(|x| x["title"].as_str().unwrap().to_string()).collect();
            assert_eq!(titles, steps_of(&b), "{id}: steps derived from stages");
            for st in &ss {
                assert!(STAGE_KINDS.contains(&st["kind"].as_str().unwrap()));
                if st["kind"] == "agent" {
                    assert!(STAGE_ROLES.contains(&st["role"].as_str().unwrap()));
                }
            }
        }
    }

    #[test]
    fn workflow_list_includes_six_editable_workflows_with_doc_covering_ops() {
        let list = crate::prompts::workflows_json();
        let ids: Vec<&str> = list.iter().filter_map(|w| w.get("id").and_then(|v| v.as_str())).collect();
        assert_eq!(ids, vec!["auto", "standard", "dev", "diagnose", "review", "doc", "answer"]);
        assert_eq!(EDITABLE_IDS.len(), 6);
        for id in ["standard", "dev", "review", "doc", "answer", "diagnose"] {
            assert!(EDITABLE_IDS.contains(&id), "{id} editable");
        }
        // ops_write is merged into doc (same Builder → Reviewer / no Tester shape) — not a
        // separate editable workflow anymore.
        assert!(!is_editable("ops_write"));
        let d = list.iter().find(|w| w["id"] == json!("diagnose")).expect("diagnose workflow");
        assert_eq!(d["name"], json!("问题定位 / 根因分析（定位 → 按需修复）"));
        assert_eq!(d["steps"].as_array().unwrap().len(), 7);
        assert_eq!(d["stages"].as_array().unwrap().len(), 7);
        assert_eq!(d["stages"][2]["kind"], json!("gate"));
        assert_eq!(d["stages"][2]["when"], json!("fix_decision"));
        // The auto rule description covers 6 types and names the merged doc lane.
        let auto = list.iter().find(|w| w["id"] == json!("auto")).unwrap();
        let auto_desc = auto["desc"].as_str().unwrap();
        assert!(auto_desc.contains("6 类") && auto_desc.contains("diagnose") && auto_desc.contains("文档·方案·操作 doc"), "auto desc: {auto_desc}");
        // doc lane (merged 文档 / 方案 / 操作): Builder → Reviewer → deliver; no Tester by default.
        let doc = list.iter().find(|w| w["id"] == json!("doc")).expect("doc workflow");
        assert_eq!(doc["name"], json!("文档 / 方案 / 操作（Builder → Reviewer）"));
        assert_eq!(doc["roles"], json!(["builder", "reviewer"]));
        assert_eq!(doc["steps"], json!(["Builder 产出 / 执行", "Reviewer 审核 / 复核", "返工（如需）", "交付签收"]));
        let doc_stages = doc["stages"].as_array().unwrap();
        assert_eq!(doc_stages.len(), 4);
        assert_eq!(doc_stages[0]["kind"], json!("agent"));
        assert_eq!(doc_stages[0]["role"], json!("builder"));
        assert_eq!(doc_stages[1]["kind"], json!("agent"));
        assert_eq!(doc_stages[1]["role"], json!("reviewer"));
        assert_eq!(doc_stages[2]["kind"], json!("rework"));
        assert_eq!(doc_stages[3]["kind"], json!("deliver"));
        assert_eq!(doc_stages[3]["role"], Value::Null);
        assert!(!doc.to_string().contains("\"tester\""), "doc lane default stages must not include Tester");
    }

    #[test]
    fn compile_diagnose_default_plan_sets_diagnosis_and_fix_modes_and_branches() {
        let wf = base("diagnose");
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "reviewer", "human", "builder", "reviewer", "tester"]);
        let modes: Vec<&str> = plan.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(modes, vec!["diagnose", "diagnose_review", "fix_decision", "fix", "review", "test"]);
        let branches: Vec<&str> = plan.iter().map(|p| p.branch.as_str()).collect();
        assert_eq!(branches, vec!["", "", "", "fix", "fix", "fix"]);
        // The fix gate: human stage, mode/when_cond "fix_decision", no branch.
        assert_eq!(plan[2].title, "是否跟进修复（你）");
        assert_eq!(plan[2].when_cond, "fix_decision");
        assert_eq!(plan[2].branch, "");
        // Diagnose Builder gets 3 attempts for report validation; fix Builder stays 0;
        // reviewer / tester keep the gate budgets.
        assert_eq!(plan[0].max_attempts, 3);
        assert_eq!(plan[1].max_attempts, 2);
        assert_eq!(plan[3].max_attempts, 0);
        assert_eq!(plan[4].max_attempts, 2);
        assert_eq!(plan[5].max_attempts, 1);
        assert!(plan.iter().all(|p| p.key.starts_with(&format!("s{}-", p.seq))));
        // Every other workflow keeps branch = "" for every compiled stage.
        for id in ["standard", "dev", "review", "doc", "answer"] {
            assert!(compile_stage_plan(&base(id)).iter().all(|p| p.branch.is_empty()), "{id} must keep empty branches");
        }
    }

    #[test]
    fn compile_doc_lane_runs_builder_then_reviewer_without_tester() {
        // The merged doc lane (docs / plans / one-off ops) compiles to Builder → Reviewer;
        // no Tester / E2E by default (same shape ops_write needed).
        let wf = base("doc");
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "reviewer"], "doc lane default plan must not include Tester");
        let modes: Vec<&str> = plan.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(modes, vec!["build", "review"]);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].title, "Builder 产出 / 执行");
        assert_eq!(plan[1].title, "Reviewer 审核 / 复核");
        assert_eq!(plan[0].seq, 1);
        assert_eq!(plan[0].key, "s1-builder");
        assert_eq!(plan[1].seq, 2);
        assert_eq!(plan[1].key, "s2-reviewer");
        assert_eq!(plan[0].max_attempts, 0);
        assert_eq!(plan[1].max_attempts, 2);
        assert!(plan.iter().all(|p| p.branch.is_empty()));
        assert!(plan.iter().all(|p| !p.mode.starts_with("test") && p.role != "tester"));
        // Tester/E2E can still be turned on manually in the workflow editor.
        let mut opened = base("doc");
        opened["gates"] = json!({"reviewer": true, "tester": true, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&opened);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "reviewer", "tester"], "opening the Tester gate appends a Tester stage");
    }

    #[test]
    fn compile_diagnose_deploy_mode_keeps_fix_branch_on_synthesized_tester_stages() {
        let dep = compile_stage_plan_mode(&base("diagnose"), "deploy");
        let modes: Vec<&str> = dep.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(modes, vec!["diagnose", "diagnose_review", "fix_decision", "fix", "review", "test_pre", "deploy_gate", "test_e2e_remote"]);
        assert!(dep[..3].iter().all(|p| p.branch.is_empty()), "diagnosis stages before the fix gate stay branchless");
        assert!(dep[3..].iter().all(|p| p.branch == "fix"), "fix branch covers precheck / deploy gate / remote E2E");
        let mut keys: Vec<&str> = dep.iter().map(|p| p.key.as_str()).collect();
        keys.sort_unstable(); let n = keys.len(); keys.dedup(); assert_eq!(keys.len(), n, "stage keys must be unique");
    }

    #[test]
    fn validate_stage_enforces_kind_role_and_title() {
        assert!(validate_stage(0, &json!({"title": "新阶段", "kind": "agent", "role": "builder"})).is_ok());
        assert!(validate_stage(0, &json!({"title": "返工", "kind": "rework", "role": null})).is_ok());
        assert!(validate_stage(0, &json!({"title": "  ", "kind": "deliver"})).is_err());
        assert!(validate_stage(0, &json!({"title": "x", "kind": "agent"})).is_err());
        assert!(validate_stage(0, &json!({"title": "x", "kind": "bogus"})).is_err());
        assert!(validate_stage(0, &json!("not-object")).is_err());
        let ok = validate_stage(0, &json!({"title": " 审核 ", "kind": "agent", "role": "reviewer", "detail": " 说明 "})).unwrap();
        assert_eq!(ok["title"], json!("审核"));
        assert_eq!(ok["detail"], json!("说明"));
    }

    #[test]
    fn build_view_applies_structured_stage_override_and_derives_steps() {
        let ks = st(true, true, 2, 1);
        let spec = json!({"stages": [
            {"title": "Builder 产出", "kind": "agent", "role": "builder"},
            {"title": "人工确认", "kind": "gate", "role": null},
            {"title": "交付签收", "kind": "deliver", "role": null}
        ]});
        let v = build_view("doc", &base("doc"), &ks, &spec, Some(9));
        assert_eq!(v["steps"], json!(["Builder 产出", "人工确认", "交付签收"]));
        assert_eq!(v["stages"][1]["kind"], json!("gate"));
        assert_eq!(v["customizedFields"], json!(["stages"]));
        assert_eq!(v["defaults"]["stages"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn legacy_string_steps_are_upgraded_to_stages() {
        let legacy = json!({"steps": ["Builder 产出", "Reviewer 审核", "返工（如需）", "交付签收"]});
        let ss = legacy_stages_from_steps(&legacy);
        assert_eq!(ss.len(), 4);
        assert_eq!(ss[0]["role"], json!("builder"));
        assert_eq!(ss[1]["role"], json!("reviewer"));
        assert_eq!(ss[2]["kind"], json!("rework"));
        assert_eq!(ss[3]["kind"], json!("deliver"));
        assert_eq!(legacy_stages_from_steps(&json!({"steps": ["输出 review-report.md"]}))[0]["kind"], json!("artifact"));
    }
    #[test]
    fn compile_standard_runs_builder_reviewer_tester() {
        let wf = base("standard");
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "reviewer", "tester"]);
        let modes: Vec<&str> = plan.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(modes, vec!["build", "review", "test"]);
        assert_eq!(plan[0].seq, 1);
        assert_eq!(plan[0].key, "s1-builder");
        assert_eq!(plan[0].max_attempts, 0);
        assert_eq!(plan[1].max_attempts, 2);
        assert_eq!(plan[2].max_attempts, 1);
    }

    #[test]
    fn compile_dev_keeps_plan_review_and_implement_review() {
        let wf = base("dev");
        let plan = compile_stage_plan(&wf);
        let modes: Vec<&str> = plan.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(modes, vec!["align", "gate", "plan", "plan_review", "gate", "implement", "review", "test"]);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "human", "builder", "reviewer", "human", "builder", "reviewer", "tester"]);
        assert_eq!(plan.iter().map(|p| p.seq).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6, 7, 8]);
        // dev starts with a mandatory requirement-alignment confirmation, then the
        // conditional plan-confirmation gate after plan review (only if PLAN.md has pending items).
        assert_eq!(plan[0].title, "需求对齐（Builder）");
        assert_eq!(plan[1].title, "需求确认（你）");
        assert_eq!(plan[1].when_cond, "requirement_confirm");
        assert_eq!(plan[4].title, "方案确认（你）");
        assert_eq!(plan[4].when_cond, "plan_pending");
        assert_eq!(plan.iter().filter(|p| !p.when_cond.is_empty()).count(), 2);
    }

    #[test]
    fn builtin_dev_canvas_puts_human_confirm_after_agent_review_and_rework() {
        // Reviewer FAIL must be reworked by the agent first; the human only sees
        // 「方案确认（你）」 after the agent review has PASSed (and its rework branch).
        let wf = base("dev");
        let stages = stages_of(&wf);
        let pos = |title: &str| stages.iter().position(|s| s["title"] == json!(title)).unwrap_or_else(|| panic!("missing stage {title}"));
        let review = pos("方案审核（Reviewer）");
        let rework = pos("方案返工（如需）");
        let gate = pos("方案确认（你）");
        let implement = pos("开发实现（Builder）");
        assert!(review < rework && rework < gate && gate < implement, "unexpected dev order: {:?}", stages.iter().map(|s| s["title"].clone()).collect::<Vec<_>>());
        assert_eq!(stages[gate]["when"], json!("plan_pending"));
        // The compiled plan has no executable rework node, so the gate still runs
        // right after the Reviewer — but only after the Reviewer passed.
        let plan = compile_stage_plan(&wf);
        let titles: Vec<&str> = plan.iter().map(|p| p.title.as_str()).collect();
        assert_eq!(titles, vec!["需求对齐（Builder）", "需求确认（你）", "方案（Builder）", "方案审核（Reviewer）", "方案确认（你）", "开发实现（Builder）", "Code Review（Reviewer）", "Tester 验收"]);
    }

    #[test]
    fn builtin_dev_requires_requirement_alignment_and_confirm_gate_before_plan() {
        let wf = base("dev");
        let stages = stages_of(&wf);
        let titles: Vec<&str> = stages.iter().filter_map(|s| s["title"].as_str()).collect();
        assert_eq!(&titles[..2], &["需求对齐（Builder）", "需求确认（你）"]);
        assert_eq!(stages[1]["kind"], json!("gate"));
        assert_eq!(stages[1]["when"], json!("requirement_confirm"));
        assert_eq!(stages[0]["kind"], json!("agent"));
        assert_eq!(stages[0]["role"], json!("builder"));
        // The mandatory gate comes before the plan, not after it (it must confirm needs first).
        let pos = |title: &str| titles.iter().position(|t| *t == title).unwrap();
        assert!(pos("需求确认（你）") < pos("方案（Builder）"));
        let plan = compile_stage_plan(&wf);
        assert_eq!(plan[0].mode, "align");
        assert_eq!(plan[1].when_cond, "requirement_confirm");
    }

    #[test]
    fn compile_dev_without_reviewer_degrades_to_builder_then_tester() {
        let mut wf = base("dev");
        wf["gates"]["reviewer"] = json!(false);
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        let modes: Vec<&str> = plan.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(roles, vec!["builder", "tester"]);
        assert_eq!(modes, vec!["implement", "test"]);
        // No plan phase → the plan-pending gate is dropped too (never a stray human stop).
        assert!(plan.iter().all(|p| p.when_cond.is_empty()));
    }

    #[test]
    fn validate_stage_accepts_plan_pending_condition_only_on_human_gates() {
        let ok = validate_stage(0, &json!({"title":"方案确认","kind":"gate","when":"plan_pending"})).unwrap();
        assert_eq!(ok["when"], json!("plan_pending"));
        // diagnose lane: `fix_decision` is preserved on save (the canvas round-trips it).
        let fix_gate = validate_stage(0, &json!({"title":"是否跟进修复（你）","kind":"gate","role":null,"detail":"按诊断结论选择","when":"fix_decision"})).unwrap();
        assert_eq!(fix_gate["when"], json!("fix_decision"));
        let req_gate = validate_stage(0, &json!({"title":"需求确认（你）","kind":"gate","when":"requirement_confirm"})).unwrap();
        assert_eq!(req_gate["when"], json!("requirement_confirm"));
        assert_eq!(fix_gate["kind"], json!("gate"));
        assert_eq!(fix_gate["role"], Value::Null);
        // `branch` is derived at compile time, never stored on the canvas.
        let with_branch = validate_stage(0, &json!({"title":"问题定位（只查不改）","kind":"agent","role":"builder","branch":"fix"})).unwrap();
        assert!(with_branch.get("branch").is_none());
        let plain_gate = validate_stage(0, &json!({"title":"人工确认","kind":"gate"})).unwrap();
        assert!(plain_gate.get("when").is_none());
        assert!(validate_stage(0, &json!({"title":"方案","kind":"gate","when":"bogus"})).is_err());
        assert!(validate_stage(0, &json!({"title":"实现","kind":"agent","role":"builder","when":"plan_pending"})).is_err());
        assert!(validate_stage(0, &json!({"title":"定位","kind":"agent","role":"builder","when":"fix_decision"})).is_err());
        assert!(validate_stage(0, &json!({"title":"交付签收","kind":"deliver","when":"fix_decision"})).is_err());
    }

    #[test]
    fn compile_keeps_unconditional_gate_and_conditional_gate_together() {
        let mut wf = base("standard");
        wf["stages"] = json!([
            {"title":"方案（Builder）","kind":"agent","role":"builder"},
            {"title":"人工审批范围","kind":"gate","role":null,"detail":"确认范围"},
            {"title":"方案确认（你）","kind":"gate","role":null,"when":"plan_pending"},
            {"title":"交付签收","kind":"deliver","role":null}
        ]);
        wf["gates"] = json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "human", "human", "reviewer"]);
        assert_eq!(plan[1].when_cond, "");
        assert_eq!(plan[2].when_cond, "plan_pending");
    }

    #[test]
    fn compile_doc_appends_tester_when_gate_opened() {
        let mut wf = base("doc");
        wf["gates"]["tester"] = json!(true);
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "reviewer", "tester"]);
        // doc's own canvas stays intact; tester came from the gate.
        assert_eq!(plan[0].title, "Builder 产出 / 执行");
        assert_eq!(plan[2].title, "Tester 验收");
    }

    #[test]
    fn compile_answer_appends_reviewer_when_gate_opened() {
        let mut wf = base("answer");
        wf["gates"] = json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, vec!["builder", "reviewer"]);
    }

    #[test]
    fn compile_review_lane_is_review_only() {
        let mut wf = base("review");
        wf["gates"] = json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&wf);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].role, "reviewer");
        assert_eq!(plan[0].mode, "review_only");
    }

    #[test]
    fn compile_respects_custom_stage_order_and_round_overrides() {
        let mut wf = base("standard");
        wf["stages"] = json!([
            {"title": "方案设计", "kind": "agent", "role": "builder", "detail": ""},
            {"title": "先做评审", "kind": "agent", "role": "reviewer", "detail": ""},
            {"title": "人工确认", "kind": "gate", "role": null, "detail": ""},
            {"title": "交付签收", "kind": "deliver", "role": null, "detail": ""}
        ]);
        wf["gates"]["tester"] = json!(false);
        wf["gates"]["maxReviewRounds"] = json!(4);
        let plan = compile_stage_plan(&wf);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].mode, "plan");
        assert_eq!(plan[1].title, "先做评审");
        assert_eq!(plan[1].max_attempts, 4);
        assert_eq!(plan[2].role, "human");
    }

    #[test]
    fn compile_includes_human_gate_nodes_in_order() {
        let mut wf = base("doc");
        wf["stages"] = json!([
            {"title": "Builder 产出", "kind": "agent", "role": "builder", "detail": ""},
            {"title": "人工确认范围", "kind": "gate", "role": null, "detail": "确认后进入审核"},
            {"title": "Reviewer 审核", "kind": "agent", "role": "reviewer", "detail": ""},
            {"title": "交付签收", "kind": "deliver", "role": null, "detail": ""}
        ]);
        wf["gates"] = json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&wf);
        let roles: Vec<&str> = plan.iter().map(|p| p.role.as_str()).collect();
        let modes: Vec<&str> = plan.iter().map(|p| p.mode.as_str()).collect();
        assert_eq!(roles, vec!["builder", "human", "reviewer"]);
        assert_eq!(modes, vec!["build", "gate", "review"]);
        assert_eq!(plan[1].title, "人工确认范围");
    }

    #[test]
    fn validate_stage_accepts_requires_only_on_builder() {
        let ok = validate_stage(0, &json!({"title":"实现","kind":"agent","role":"builder","requires":["git_branch","git_branch"]})).unwrap();
        assert_eq!(ok["requires"], json!(["git_branch"]));
        assert!(validate_stage(0, &json!({"title":"审核","kind":"agent","role":"reviewer","requires":["git_branch"]})).is_err());
        assert!(validate_stage(0, &json!({"title":"人工门","kind":"gate","requires":["git_branch"]})).is_err());
        assert!(validate_stage(0, &json!({"title":"实现","kind":"agent","role":"builder","requires":["bogus"]})).is_err());
        assert!(validate_stage(0, &json!({"title":"实现","kind":"agent","role":"builder","requires":"git_branch"})).is_err());
    }

    #[test]
    fn compile_carries_stage_requires_into_plan() {
        let mut wf = base("standard");
        wf["stages"] = json!([
            {"title":"Builder 产出","kind":"agent","role":"builder","requires":["git_branch"]},
            {"title":"Reviewer 审核","kind":"agent","role":"reviewer","requires":["git_branch"]},
            {"title":"交付签收","kind":"deliver","role":null}
        ]);
        wf["gates"] = json!({"reviewer": true, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&wf);
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].requires, vec!["git_branch"]);
        assert!(plan[1].requires.is_empty(), "reviewer requires must be ignored (only Builder can declare)");
    }

    #[test]
    fn compile_gives_builder_with_requires_a_three_attempt_budget() {
        let mut wf = base("standard");
        wf["stages"] = json!([
            {"title":"Builder 产出","kind":"agent","role":"builder","requires":["git_branch"]},
            {"title":"交付签收","kind":"deliver","role":null}
        ]);
        wf["gates"] = json!({"reviewer": false, "tester": false, "maxReviewRounds": 2, "maxTestRounds": 1});
        let plan = compile_stage_plan(&wf);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].requires, vec!["git_branch"]);
        assert_eq!(plan[0].max_attempts, 3);
    }

    fn auto_test_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(r#"
            CREATE TABLE groups(id TEXT PRIMARY KEY, name TEXT);
            CREATE TABLE workflow_configs(group_id TEXT NOT NULL, workflow_id TEXT NOT NULL, spec TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(group_id, workflow_id));
        "#).unwrap();
        conn.execute("INSERT INTO groups(id,name) VALUES('default','默认空间')", []).unwrap();
        conn.execute("INSERT INTO groups(id,name) VALUES('grp_other','团队空间')", []).unwrap();
        conn
    }

    #[test]
    fn auto_workflow_config_is_per_group_overridable_and_resettable() {
        let conn = auto_test_conn();
        let cfg = Config::load();
        // Defaults: CR → review; not customized yet.
        let a = get_workflow(&conn, &cfg, "default", "auto").unwrap();
        assert_eq!(a["customized"], json!(false));
        assert_eq!(a["fallback"], json!("standard"));
        assert_eq!(resolve_workflow_for_task(&conn, "default", Some("auto"), "帮我CR一下这个分支"), "review");
        // Customize default: 整理 → answer, fallback → doc.
        let mut patch = Map::new();
        patch.insert("rules".into(), json!([{"workflow": "answer", "keywords": ["整理"]}]));
        patch.insert("fallback".into(), json!("doc"));
        let saved = save_auto_workflow(&conn, &cfg, "default", &patch).unwrap();
        assert_eq!(saved["customized"], json!(true));
        assert_eq!(saved["fallback"], json!("doc"));
        assert_eq!(saved["rules"][0]["workflow"], json!("answer"));
        assert_eq!(resolve_workflow_for_task(&conn, "default", Some("auto"), "帮我整理这份材料"), "answer");
        assert_eq!(resolve_workflow_for_task(&conn, "default", Some("auto"), "随便写点"), "doc");
        // Preview diagnostics (no task created): which rule / keyword matched or fallback.
        let hit = preview_auto_workflow(&conn, "default", "帮我整理这份材料", None).unwrap();
        assert_eq!(hit["workflow"], json!("answer"));
        assert_eq!(hit["matchedRule"], json!(0));
        assert_eq!(hit["matchedKeyword"], json!("整理"));
        assert_eq!(hit["fallbackUsed"], json!(false));
        let fb = preview_auto_workflow(&conn, "default", "随便写点", None).unwrap();
        assert_eq!(fb["workflow"], json!("doc"));
        assert_eq!(fb["fallbackUsed"], json!(true));
        // Another group is unaffected.
        assert_eq!(resolve_workflow_for_task(&conn, "grp_other", Some("auto"), "帮我整理这份材料"), "standard");
        assert_eq!(resolve_workflow_for_task(&conn, "grp_other", Some("auto"), "帮我CR一下"), "review");
        // Explicit workflow always wins.
        assert_eq!(resolve_workflow_for_task(&conn, "default", Some("standard"), "帮我整理"), "standard");
        // Reset restores built-in defaults.
        let reset = reset_auto_workflow(&conn, &cfg, "default").unwrap();
        assert_eq!(reset["customized"], json!(false));
        assert_eq!(resolve_workflow_for_task(&conn, "default", Some("auto"), "帮我CR一下"), "review");
    }

    #[test]
    fn auto_workflow_config_validation_and_default_equivalence() {
        let conn = auto_test_conn();
        let cfg = Config::load();
        for bad in [
            json!({"rules": [{"workflow": "unknown", "keywords": ["x"]}], "fallback": "standard"}),
            json!({"rules": [{"workflow": "review", "keywords": []}], "fallback": "standard"}),
            json!({"rules": [], "fallback": "nope"}),
            json!({"rules": "x", "fallback": "standard"}),
        ] {
            let m = bad.as_object().unwrap();
            assert!(save_auto_workflow(&conn, &cfg, "default", m).is_err(), "should reject {bad}");
        }
        // Saving the built-in defaults removes the override instead of pinning it.
        let defs = crate::prompts::default_auto_workflow_config();
        let mut patch = Map::new();
        patch.insert("rules".into(), defs["rules"].clone());
        patch.insert("fallback".into(), defs["fallback"].clone());
        let v = save_auto_workflow(&conn, &cfg, "default", &patch).unwrap();
        assert_eq!(v["customized"], json!(false));
        assert!(stored_override(&conn, "default", "auto").is_none());
        // Empty rules are allowed: auto always uses the fallback workflow.
        let mut only_fb = Map::new();
        only_fb.insert("rules".into(), json!([]));
        only_fb.insert("fallback".into(), json!("review"));
        let v = save_auto_workflow(&conn, &cfg, "default", &only_fb).unwrap();
        assert_eq!(v["rules"], json!([]));
        assert_eq!(resolve_workflow_for_task(&conn, "default", Some("auto"), "随便写什么"), "review");
    }



    #[test]
    fn deploy_mode_expands_tester_into_predeploy_gate_and_remote_e2e() {
        let wf = builtin("dev").unwrap();
        let local = compile_stage_plan_mode(&wf, "local");
        assert_eq!(local.iter().filter(|p| p.role == "tester").count(), 1);
        assert!(local.iter().any(|p| p.mode == "test"));
        assert!(!local.iter().any(|p| p.mode == "deploy_gate"));
        let dep = compile_stage_plan_mode(&wf, "deploy");
        let modes: Vec<&str> = dep.iter().map(|p| p.mode.as_str()).collect();
        let pre = modes.iter().position(|m| *m == "test_pre").expect("test_pre");
        let gate = modes.iter().position(|m| *m == "deploy_gate").expect("deploy_gate");
        let e2e = modes.iter().position(|m| *m == "test_e2e_remote").expect("test_e2e_remote");
        assert!(pre < gate && gate < e2e, "order must be precheck -> deploy gate -> remote e2e");
        assert_eq!(dep.iter().filter(|p| p.role == "tester").count(), 2);
        let mut keys: Vec<&str> = dep.iter().map(|p| p.key.as_str()).collect();
        keys.sort_unstable(); let n = keys.len(); keys.dedup(); assert_eq!(keys.len(), n, "stage keys must be unique");
        assert_eq!(dep.last().map(|p| p.mode.as_str()), Some("test_e2e_remote"));
    }
}
