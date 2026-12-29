// Stage engine v1 — executes the workflow canvas as a durable stage plan.
//
// The design follows a compact skeleton: fixed stage slots, a gate per stage,
// rework on the same work item, human gates, and an audit sweep for stuck work.
// This module turns that skeleton from prompt conventions into data:
//
//   WorkflowDefinition.stages (the editable canvas)  ->  compiled plan -> task_stages
//   each execution of a stage                       ->  stage_attempts (+ gate result)
//   reviewer / tester verdict                       ->  PASS | FAIL (fail closed)
//   FAIL within budget                              ->  same stage retried by a new
//                                                       attempt after the producer reworks
//   FAIL at budget / NEEDS_USER / E2E BLOCKED       ->  decision_requests + needs_input
//   all stages passed                               ->  finish_delivered -> awaiting_signoff
//
// Task = the parent work item. StageInstance = stage slot. Attempt = run.
// The engine owns transitions; the model only produces & judges inside a stage.

use serde_json::{json, Value};

use crate::db::*;
use crate::prompts::*;
use crate::state::AppState;
use crate::verify;
use crate::pipeline::role_prompt_args;
use crate::workflows::{compile_stage_plan, compile_stage_plan_mode, workflow_for_task, PlanStage, STAGE_ENGINE_VERSION};

fn s(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn i(v: &Value, k: &str) -> i64 { v.get(k).and_then(|x| x.as_i64()).unwrap_or(0) }
fn trunc(t: &str, n: usize) -> String { t.chars().take(n).collect() }

pub fn is_stage_engine(wf: &Value) -> bool {
    wf.get("engine").and_then(|v| v.as_str()) == Some(STAGE_ENGINE_VERSION)
}

/// Attempt budget check shared by Reviewer / Tester stages. Builder stages have
/// limit 0 (unlimited; they are driven by the review/test loop).
pub fn attempt_limit_reached(attempt_no: i64, limit: i64) -> bool {
    limit > 0 && attempt_no >= limit
}

// ---------------------------------------------------------------------------
// Plan-pending gate helpers
//
// A `when_cond = "plan_pending"` human gate checks PLAN.md after the plan review:
// if the 「待确认项」 section lists real items, the engine opens a DecisionRequest with
// those items and waits; if it is empty / 「无」, the gate auto-passes.
// ---------------------------------------------------------------------------

fn heading_parts(line: &str) -> Option<(usize, String)> {
    let t = line.trim_start();
    if !t.starts_with('#') { return None; }
    let level = t.chars().take_while(|c| *c == '#').count();
    if level == 0 || level > 6 { return None; }
    let rest = t[level..].trim();
    if rest.is_empty() { return None; }
    Some((level, rest.to_string()))
}

fn pending_heading_score(title: &str) -> i32 {
    let t: String = title.chars().filter(|c| !c.is_whitespace()).collect();
    let dedicated = t.contains("待确认项") || t.contains("待确认事项") || t.contains("待确认清单") || t.contains("需确认项") || t.contains("需要确认") || t.contains("开放问题") || t.contains("待定项");
    if !dedicated { return 0; }
    // A stand-alone 「待确认项」 subsection is the strongest signal. A combined
    // 「风险与待确认项」 section is still accepted when no dedicated subsection exists.
    if t.contains("风险") { 1 } else { 2 }
}

fn pending_list_item(line: &str) -> Option<&str> {
    let t = line.trim();
    for p in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(p) {
            let r = rest.trim();
            if !r.is_empty() { return Some(r); }
        }
    }
    let mut saw_digit = false;
    for (i, ch) in t.char_indices() {
        if ch.is_ascii_digit() { saw_digit = true; continue; }
        if saw_digit && (ch == '.' || ch == ')' || ch == '、') {
            let rest = t[i + ch.len_utf8()..].trim_start();
            if !rest.is_empty() { return Some(rest); }
        }
        break;
    }
    // 中文括号编号：`（1）xxx` / `(1) xxx`
    let first = t.chars().next();
    if matches!(first, Some('（' | '(')) {
        let after_open = &t[first.unwrap().len_utf8()..];
        let digits_end = after_open.char_indices().take_while(|(_, c)| c.is_ascii_digit()).last().map(|(i, c)| i + c.len_utf8());
        if let Some(de) = digits_end.filter(|n| *n > 0) {
            let tail = &after_open[de..];
            if matches!(tail.chars().next(), Some('）' | ')')) {
                let rest = tail[tail.chars().next().unwrap().len_utf8()..].trim();
                if !rest.is_empty() { return Some(rest); }
            }
        }
    }
    None
}

fn is_placeholder_pending(text: &str) -> bool {
    let clean: String = text.chars().filter(|c| !c.is_whitespace() && !matches!(c, '。' | '.' | '；' | ';' | '、' | '*' | '`' | '_' | '-' | '—' | ':' | '：')).collect();
    matches!(clean.to_lowercase().as_str(), "" | "无" | "暂无" | "没有" | "无待确认项" | "暂无待确认项" | "无待确认事项" | "暂无待确认事项" | "none" | "n/a" | "na")
}

/// Extract the list items of the best 「待确认项」 section in PLAN.md content.
/// Returns an empty vec when the section is missing, says 「无」, or has only empty items.
pub fn extract_pending_items(md: &str) -> Vec<String> {
    let lines: Vec<&str> = md.lines().collect();
    let mut best: Option<(usize, i32, usize)> = None; // (line index, score, heading level)
    for (idx, line) in lines.iter().enumerate() {
        if let Some((level, title)) = heading_parts(line) {
            let score = pending_heading_score(&title);
            if score == 0 { continue; }
            let better = match best {
                None => true,
                Some((_, bs, bl)) => score > bs || (score == bs && level >= bl),
            };
            if better { best = Some((idx, score, level)); }
        }
    }
    let Some((start, _, level)) = best else { return vec![] };
    let mut items: Vec<String> = vec![];
    // (indent of the item marker, accumulated item text)
    let mut cur: Option<(usize, String)> = None;
    let mut blank_seen = false;
    let mut in_code = false;
    let flush = |items: &mut Vec<String>, cur: &mut Option<(usize, String)>| {
        if let Some((_, c)) = cur.take() { if !is_placeholder_pending(&c) { items.push(c); } }
    };
    for line in lines.iter().skip(start + 1) {
        let trimmed = line.trim();
        if trimmed.starts_with("```") { in_code = !in_code; continue; }
        if in_code { continue; }
        if let Some((l, _)) = heading_parts(line) {
            if l <= level { break; }
            flush(&mut items, &mut cur);
            blank_seen = false;
            continue;
        }
        let indent = line.chars().take_while(|c| c.is_whitespace()).count();
        if let Some(text) = pending_list_item(trimmed) {
            // A nested list item (more indented than the current one) belongs to the
            // current question (e.g. 「要确认什么 / 默认建议」 sub-bullets), not a new item.
            if let Some((ci, c)) = cur.as_mut() {
                if indent > *ci {
                    if c.chars().count() < 600 { c.push_str("；"); c.push_str(text); }
                    blank_seen = false;
                    continue;
                }
                flush(&mut items, &mut cur);
            }
            cur = Some((indent, text.to_string()));
            blank_seen = false;
        } else if trimmed.is_empty() {
            blank_seen = true;
        } else if let Some((_, c)) = cur.as_mut() {
            if blank_seen {
                // A paragraph after the list closes the current item and is ignored.
                flush(&mut items, &mut cur);
                blank_seen = false;
            } else if c.chars().count() < 600 {
                c.push(' ');
                c.push_str(trimmed);
            }
        }
    }
    flush(&mut items, &mut cur);
    items.into_iter().map(|x| x.chars().take(400).collect::<String>()).collect()
}

/// Read `PLAN.md` from a task workspace and return its pending-confirmation items.
pub fn plan_pending_items(workspace: &str) -> Vec<String> {
    let path = std::path::Path::new(workspace).join("PLAN.md");
    std::fs::read_to_string(path).map(|md| extract_pending_items(&md)).unwrap_or_default()
}


// ---------------------------------------------------------------------------
// Requirement alignment (dev workflow, before the plan)
//
// The Builder writes REQUIREMENTS.md — a one-page, user-confirmable restatement of the
// task (goal, delivery scope per repo, key behaviour scenarios, AC list, default
// assumptions, out-of-scope, questions). The engine validates its shape and then blocks
// on the `requirement_confirm` gate: the user confirms (or asks for a revision) before
// any plan or code is written. See `builder_align_prompt` / `builder_align_fix_prompt`.
// ---------------------------------------------------------------------------

pub fn requirement_doc_path(workspace: &str) -> std::path::PathBuf {
    std::path::Path::new(workspace).join("REQUIREMENTS.md")
}

/// Shape checks for the requirement alignment doc. Returns human-readable issues to feed
/// back to the requirement-alignment Builder; an empty vector means it can be shown to the
/// user at the `requirement_confirm` gate.
pub fn requirement_doc_issues(workspace: &str) -> Vec<String> {
    let md = match std::fs::read_to_string(requirement_doc_path(workspace)) {
        Ok(m) => m,
        Err(_) => return vec!["缺少 REQUIREMENTS.md（需求对齐单）：先按 7 节写出它".to_string()],
    };
    if md.trim().is_empty() { return vec!["REQUIREMENTS.md 为空".to_string()]; }
    let mut issues: Vec<String> = vec![];
    let n = md.chars().count();
    if n < 200 { issues.push(format!("REQUIREMENTS.md 太短（{n} 字）：需要写清 7 节需求对齐内容")); }
    if n > 4000 { issues.push(format!("REQUIREMENTS.md 太长（{n} 字，要求 ≤4000 字 / 一页）：请精简后重写")); }
    let sections: [(&str, &[&str]); 7] = [
        ("目标复述", &["目标复述", "目标"]),
        ("交付面（逐仓库）", &["交付面"]),
        ("关键行为场景", &["行为场景", "关键场景"]),
        ("验收标准", &["验收标准"]),
        ("默认假设", &["默认假设"]),
        ("这次不做", &["这次不做"]),
        ("需要你确认", &["需要你确认", "需要确认"]),
    ];
    for (label, keys) in sections {
        if !keys.iter().any(|k| md.contains(k)) { issues.push(format!("缺少「{label}」小节")); }
    }
    if !md.lines().any(|l| { let t = l.trim(); t.starts_with("- AC") || t.starts_with("* AC") || t.contains("AC-1") }) {
        issues.push("验收标准缺少 AC 编号（AC-1、AC-2…）".to_string());
    }
    let table_row = md.lines().any(|l| {
        let t = l.trim();
        t.starts_with('|') && t.matches('|').count() >= 4 && !t.contains("---")
            && !t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
    });
    if !table_row { issues.push("关键行为场景需用表格列出（场景 | 期望结果 | 依据）".to_string()); }
    if let Ok(rd) = std::fs::read_dir(std::path::Path::new(workspace).join("repos")) {
        let mut names: Vec<String> = rd.flatten().filter(|e| e.path().join(".git").exists())
            .map(|e| e.file_name().to_string_lossy().to_string()).collect();
        names.sort();
        for name in names {
            if !md.contains(&name) { issues.push(format!("需求对齐的「交付面」没有点名仓库 {name}：改或不改都必须写明")); }
        }
    }
    issues
}

/// Whether a reply at the `requirement_confirm` gate is an explicit, pure confirmation.
/// Anything else (including mixed "确认，但……" / questions / revisions) is treated as a
/// revision request: conservative on purpose — the cost is one more confirmation round.
pub fn is_requirement_confirmation(text: &str) -> bool {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let t = t.trim_matches(|c: char| "。.，,！!～~…:：".contains(c)).to_lowercase();
    if t.is_empty() { return false; }
    if ["但是", "不过", "但要", "要改", "修改", "不对", "不是", "不行", "不确认", "不确定", "不能", "不可以", "别", "换", "删", "加", "改", "?", "？", "不"]
        .iter().any(|w| t.contains(w)) { return false; }
    const EXACT: &[&str] = &["确认", "确认继续", "同意", "可以", "没问题", "ok", "okay", "好的", "好", "按这个来", "按此执行", "按此开工", "继续", "开始", "开工", "通过", "嗯"];
    if EXACT.contains(&t.as_str()) { return true; }
    const PREFIXES: &[&str] = &["确认", "同意", "可以", "没问题", "按这个", "按此", "好的", "ok"];
    t.chars().count() <= 16 && PREFIXES.iter().any(|p| t.starts_with(p))
}

fn requirement_confirm_question(workspace: &str) -> String {
    let md = std::fs::read_to_string(requirement_doc_path(workspace)).unwrap_or_default();
    let body: String = md.chars().take(5000).collect();
    format!("【需求确认】下面是需求对齐单，确认后才会进入方案和实现。\n\n{}\n\n—— 同意请只回复「确认」；要修改就直接说修改意见，系统会先更新需求对齐单、再请你确认。确认前不会进入方案 / 实现。", body.trim())
}

// ---------------------------------------------------------------------------
// Stage plan persistence
// ---------------------------------------------------------------------------
pub fn ensure_stage_plan(conn: &rusqlite::Connection, task_id: &str, plan: &[PlanStage]) {
    if q1(conn, "SELECT id FROM task_stages WHERE task_id=? LIMIT 1", &[&task_id]).is_some() { return; }
    for p in plan {
        let id = new_id("stage");
        let _ = conn.execute(
            "INSERT INTO task_stages(id,task_id,seq,stage_key,title,detail,role,mode,status,attempt_count,max_attempts,feedback,feedback_kind,requires,when_cond,branch) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, task_id, p.seq, p.key, p.title, p.detail, p.role, p.mode, "pending", 0i64, p.max_attempts, "", "", json!(p.requires).to_string(), p.when_cond, p.branch],
        );
    }
}

/// What `/api/tasks/{id}` exposes: stage instances with their attempts + decisions.
pub fn stage_engine_view(conn: &rusqlite::Connection, task_id: &str) -> Value {
    let rows = q(conn, "SELECT * FROM task_stages WHERE task_id=? ORDER BY seq", &[&task_id]);
    let stages: Vec<Value> = rows.into_iter().map(|mut r| {
        let sid = s(&r, "id");
        let attempts: Vec<Value> = q(conn, "SELECT * FROM stage_attempts WHERE stage_id=? ORDER BY attempt_no", &[&sid]).into_iter().map(|mut a| {
            if let Some(g) = a.get("gate").and_then(|v| v.as_str()).and_then(|g| serde_json::from_str::<Value>(g).ok()) { a["gate"] = g; } else { a["gate"] = Value::Null; }
            a
        }).collect();
        r["attempts"] = json!(attempts);
        if let Some(v) = r.get("requires").and_then(|x| x.as_str()).and_then(|x| serde_json::from_str::<Value>(x).ok()) { r["requires"] = v; } else { r["requires"] = json!([]); }
        r
    }).collect();
    let decisions = q(conn, "SELECT * FROM decision_requests WHERE task_id=? ORDER BY created_at", &[&task_id]);
    let deliverables = crate::deliverables::list_deliverables(conn, task_id);
    json!({"engine": STAGE_ENGINE_VERSION, "stages": stages, "decisions": decisions, "deliverables": deliverables})
}

fn load_stages(conn: &rusqlite::Connection, task_id: &str) -> Vec<Value> {
    q(conn, "SELECT * FROM task_stages WHERE task_id=? ORDER BY seq", &[&task_id])
}

/// Stages that still need work. `skipped` is a terminal branch state (the user chose
/// "无需跟进" so the fix branch never ran); it must not count as pending or be revived by
/// rework/reopen logic.
fn stage_open(v: &Value) -> bool { !matches!(s(v, "status").as_str(), "passed" | "skipped") }

fn add_event_conn(conn: &rusqlite::Connection, task_id: &str, kind: &str, text: &str, meta: Value) {
    add_event(conn, task_id, kind, text, Some(meta));
}

fn create_decision(conn: &rusqlite::Connection, task_id: &str, stage_id: &str, kind: &str, question: &str, options: Value, resume_to: &str) -> String {
    let id = new_id("decision");
    let _ = conn.execute(
        "INSERT INTO decision_requests(id,task_id,stage_id,kind,question,options,resume_to,status,created_at) VALUES(?,?,?,?,?,?,?,?,?)",
        rusqlite::params![id, task_id, stage_id, kind, question, options.to_string(), resume_to, "open", now_ms()],
    );
    id
}

// ---------------------------------------------------------------------------
// Pending user inputs (returns, answers, mid-flight feedback)
// ---------------------------------------------------------------------------
fn inputs_text(rows: &[Value]) -> String {
    rows.iter().map(|r| s(r, "text")).filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

fn inputs_kind(rows: &[Value]) -> String {
    // Prefer the semantic kind of the newest input (answer / signoff_fix / retry / steer).
    rows.last().map(|r| s(r, "kind")).unwrap_or_else(|| "steer".into())
}

/// Reset the last Builder stage and everything after it: used for `return`,
/// mid-flight feedback and human "continue after escalation". Reuses the same
/// Task + same StageInstance (rework reuses the original stage, not a new one).
fn reopen_from_last_builder(conn: &rusqlite::Connection, task_id: &str, text: &str, kind: &str) -> bool {
    let stages = load_stages(conn, task_id);
    // Normally rewind to the last Builder. Review-only workflows have no Builder, so rewind
    // to the Reviewer stage instead — otherwise returning a review task would silently
    // re-deliver the old report without re-reviewing.
    let target = stages.iter().rev().find(|x| s(x, "role") == "builder").cloned()
        .or_else(|| stages.iter().rev().find(|x| s(x, "role") == "reviewer").cloned());
    let Some(target) = target else { return false; };
    let tseq = i(&target, "seq");
    for st in &stages {
        if i(st, "seq") >= tseq {
            // Keep attempt_count for reviewer/tester so the next attempt_no is unique
            // (stage_attempts has UNIQUE(stage_id, attempt_no)); grow the budget instead so
            // a user-returned stage gets a fresh full round without overwriting history.
            let _ = conn.execute(
                "UPDATE task_stages SET status='pending', ended_at=NULL, verdict=NULL, summary=NULL, feedback='', feedback_kind='', max_attempts=CASE WHEN role IN ('reviewer','tester') AND attempt_count>0 AND max_attempts>0 THEN max_attempts+attempt_count ELSE max_attempts END WHERE id=?",
                &[&s(st, "id")],
            );
        }
    }
    let _ = conn.execute("UPDATE task_stages SET feedback=?, feedback_kind=? WHERE id=?", rusqlite::params![text, kind, s(&target, "id")]);
    add_event_conn(conn, task_id, "stage_reopened", &format!("用户反馈 → 重开「{}」及其后的阶段（复用原阶段，不新建任务）", s(&target, "title")), json!({"stageId": s(&target, "id"), "kind": kind}));
    true
}

fn append_builder_feedback(conn: &rusqlite::Connection, stage: &Value, text: &str, kind: &str) {
    let old = s(stage, "feedback");
    let combined = if old.trim().is_empty() { text.to_string() } else { format!("{}\n\n【用户补充】{}", old, text) };
    let _ = conn.execute("UPDATE task_stages SET feedback=?, feedback_kind=? WHERE id=?", rusqlite::params![combined, kind, s(stage, "id")]);
}

/// Attach a pending user input to the current unfinished stage when that stage has not
/// started its next attempt yet. Builder gets the normal follow-up feedback; a pending
/// Reviewer/Tester attempt gets the input as a steering supplement instead of rewinding the
/// whole pipeline to Builder (which caused an unnecessary Builder → Reviewer → Tester round
/// for a late/second interjection). Returns false when the caller should fall back to reopen.
fn append_pending_feedback(conn: &rusqlite::Connection, stage: &Value, text: &str, kind: &str) -> bool {
    if s(stage, "status") == "running" { return false; }
    match s(stage, "role").as_str() {
        "builder" => { append_builder_feedback(conn, stage, text, kind); true }
        "reviewer" | "tester" => { append_builder_feedback(conn, stage, text, "steer"); true }
        _ => false,
    }
}

fn latest_stage_attempt(conn: &rusqlite::Connection, stage_id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM stage_attempts WHERE stage_id=? ORDER BY attempt_no DESC LIMIT 1", &[&stage_id])
}

fn attempt_gate_source(att: &Value) -> String {
    if let Some(g) = att.get("gate").and_then(|v| v.as_str()).and_then(|x| serde_json::from_str::<Value>(x).ok()) {
        let src = s(&g, "source");
        if !src.is_empty() { return src; }
    }
    let gk = s(att, "gate_kind");
    gk.strip_prefix("e2e:").unwrap_or("").to_string()
}

/// Which E2E-gate failures can be cleared by a human waiver without hiding a real
/// deliverable failure? Only "no usable E2E report/attestation" sources. A failed
/// `report` gate (real failed checks / missing evidence) or a non-E2E verdict failure
/// must keep its normal rework/escalation path.
fn attempt_is_waivable_e2e(att: &Value) -> bool {
    matches!(attempt_gate_source(att).as_str(), "e2e-missing" | "missing-report" | "e2e-attestation-missing" | "e2e-browser-missing")
}

fn tester_last_attempt_is_waivable_e2e_gate(conn: &rusqlite::Connection, stage_id: &str) -> bool {
    latest_stage_attempt(conn, stage_id).map(|a| attempt_is_waivable_e2e(&a)).unwrap_or(false)
}

/// Explicit human E2E waiver on a Tester escalation/blocked answer.
///
/// The user's wording ("这个任务不需要e2e") is an exemption, not a revision request:
/// it must NOT rewind to Builder → Reviewer → Tester. Record `tasks.e2e_waived`, then
/// - if the last Tester run already ended with an explicit text `VERDICT: PASS`, honour
///   that verdict (the only reason it failed was the platform E2E gate) and let the
///   engine deliver;
/// - otherwise retry ONLY the Tester stage with the waiver-aware prompt.
fn apply_e2e_waiver(conn: &rusqlite::Connection, task_id: &str, stage: &Value, text: &str) -> &'static str {
    let now = now_ms();
    let sid = s(stage, "id");
    let _ = conn.execute("UPDATE tasks SET e2e_waived=1, e2e_waiver_reason=?, e2e_waived_at=? WHERE id=?", rusqlite::params![text, now, task_id]);
    let last = latest_stage_attempt(conn, &sid);
    let last_attempt_id = last.as_ref().map(|a| s(a, "id")).unwrap_or_default();
    let last_run_id = last.as_ref().map(|a| s(a, "run_id")).unwrap_or_default();
    let mut text_pass = false;
    let mut explicit = false;
    if !last_run_id.is_empty() {
        if let Some(run) = q1(conn, "SELECT output FROM runs WHERE id=?", &[&last_run_id]) {
            let (p, e) = crate::pipeline::parse_verdict(&s(&run, "output"));
            text_pass = p; explicit = e;
        }
    }
    add_event_conn(conn, task_id, "e2e_waived", &format!("用户已豁免 E2E 验收：{}", trunc(text, 200)), json!({"reason": text, "stageId": sid, "attemptId": last_attempt_id, "testerTextPass": text_pass, "testerExplicit": explicit}));
    if explicit && text_pass {
        let summary = format!("用户已豁免 E2E 验收（{}）；按本轮 Tester 文本结论 VERDICT: PASS 通过验收，不再要求 puck.verify.json / verification/report.json。", trunc(text, 200));
        let gate = json!({"pass": true, "verdict": "PASS", "source": "human-waiver", "waived": true, "waiverReason": text, "textVerdict": "PASS", "explicit": true});
        let _ = conn.execute("UPDATE stage_attempts SET status='passed', verdict='PASS', gate_kind='e2e:human-waiver', gate=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![gate.to_string(), summary, now, last_attempt_id]);
        let _ = conn.execute("UPDATE task_stages SET status='passed', verdict='PASS', summary=?, ended_at=?, feedback='', feedback_kind='' WHERE id=?", rusqlite::params![summary, now, sid]);
        let _ = conn.execute("UPDATE tasks SET test_summary=? WHERE id=?", rusqlite::params![summary, task_id]);
        add_event_conn(conn, task_id, "stage_passed", &format!("阶段「{}」· 用户豁免 E2E 后按 Tester 文本结论 PASS 通过", s(stage, "title")), json!({"stageId": sid, "attemptId": last_attempt_id, "waived": true}));
        "passed"
    } else {
        let fb = format!("用户已豁免 E2E 验收：{}。请按交付物本身的验收项逐项核对（文件可打开、内容完整、数据自洽、覆盖用户委托）；不要再要求 puck.verify.json / verification/report.json，也不要因缺少 E2E 报告判 FAIL；写 verification/acceptance.md 并给出 VERDICT。", trunc(text, 300));
        let _ = conn.execute("UPDATE task_stages SET status='pending', verdict=NULL, summary=NULL, feedback=?, feedback_kind='e2e_waiver', ended_at=NULL, max_attempts=CASE WHEN max_attempts>0 THEN max_attempts+1 ELSE 1 END WHERE id=?", rusqlite::params![fb, sid]);
        add_event_conn(conn, task_id, "stage_reopened", &format!("用户豁免 E2E → 仅重跑 Tester「{}」（不重走 Builder/Reviewer）", s(stage, "title")), json!({"stageId": sid, "waived": true, "retry": "tester"}));
        "retest"
    }
}

/// Resume a task that was waiting on a DecisionRequest. One human reply maps to
/// exactly one resume: question → rerun that stage; escalation → open one more
/// round and rework from the producer; blocked → retry the blocked stage.
fn resume_after_input(conn: &rusqlite::Connection, task_id: &str, text: &str, kind: &str) {
    let open = q1(conn, "SELECT * FROM decision_requests WHERE task_id=? AND status='open' ORDER BY created_at DESC LIMIT 1", &[&task_id]);
    if let Some(dr) = open {
        let did = s(&dr, "id");
        let dkind = s(&dr, "kind");
        let _ = conn.execute("UPDATE decision_requests SET status='answered', answer=?, answered_at=? WHERE id=?", rusqlite::params![text, now_ms(), did]);
        let stage = q1(conn, "SELECT * FROM task_stages WHERE id=?", &[&s(&dr, "stage_id")]);
        if let Some(st) = stage {
            let sid = s(&st, "id");
            let wfid = get_task(conn, task_id).map(|t| s(&t, "workflow")).unwrap_or_default();
            let waiver_allowed = verify::e2e_waiver_allowed(&wfid);
            // Explicit E2E waiver answers never trigger a Builder→Reviewer→Tester round:
            // record the human exemption and either honour the existing Tester PASS text
            // verdict or retry the Tester stage only.
            if waiver_allowed && s(&st, "role") == "tester" && tester_last_attempt_is_waivable_e2e_gate(conn, &sid) && verify::is_e2e_waiver_text(text) {
                let outcome = apply_e2e_waiver(conn, task_id, &st, text);
                add_event_conn(conn, task_id, "decision_answered", &format!("收到人工答复（{}）：{}", dkind, trunc(text, 160)), json!({"decisionId": did, "kind": dkind, "answer": text, "waiver": outcome}));
                return;
            }
            if dkind == "deploy_gate" {
                // Structured deploy gate reply: either explicit E2E waiver or URL + per-repo
                // deploy commits. Anything else keeps the stage pending so the gate asks again.
                let task_now = get_task(conn, task_id).unwrap_or(Value::Null);
                if waiver_allowed && verify::is_e2e_waiver_text(text) {
                    apply_deploy_waiver(conn, task_id, &st, text);
                    add_event_conn(conn, task_id, "decision_answered", &format!("收到人工答复（deploy_gate）：{}", trunc(text, 160)), json!({"decisionId": did, "kind": dkind, "answer": text, "waiver": "e2e"}));
                    return;
                }
                match parse_deploy_reply(conn, &task_now, text) {
                    Ok(saved) => {
                        let sid = s(&st, "id");
                        let _ = conn.execute("UPDATE tasks SET e2e_deploy=?, updated_at=? WHERE id=?", rusqlite::params![saved.to_string(), now_ms(), task_id]);
                        let summary = format!("人工确认部署：{}（{} 个 repo commit）", s(&saved, "url"), saved.get("commits").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0));
                        mark_stage_passed(conn, &st, &summary, "HUMAN", &json!({"pass": true, "verdict": "HUMAN", "deploy": saved, "mode": "deploy_gate"}));
                        let _ = conn.execute("UPDATE decision_requests SET status='answered', answer=?, answered_at=? WHERE task_id=? AND status='open' AND kind='deploy_gate'", rusqlite::params![text, now_ms(), task_id]);
                        add_event_conn(conn, task_id, "deploy_confirmed", &format!("部署确认：{}", s(&saved, "url")), json!({"deploy": saved, "via": "chat"}));
                        add_event_conn(conn, task_id, "decision_answered", &format!("收到人工答复（deploy_gate）：{}", trunc(text, 160)), json!({"decisionId": did, "kind": dkind, "answer": text}));
                    }
                    Err(e) => {
                        // Re-open the deploy gate so the next loop asks again with the reason.
                        let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='answer', ended_at=NULL WHERE id=?", rusqlite::params![format!("部署确认未通过：{}。请回复：已部署 <URL> repo=<commit> ...", e), sid]);
                        add_event_conn(conn, task_id, "deploy_confirm_invalid", &format!("部署确认信息无效：{}", trunc(&e, 240)), json!({"decisionId": did, "error": e}));
                        add_event_conn(conn, task_id, "decision_answered", &format!("收到人工答复（deploy_gate）：{}", trunc(text, 160)), json!({"decisionId": did, "kind": dkind, "answer": text, "accepted": false}));
                        // Note: the answered decision is closed; the next deploy-gate attempt opens a new one.
                    }
                }
                return;
            }
            if dkind == "requirement_gate" {
                // Requirement confirmation gate (dev): only an explicit confirmation passes.
                // Any other reply is a revision request → the requirement-alignment Builder
                // updates REQUIREMENTS.md, the engine validates it again and the same gate
                // stops the user again. No plan / code is produced before confirmation.
                if is_requirement_confirmation(text) {
                    let summary = format!("用户确认需求对齐单：{}", trunc(text, 200));
                    let _ = conn.execute("UPDATE task_stages SET status='passed', verdict='HUMAN', summary=?, ended_at=? WHERE id=?", rusqlite::params![summary, now_ms(), sid]);
                    add_event_conn(conn, task_id, "requirement_confirmed", &format!("需求确认门已确认：{}", trunc(text, 160)), json!({"stageId": sid, "decisionId": did, "answer": text}));
                    add_event_conn(conn, task_id, "stage_passed", &format!("人工门「{}」已确认 → 自动进入方案阶段", s(&st, "title")), json!({"stageId": sid, "answer": text}));
                } else {
                    let fb = format!("用户在需求确认门没有确认，提出修改意见：\n{}\n\n请据此更新工作区根目录 REQUIREMENTS.md（把用户确认的口径写进对应场景行与 AC），不要写方案或代码。", trunc(text, 2400));
                    let reopened = reopen_from_last_builder(conn, task_id, &fb, "alignment_fix");
                    add_event_conn(conn, task_id, "requirement_revision_requested", &format!("需求确认门收到修改意见：{}", trunc(text, 160)), json!({"stageId": sid, "decisionId": did, "answer": text, "reopened": reopened}));
                }
                add_event_conn(conn, task_id, "decision_answered", &format!("收到人工答复（{}）：{}", dkind, trunc(text, 160)), json!({"decisionId": did, "kind": dkind, "answer": text}));
                return;
            }
            if dkind == "gate" {
                // A canvas 人工门 node: answer = confirmation → stage passes, engine auto-advances.
                let _ = conn.execute("UPDATE task_stages SET status='passed', verdict='HUMAN', summary=?, ended_at=? WHERE id=?", rusqlite::params![format!("人工确认：{}", text), now_ms(), sid]);
                add_event_conn(conn, task_id, "stage_passed", &format!("人工门「{}」已确认 → 自动进入下一阶段", s(&st, "title")), json!({"stageId": sid, "answer": text}));
            } else if dkind == "question" {
                // Builder asked NEEDS_USER: same stage, next attempt carries the answer.
                let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='answer' WHERE id=?", rusqlite::params![text, sid]);
            } else if dkind == "blocked" {
                // E2E environment / external dependency blocked: retry tester only (never Builder rework).
                let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='answer', max_attempts=CASE WHEN max_attempts>0 THEN max_attempts+1 ELSE 1 END WHERE id=?", rusqlite::params![text, sid]);
            } else {
                // escalation: user said continue → grant one more round, reopen from producer.
                // Grow the budget instead of rewinding attempt_count: the failed attempt stays in
                // history and the extra attempt gets a fresh attempt_no (no overwrite).
                let _ = conn.execute("UPDATE task_stages SET max_attempts=max_attempts+1 WHERE id=?", &[&sid]);
                let stages = load_stages(conn, task_id);
                let seq = i(&st, "seq");
                // A Builder stage escalated for deliverable failures should retry itself
                // with the user's note — not rewind to an earlier Builder (e.g. the plan
                // stage), which would redo the whole plan review / human confirmation.
                let target = if s(&st, "role") == "builder" {
                    Some(st.clone())
                } else {
                    stages.iter().rev().find(|x| i(x, "seq") < seq && s(x, "role") == "builder").cloned()
                };
                if let Some(tgt) = &target {
                    let tseq = i(tgt, "seq");
                    for x in &stages {
                        if i(x, "seq") >= tseq {
                            let _ = conn.execute("UPDATE task_stages SET status='pending', ended_at=NULL, verdict=NULL, summary=NULL, feedback='', feedback_kind='' WHERE id=?", &[&s(x, "id")]);
                        }
                    }
                    let fk = if s(&st, "role") == "builder" { "answer" } else if s(&st, "role") == "tester" { "test_fix" } else { "review_fix" };
                    let fb = format!("【人工升级后继续】{}", text);
                    let _ = conn.execute("UPDATE task_stages SET feedback=?, feedback_kind=? WHERE id=?", rusqlite::params![fb, fk, s(tgt, "id")]);
                } else {
                    let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='answer' WHERE id=?", rusqlite::params![text, sid]);
                }
            }
            add_event_conn(conn, task_id, "decision_answered", &format!("收到人工答复（{}）：{}", dkind, trunc(text, 160)), json!({"decisionId": did, "kind": dkind, "answer": text}));
        }
        return;
    }
    // No open DecisionRequest: task was interrupted/failed by a run error. Re-arm the
    // first unfinished stage so the retry input can continue from where it stopped.
    let stages = load_stages(conn, task_id);
    if let Some(st) = stages.iter().find(|x| stage_open(x)) {
        // A crash can leave the previous attempt row "running"; close it as interrupted so
        // metrics and the attempt list stay truthful on retry.
        let _ = conn.execute("UPDATE stage_attempts SET status='error', summary=COALESCE(NULLIF(summary,''),'服务重启/运行中断'), ended_at=COALESCE(ended_at, ?) WHERE stage_id=? AND status='running'", rusqlite::params![now_ms(), s(st, "id")]);
        if s(st, "role") == "builder" {
            let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind=? WHERE id=?", rusqlite::params![text, kind, s(st, "id")]);
        } else {
            let _ = conn.execute("UPDATE task_stages SET status='pending' WHERE id=?", &[&s(st, "id")]);
        }
    } else if let Some(last) = stages.last() {
        // Everything passed but delivery did not finish: let the loop find no pending stage and deliver.
        let _ = last;
    }
}

// ---------------------------------------------------------------------------
// Prompt construction — the stage's title/detail now actually shape the prompt.
// ---------------------------------------------------------------------------
fn steer_block(feedback: &str) -> String {
    format!("\n\n【用户插话（运行中补充，以此为准）】\n{}\n\n上一轮被用户插话打断；请基于当前工作区已有产出与本会话上下文继续当前阶段。如与先前要求冲突，以用户插话为准；完成后仍按本阶段输出契约给出结论。", feedback.trim())
}

/// 「用户后续要求」块：把仍有效的用户补充/确认带给 Reviewer 和 Tester。
///
/// 用户退回或修改时，reopen_from_last_builder 只把 text 写进 Builder 的 feedback；
/// Builder 通过后 feedback 被清空，Reviewer/Tester 的 prompt 里就没有任何用户新要求的
/// 记录，仍按原始委托和旧 PLAN.md 的范围审核——用户明确要求并入的分支会被判成
/// “混入无关任务代码”并被打回。这里从 task_inputs 重读最近已生效的用户输入，
/// 保证每个审核/验收角色都能看到最新范围。
fn user_followups_block(conn: &rusqlite::Connection, task_id: &str) -> String {
    let rows = q(conn,
        "SELECT text, kind FROM task_inputs WHERE task_id=? AND status='applied' AND TRIM(text)<>'' ORDER BY created_at DESC, rowid DESC LIMIT 5",
        &[&task_id]);
    if rows.is_empty() { return String::new(); }
    let notes: Vec<String> = rows.iter().rev().map(|r| {
        let label = match s(r, "kind").as_str() {
            "signoff_fix" => "用户退回/修改要求",
            "answer" => "用户确认 / 回答",
            "steer" => "用户补充",
            "retry" => "用户要求重试",
            _ => "用户补充",
        };
        format!("- 【{}】{}", label, s(r, "text").trim().chars().take(600).collect::<String>())
    }).collect();
    format!("\n\n【用户后续要求 / 确认（按时间从旧到新，最后一条为最新，以此为准）】\n{}\n以上是用户在本任务推进过程中明确提出或确认的要求。若与初始任务描述、PLAN.md 或之前的审核意见冲突，以用户最新要求为准，本轮审核/验收必须将其纳入。",
        notes.join("\n"))
}

fn append_user_followups_for_judge(role: &str, body: &mut String, conn: &rusqlite::Connection, task_id: &str) {
    if role == "reviewer" || role == "tester" {
        body.push_str(&user_followups_block(conn, task_id));
    }
}

fn build_stage_prompt(state: &AppState, task: &Value, stages: &[Value], stage: &Value, attempt_no: i64) -> String {
    let tid = task_id(task);
    let role = s(stage, "role");
    let mode = s(stage, "mode");
    let wfid = s(task, "workflow");
    let feedback = s(stage, "feedback");
    let fb_kind = s(stage, "feedback_kind");
    let (ins, ctx) = { let conn = state.db.lock().unwrap(); role_prompt_args(&conn, task, &role) };
    let files = crate::pipeline::deliverable_paths(state, &tid);
    let prev = if feedback.trim().is_empty() { None } else { Some(feedback.as_str()) };
    let mut body = match role.as_str() {
        "builder" => {
            if mode == "diagnose" {
                let mut p = crate::prompts::builder_diagnose_prompt(task, &ctx);
                if !feedback.trim().is_empty() {
                    p.push_str(&format!("\n\n【上轮未通过 / 用户补充（请据此重新定位，仍只读）】\n{}\n\n请更新工作区根目录 diagnosis.md 与 diagnosis.json；不要修改 repos/**。", feedback.chars().take(3200).collect::<String>()));
                }
                p
            } else if mode == "fix" {
                let decision = {
                    let conn = state.db.lock().unwrap();
                    q1(&conn, "SELECT answer FROM decision_requests WHERE task_id=? AND kind='fix_decision' AND status='answered' AND answer IS NOT NULL AND TRIM(answer)<>'' ORDER BY answered_at DESC, created_at DESC LIMIT 1", &[&tid])
                        .map(|r| s(&r, "answer"))
                        .unwrap_or_default()
                };
                let excerpt = crate::diagnosis::diagnosis_excerpt(&s(task, "workspace"));
                let mut p = crate::prompts::builder_fix_prompt(task, &excerpt, &decision, &ctx);
                if !feedback.trim().is_empty() {
                    p.push_str(&format!("\n\n【上一轮修复 / 审核 / 验收反馈】\n{}\n\n请按反馈继续修复，并重新自测、更新证据。", feedback.chars().take(3200).collect::<String>()));
                }
                p
            } else if mode == "align" {
                // dev requirement alignment: first pass writes REQUIREMENTS.md; any feedback
                // (platform validation issues or the user's revision at requirement_confirm)
                // updates the same doc — never a plan / code implementation.
                if feedback.trim().is_empty() { crate::prompts::builder_align_prompt(task, &ctx) }
                else { crate::prompts::builder_align_fix_prompt(task, &feedback, &ctx) }
            } else if feedback.trim().is_empty() {
                match mode.as_str() {
                    "plan" => builder_plan_prompt(task, &ctx),
                    "implement" => builder_implement_prompt(task, &ctx),
                    _ if wfid == "doc" => crate::prompts::builder_doc_ops_prompt(task, &ins, &ctx),
                    _ => builder_initial(task, &ins, &ctx),
                }
            } else {
                let k = if fb_kind.is_empty() { "steer".to_string() } else { fb_kind.clone() };
                if mode == "plan" && k != "answer" && k != "steer" { builder_plan_fix_prompt(task, &feedback, &ctx) }
                else if wfid == "doc" {
                    // doc lane (docs / plans + one-off ops): keep the lane's contract on retry /
                    // steer (docs: revise the deliverable; ops: actually execute + read back).
                    let mut p = builder_followup(task, &k, &feedback, &ins, &ctx);
                    p.push_str("\n\n【文档 / 方案 / 操作返工提醒】按反馈落实：文档 / 方案类修订对应文件；运维操作类请实际执行 / 重试并回读真实状态、更新 evidence/ 与 answer.md（不要只改说明文档）；默认没有 Tester，也不需要做 E2E。");
                    p
                }
                else { builder_followup(task, &k, &feedback, &ins, &ctx) }
            }
        }
        "reviewer" => {
            let steer = fb_kind == "steer";
            let round = if steer { (attempt_no - 2).max(0) } else { attempt_no - 1 };
            let prev_for = if steer { None } else { prev };
            if mode == "diagnose_review" {
                let mut previous: Option<String> = prev_for.map(|x| x.to_string());
                if previous.is_none() && round > 0 {
                    let rs = s(task, "review_summary");
                    if !rs.trim().is_empty() { previous = Some(rs); }
                }
                let mut p = crate::prompts::reviewer_diagnosis_prompt(task, round, previous.as_deref(), &ctx);
                if steer { p.push_str(&steer_block(&feedback)); }
                p
            } else if mode == "review_only" {
                let mut p = if feedback.trim().is_empty() || steer { reviewer_only_prompt(task, &ctx) } else { reviewer_only_rework_prompt(task, &feedback, &ctx) };
                if steer { p.push_str(&steer_block(&feedback)); }
                p
            } else if mode == "plan_review" {
                let mut p = reviewer_plan_prompt(task, round, prev_for, &ctx);
                if steer { p.push_str(&steer_block(&feedback)); }
                p
            } else if wfid == "doc" {
                // Merged doc lane: audit a doc/plan OR independently read back an ops result
                // (the unified prompt branches on the deliverable type). Normal verdict gate.
                let mut p = crate::prompts::reviewer_doc_ops_prompt(task, round, &files, prev_for, &ins, &ctx);
                if steer { p.push_str(&steer_block(&feedback)); }
                p
            } else {
                let mut p = reviewer_prompt(task, round, &files, prev_for, &ins, &ctx);
                if steer { p.push_str(&steer_block(&feedback)); }
                p
            }
        }
        "tester" => {
            let steer = fb_kind == "steer";
            let waived_retest = fb_kind == "e2e_waiver";
            let round = if steer || waived_retest { (attempt_no - 2).max(0) } else { attempt_no - 1 };
            let prev_for = if steer || waived_retest { None } else { prev };
            let mut p = if mode == "test_pre" {
                tester_precheck_prompt(task, round, &files, prev_for, &ctx)
            } else if mode == "test_e2e_remote" {
                tester_remote_e2e_prompt(task, round, &files, prev_for, &ctx)
            } else {
                tester_prompt(task, round, &files, prev_for, &ins, &ctx)
            };
            if steer { p.push_str(&steer_block(&feedback)); }
            if waived_retest {
                let reason = s(task, "e2e_waiver_reason");
                if !reason.trim().is_empty() {
                    p.push_str(&format!("\n\n【用户原话（豁免 E2E）】\n{}\n请按此执行：E2E 豁免已生效，仅按交付物本身验收。", reason.trim()));
                }
            }
            p
        }
        _ => builder_initial(task, &ins, &ctx),
    };
    // The user's confirmation at the requirement_confirm gate is the requirement baseline:
    // the Plan and Implement Builders must both see it (REQUIREMENTS.md is the file form).
    if role == "builder" && (mode == "plan" || mode == "implement") {
        let answer = {
            let conn = state.db.lock().unwrap();
            q1(&conn, "SELECT answer FROM decision_requests WHERE task_id=? AND kind='requirement_gate' AND status='answered' AND answer IS NOT NULL AND TRIM(answer)<>'' ORDER BY answered_at DESC, created_at DESC LIMIT 1", &[&tid])
                .map(|r| s(&r, "answer"))
                .unwrap_or_default()
        };
        if !answer.trim().is_empty() {
            body.push_str(&format!("\n\n【用户确认的需求基线（requirement_confirm 门）】\n{}\n请以 REQUIREMENTS.md 为需求基线；如与 PLAN.md 冲突，以 REQUIREMENTS.md 和用户确认为准。", answer.chars().take(1200).collect::<String>()));
        }
    }
    // A human gate (e.g. 方案确认（你）) answer is the user's decision for the work that
    // follows. Make sure the implementation Builder actually sees it.
    if role == "builder" && mode == "implement" {
        let answer = {
            let conn = state.db.lock().unwrap();
            q1(&conn, "SELECT answer FROM decision_requests WHERE task_id=? AND kind='gate' AND status='answered' AND answer IS NOT NULL AND TRIM(answer)<>'' ORDER BY answered_at DESC, created_at DESC LIMIT 1", &[&tid])
                .map(|r| s(&r, "answer"))
                .unwrap_or_default()
        };
        if !answer.trim().is_empty() {
            body.push_str(&format!("\n\n【用户对方案 / 人工门的确认（以此为准）】\n{}\n请在实现中落实以上确认；如与 PLAN.md 冲突，以用户确认为准。", answer.chars().take(1800).collect::<String>()));
        }
    }
    // Reviewer/Tester 不会收到 reopen 时挂在 Builder stage 上的 feedback（Builder
    // 通过后即被清空）；补上持久的用户后续要求，避免按旧范围误判用户已确认的变更。
    { let conn = state.db.lock().unwrap(); append_user_followups_for_judge(&role, &mut body, &conn, &tid); }
    let seq = i(stage, "seq");
    let total = stages.len() as i64;
    let head = format!("【工作流阶段 {seq}/{total} ·「{}」· {}】\n{}\n\n", s(stage, "title"), role_label(&role), s(stage, "detail"));
    let reqs = crate::deliverables::requires_from_stage(stage);
    let deliv = if reqs.is_empty() { String::new() } else { format!("\n\n{}", crate::deliverables::prompt_block(&reqs)) };
    format!("{head}{body}{deliv}")
}

fn stage_input_kind(role: &str, mode: &str, attempt_no: i64, feedback_kind: &str) -> String {
    if attempt_no > 1 && !feedback_kind.is_empty() {
        if feedback_kind == "e2e_waiver" { return "retest".into(); }
        return match feedback_kind {
            "review_fix" | "test_fix" | "signoff_fix" | "steer" | "answer" | "retry" | "diagnose_fix" | "diagnose_continue" | "alignment_fix" => feedback_kind.to_string(),
            _ => "steer".into(),
        };
    }
    match role {
        "builder" => match mode { "align" => "align".into(), "plan" => "plan".into(), "implement" => "develop".into(), _ => "initial".into() },
        "reviewer" => match mode { "review_only" => "review_only".into(), "plan_review" => "plan_review".into(), _ => if attempt_no > 1 { "recheck".into() } else { "review".into() } },
        "tester" => if attempt_no > 1 { "retest".into() } else { "test".into() },
        _ => "stage".into(),
    }
}

fn role_status(role: &str) -> &'static str {
    match role { "builder" => "building", "reviewer" => "reviewing", "tester" => "testing", _ => "building" }
}

// ---------------------------------------------------------------------------
// Engine main loop
// ---------------------------------------------------------------------------
pub async fn process(state: &AppState, task_id: &str) -> Result<(), String> {
    let mut task = get_task(&state.db.lock().unwrap(), task_id).ok_or("任务不存在")?;
    if s(&task, "status") == "archived" { return Ok(()); }
    let wf = { let conn = state.db.lock().unwrap(); workflow_for_task(&conn, &state.cfg, &task) };
    let e2e_mode = { let m = s(&task, "e2e_mode"); if m.is_empty() { "local".to_string() } else { m } };
    let plan = compile_stage_plan_mode(&wf, &e2e_mode);
    if plan.is_empty() { return Err("工作流没有可执行的 Agent 阶段（请检查阶段画布与门禁）".into()); }
    { let conn = state.db.lock().unwrap(); ensure_stage_plan(&conn, task_id, &plan); }

    // First entry may carry user input (answer to a decision / return / retry).
    let pending0 = crate::pipeline::take_pending_inputs(state, task_id);
    if !pending0.is_empty() {
        let text = inputs_text(&pending0);
        let kind = inputs_kind(&pending0);
        let st = s(&task, "status");
        let open_kind = {
            let conn = state.db.lock().unwrap();
            q1(&conn, "SELECT kind FROM decision_requests WHERE task_id=? AND status='open' ORDER BY created_at DESC LIMIT 1", &[&task_id]).map(|r| s(&r, "kind"))
        };
        if st == "needs_input" && open_kind.as_deref() == Some("fix_decision") {
            // The diagnosis gate has a typed answer (fix / no_fix / continue), so it cannot
            // go through the generic resume path (which treats every reply as confirmation).
            if !handle_fix_decision_answer(state, &task, &text).await? { return Ok(()); }
        } else {
            let conn = state.db.lock().unwrap();
            match st.as_str() {
                "awaiting_signoff" | "done" => { if reopen_from_last_builder(&conn, task_id, &text, &kind) { let _ = conn.execute("UPDATE tasks SET error=NULL WHERE id=?", &[&task_id]); } }
                "needs_input" | "failed" => { resume_after_input(&conn, task_id, &text, &kind); let _ = conn.execute("UPDATE tasks SET error=NULL WHERE id=?", &[&task_id]); }
                _ => {
                    let stages = load_stages(&conn, task_id);
                    let cur = stages.iter().find(|x| stage_open(x));
                    match cur {
                        Some(stg) if append_pending_feedback(&conn, stg, &text, &kind) => {}
                        _ => { let _ = reopen_from_last_builder(&conn, task_id, &text, &kind); }
                    }
                }
            }
        }
    }

    loop {
        task = match get_task(&state.db.lock().unwrap(), task_id) { Some(t) => t, None => return Ok(()) };
        match s(&task, "status").as_str() {
            "cancelled" => { crate::pipeline::finish_cancelled(state, task_id).await; return Ok(()); }
            "done" => return Ok(()),
            "archived" => return Ok(()),
            _ => {}
        }

        // Inputs that arrived while a stage was running (add_task_input doesn't
        // start a second pipeline when this one is active).
        let pending = crate::pipeline::take_pending_inputs(state, task_id);
        if !pending.is_empty() {
            let text = inputs_text(&pending);
            let kind = inputs_kind(&pending);
            let conn = state.db.lock().unwrap();
            let stages = load_stages(&conn, task_id);
            let cur = stages.iter().find(|x| stage_open(x));
            match cur {
                Some(stg) if append_pending_feedback(&conn, stg, &text, &kind) => {}
                _ => { let _ = reopen_from_last_builder(&conn, task_id, &text, &kind); }
            }
            continue;
        }

        let stages = { let conn = state.db.lock().unwrap(); load_stages(&conn, task_id) };
        let next = stages.iter().find(|x| stage_open(x)).cloned();
        let Some(stage) = next else {
            // Every active stage passed → deliver & wait for signoff. A diagnose task that
            // went through the fix branch is recorded as "已修复" so lists can distinguish
            // it from a diagnosis-only closure ("已定位 · 无需修复").
            if s(&task, "workflow") == "diagnose" && s(&task, "diagnosis_choice") == "fix" {
                let conn = state.db.lock().unwrap();
                let _ = conn.execute("UPDATE tasks SET outcome='fixed', updated_at=? WHERE id=?", rusqlite::params![now_ms(), task_id]);
            }
            crate::pipeline::finish_delivered(state, &task).await;
            return Ok(());
        };
        if s(&stage, "status") == "blocked" {
            // Waiting for a DecisionRequest answer; a new user input will re-enter process().
            return Ok(());
        }
        let cont = run_stage_attempt(state, &task, &stages, &stage).await?;
        crate::pipeline::sync_artifacts(state, task_id);
        // A passed stage is a real progress milestone: let AI re-evaluate the task title from
        // inputs + summaries + deliverables (no-op when the context signature is unchanged or
        // the title is still accurate). Runs before finish_delivered so the delivery message
        // and task list already carry the refined title.
        let stage_passed = { let conn = state.db.lock().unwrap(); q1(&conn, "SELECT status FROM task_stages WHERE id=?", &[&s(&stage, "id")]).map(|r| s(&r, "status") == "passed").unwrap_or(false) };
        if stage_passed {
            let _ = crate::titles::refresh_task_title(state, task_id, "stage_passed", false).await;
        }
        if !cont { return Ok(()); }
    }
}

/// The diagnose workflow's human gate: present the conclusion + status-aware options and
/// wait for a typed answer. The conclusion message carries the diagnosis report as an
/// attachment; the options are stored on the DecisionRequest so the panel can render
/// buttons can accept numbered replies.
async fn run_fix_decision_gate(
    state: &AppState, task: &Value, stage: &Value, title: &str, _detail: &str,
    st_id: &str, attempt_id: &str,
) -> Result<bool, String> {
    let tid = task_id(task);
    let workspace = s(task, "workspace");
    let diag = crate::diagnosis::load_report(&workspace).unwrap_or_else(|e| json!({
        "status": "need_info",
        "summary": format!("定位报告读取失败：{}", trunc(&e, 120)),
        "rootCause": "", "confidence": "low", "evidence": [],
    }));
    let status = diag.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let opts: Vec<String> = crate::diagnosis::options_for_status(&status).into_iter().map(|x| x.to_string()).collect();
    let opt_refs: Vec<&str> = opts.iter().map(|x| x.as_str()).collect();
    let q = crate::diagnosis::gate_question(&diag, &status, &opt_refs);
    {
        let conn = state.db.lock().unwrap();
        let gate = json!({"pass": false, "verdict": "HUMAN", "mode": "fix_decision", "diagnosisStatus": status, "options": opts});
        let _ = conn.execute("UPDATE stage_attempts SET status='blocked', verdict='HUMAN', gate_kind='fix-decision', gate=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![gate.to_string(), q, now_ms(), attempt_id]);
        let _ = conn.execute("UPDATE task_stages SET status='blocked', verdict='HUMAN', summary=?, ended_at=? WHERE id=?", rusqlite::params![q, now_ms(), st_id]);
        let did = create_decision(&conn, &tid, st_id, "fix_decision", &q, json!(opts), &s(stage, "stage_key"));
        let _ = conn.execute("UPDATE decision_requests SET payload=? WHERE id=?", rusqlite::params![json!({"diagnosisStatus": status}).to_string(), did]);
        add_event_conn(&conn, &tid, "stage_blocked", &format!("阶段「{}」等待你决定是否跟进修复（{}）", title, crate::diagnosis::status_label(&status)), json!({"stageId": st_id, "reason": "fix-decision", "diagnosisStatus": status, "options": opts}));
    }
    crate::pipeline::finish_needs_input(state, task, &q).await;
    Ok(false)
}

/// Apply the user's answer to the `是否跟进修复` gate. Returns true to continue the engine
/// loop (fix or continue-investigating), false when the task is now closed or still waiting.
async fn handle_fix_decision_answer(state: &AppState, task: &Value, text: &str) -> Result<bool, String> {
    let tid = task_id(task);
    let (dr, gate_stage) = {
        let conn = state.db.lock().unwrap();
        let dr = q1(&conn, "SELECT * FROM decision_requests WHERE task_id=? AND kind='fix_decision' AND status='open' ORDER BY created_at DESC LIMIT 1", &[&tid]);
        let st = dr.as_ref().and_then(|d| q1(&conn, "SELECT * FROM task_stages WHERE id=?", &[&s(d, "stage_id")]));
        (dr, st)
    };
    let (Some(dr), Some(gate_stage)) = (dr, gate_stage) else {
        // Should not happen: the caller only routes here for an open fix_decision.
        return Ok(false);
    };
    let opts: Vec<String> = serde_json::from_str::<Value>(&s(&dr, "options")).ok()
        .and_then(|v| v.as_array().cloned()).unwrap_or_default()
        .into_iter().filter_map(|v| v.as_str().map(|x| x.to_string())).collect();
    let choice = crate::diagnosis::parse_choice(text, &opts);
    let workspace = s(task, "workspace");
    let diag = crate::diagnosis::load_report(&workspace).unwrap_or_else(|_| json!({
        "status": "need_info", "summary": "", "rootCause": "", "confidence": "low", "evidence": [],
    }));
    let status = diag.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let summary = diag.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let did = s(&dr, "id");

    if choice == crate::diagnosis::FixChoice::Unknown {
        // Do not close the decision and never guess "fix": re-send the conclusion + options
        // and wait for an explicit choice.
        let q = s(&dr, "question");
        let nq = format!("{}\n\n没有识别到明确的选择，请回复编号或选项原词。", q);
        let conn = state.db.lock().unwrap();
        add_event_conn(&conn, &tid, "decision_unrecognized", &format!("人工门答复无法识别：{}", trunc(text, 120)), json!({"answer": text}));
        let _ = conn.execute("UPDATE tasks SET updated_at=? WHERE id=?", rusqlite::params![now_ms(), tid]);
        return Ok(false);
    }
    if choice == crate::diagnosis::FixChoice::Fix && !matches!(status.as_str(), "located" | "suspected") {
        // `not_located` / `need_info` never offer a fix option: an explicit "要修" cannot
        // skip the missing root cause. Keep the gate open and ask for information first.
        let q = s(&dr, "question");
        let nq = format!("{}\n\n当前诊断状态是「{}」，还不能直接进入修复。请先补充信息继续定位，或选择结束/结案。", q, crate::diagnosis::status_label(&status));
        let conn = state.db.lock().unwrap();
        add_event_conn(&conn, &tid, "decision_unrecognized", &format!("诊断状态为 {}，暂不能进入修复；已提示先继续定位", status), json!({"answer": text, "diagnosisStatus": status}));
        let _ = conn.execute("UPDATE tasks SET updated_at=? WHERE id=?", rusqlite::params![now_ms(), tid]);
        return Ok(false);
    }

    // Close the decision exactly once, recording both the free-text answer and the
    // normalised choice. (Late duplicates are ignored: the next pipeline run sees no open
    // fix_decision for this task.)
    {
        let conn = state.db.lock().unwrap();
        let _ = conn.execute("UPDATE decision_requests SET status='answered', answer=?, answered_at=?, payload=? WHERE id=? AND status='open'",
            rusqlite::params![text, now_ms(), json!({"diagnosisStatus": status, "choice": format!("{:?}", choice).to_lowercase()}).to_string(), did]);
        add_event_conn(&conn, &tid, "decision_answered", &format!("收到人工答复（fix_decision）：{}", trunc(text, 160)), json!({"decisionId": did, "kind": "fix_decision", "diagnosisStatus": status, "choice": format!("{:?}", choice).to_lowercase()}));
    }

    match choice {
        crate::diagnosis::FixChoice::Continue => {
            let conn = state.db.lock().unwrap();
            if reopen_diagnosis_for_continue(&conn, &tid, &gate_stage, text, &status) {
                Ok(true)
            } else {
                add_event_conn(&conn, &tid, "stage_reopen_failed", "找不到「问题定位」阶段，无法继续定位", json!({}));
                Ok(false)
            }
        }
        crate::diagnosis::FixChoice::Fix => {
            let conn = state.db.lock().unwrap();
            mark_stage_passed(&conn, &gate_stage, &format!("用户确认：需要跟进修复（{}）", trunc(text, 160)), "FIX", &json!({"pass": true, "verdict": "FIX", "choice": "fix", "diagnosisStatus": status, "answer": text}));
            let _ = conn.execute("UPDATE tasks SET diagnosis_choice='fix', diagnosis_status=?, outcome='', error=NULL, updated_at=? WHERE id=?", rusqlite::params![status, now_ms(), tid]);
            add_event_conn(&conn, &tid, "stage_passed", "人工门「是否跟进修复」：用户选择需要跟进修复 → 进入修复实现", json!({"choice": "fix", "diagnosisStatus": status}));
            Ok(true)
        }
        crate::diagnosis::FixChoice::NoFix => {
            let outcome = crate::diagnosis::outcome_for_no_fix(&status);
            {
                let conn = state.db.lock().unwrap();
                mark_stage_passed(&conn, &gate_stage, &format!("用户确认：无需跟进，直接验收结案（{}）", trunc(text, 160)), "NO_FIX", &json!({"pass": true, "verdict": "NO_FIX", "choice": "no_fix", "diagnosisStatus": status, "answer": text}));
                let stages = load_stages(&conn, &tid);
                for st in stages.iter().filter(|x| s(x, "branch") == "fix" && s(x, "status") != "skipped") {
                    let _ = conn.execute("UPDATE task_stages SET status='skipped', verdict='SKIPPED', summary='用户选择无需跟进修复，未进入修复分支', ended_at=COALESCE(ended_at, ?) WHERE id=?", rusqlite::params![now_ms(), s(st, "id")]);
                }
                let _ = conn.execute("UPDATE tasks SET diagnosis_choice='no_fix', diagnosis_status=?, updated_at=? WHERE id=?", rusqlite::params![status, now_ms(), tid]);
                add_event_conn(&conn, &tid, "stage_passed", "人工门「是否跟进修复」：用户选择无需跟进 → 跳过修复分支，验收结案", json!({"choice": "no_fix", "diagnosisStatus": status, "outcome": outcome}));
            }
            match crate::pipeline::close_diagnosis_no_fix(state, task, &status, outcome, &summary).await {
                Ok(_) => Ok(false),
                Err(e) => Err(e),
            }
        }
        crate::diagnosis::FixChoice::Unknown => unreachable!(),
    }
}

/// User chose "继续定位": reopen the diagnosis Builder + Reviewer (not the fix branch),
/// carrying the user's extra information as feedback. Gate attempt history is preserved;
/// reviewer attempts get a fresh budget like other reopened review stages.
fn reopen_diagnosis_for_continue(conn: &rusqlite::Connection, task_id: &str, gate: &Value, text: &str, status: &str) -> bool {
    let stages = load_stages(conn, task_id);
    let Some(builder) = stages.iter().find(|x| s(x, "role") == "builder" && s(x, "mode") == "diagnose").cloned() else { return false; };
    let bseq = i(&builder, "seq");
    let gseq = i(gate, "seq");
    for st in &stages {
        let seq = i(st, "seq");
        if seq >= bseq && seq <= gseq {
            if s(st, "role") == "reviewer" && i(st, "attempt_count") > 0 && i(st, "max_attempts") > 0 {
                let _ = conn.execute("UPDATE task_stages SET max_attempts=max_attempts+attempt_count WHERE id=?", &[&s(st, "id")]);
            }
            let _ = conn.execute("UPDATE task_stages SET status='pending', ended_at=NULL, verdict=NULL, summary=NULL, feedback='', feedback_kind='' WHERE id=?", &[&s(st, "id")]);
        }
    }
    let fb = if text.trim().is_empty() { "用户选择继续定位：请继续排查并更新诊断报告。" } else { text.trim() };
    let _ = conn.execute("UPDATE task_stages SET feedback=?, feedback_kind='diagnose_continue' WHERE id=?", rusqlite::params![fb, s(&builder, "id")]);
    let _ = conn.execute("UPDATE tasks SET diagnosis_choice='', outcome='', diagnosis_status=?, error=NULL, updated_at=? WHERE id=?", rusqlite::params![status, now_ms(), task_id]);
    add_event_conn(conn, task_id, "stage_reopened", "用户选择继续定位 → 重开「问题定位」及「结论复核」，修复分支保持未执行", json!({"kind": "diagnose_continue"}));
    true
}

/// Run one attempt of one stage and resolve its gate. Returns true to continue
/// the engine loop, false when the task is now waiting / cancelled.
async fn run_stage_attempt(state: &AppState, task: &Value, stages: &[Value], stage: &Value) -> Result<bool, String> {
    let tid = task_id(task);
    let role = s(stage, "role");
    let st_id = s(stage, "id");
    let seq = i(stage, "seq");
    let total = stages.len() as i64;
    let mode = s(stage, "mode");
    let attempt_no = i(stage, "attempt_count") + 1;
    let started = now_ms();
    let attempt_id = format!("{}-a{}", st_id, attempt_no);

    // Mark stage running + open an attempt row.
    {
        let conn = state.db.lock().unwrap();
        let _ = conn.execute("UPDATE task_stages SET status='running', attempt_count=?, started_at=COALESCE(started_at, ?), ended_at=NULL WHERE id=?", rusqlite::params![attempt_no, started, st_id]);
        let _ = conn.execute("INSERT INTO stage_attempts(id,task_id,stage_id,attempt_no,role,status,started_at) VALUES(?,?,?,?,?,?,?)",
            rusqlite::params![attempt_id, tid, st_id, attempt_no, role, "running", started]);
        if role == "reviewer" { let _ = conn.execute("UPDATE tasks SET review_round=? WHERE id=?", rusqlite::params![attempt_no, tid]); }
        if role == "tester" { let _ = conn.execute("UPDATE tasks SET test_round=? WHERE id=?", rusqlite::params![attempt_no, tid]); }
        add_event_conn(&conn, &tid, "stage_started",
            &format!("阶段 {}/{}「{}」· {} 第 {} 次尝试{}", seq, total, s(stage, "title"), role_label(&role), attempt_no,
                if i(stage, "max_attempts") > 0 { format!("（上限 {}）", i(stage, "max_attempts")) } else { String::new() }),
            json!({"stageId": st_id, "stageKey": s(stage, "stage_key"), "seq": seq, "role": role, "attemptNo": attempt_no}));
    }

    // Canvas 人工门: stop here, open a DecisionRequest, wait for a human reply.
    // A `when_cond = "plan_pending"` gate first reads PLAN.md: with real 「待确认项」 it
    // stops and puts the list into the question; with none (or 「无」) it auto-passes.
    if role == "human" {
        let title = s(stage, "title");
        let detail = s(stage, "detail");
        // diagnose workflow: the gate after 结论复核 asks the user to accept the conclusion
        // or confirm follow-up repair. It is a typed decision, not a generic confirmation:
        // options depend on `diagnosis.json.status`, and the answer branches the stage plan.
        if mode == "fix_decision" || s(stage, "when_cond") == "fix_decision" {
            return run_fix_decision_gate(state, task, stage, &title, &detail, &st_id, &attempt_id).await;
        }
        // Deploy gate (deploy-mode E2E): ask the human to deploy the delivered commits to the
        // dedicated test environment and confirm URL + per-repo commits. It is a structured
        // deploy gate (kind=deploy_gate), not the generic text confirmation gate.
        if mode == "deploy_gate" {
            let q = { let conn = state.db.lock().unwrap(); deploy_gate_question(&conn, task) };
            {
                let conn = state.db.lock().unwrap();
                let gate = json!({"pass": false, "verdict": "HUMAN", "mode": "deploy_gate"});
                let _ = conn.execute("UPDATE stage_attempts SET status='blocked', verdict='HUMAN', gate_kind='deploy-gate', gate=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![gate.to_string(), q, now_ms(), attempt_id]);
                let _ = conn.execute("UPDATE task_stages SET status='blocked', verdict='HUMAN', summary=?, ended_at=? WHERE id=?", rusqlite::params![q, now_ms(), st_id]);
                let _ = create_decision(&conn, &tid, &st_id, "deploy_gate", &q, json!(["已部署（回复环境 URL 与 commit）", "豁免 E2E 并交付", "停止任务"]), &s(stage, "stage_key"));
                add_event_conn(&conn, &tid, "stage_blocked", &format!("阶段「{}」等待人工部署并确认测试环境", title), json!({"stageId": st_id, "reason": "deploy-gate"}));
            }
            crate::pipeline::finish_needs_input(state, task, &q).await;
            return Ok(false);
        }
        // Requirement confirmation (dev): always stop after the requirement-alignment
        // Builder; show the full REQUIREMENTS.md and wait for an explicit confirmation.
        if s(stage, "when_cond") == "requirement_confirm" {
            let issues = requirement_doc_issues(&s(task, "workspace"));
            if !issues.is_empty() {
                let fb = format!("需求对齐单还不能给用户确认：\n- {}", issues.join("\n- "));
                {
                    let conn = state.db.lock().unwrap();
                    let _ = conn.execute("UPDATE stage_attempts SET status='failed', verdict='REQUIREMENT_INVALID', gate_kind='requirement-doc', summary=?, ended_at=? WHERE id=?", rusqlite::params![fb, now_ms(), attempt_id]);
                    let _ = reopen_from_last_builder(&conn, &tid, &fb, "alignment_fix");
                    add_event_conn(&conn, &tid, "requirement_doc_invalid", &format!("需求对齐单未通过校验，退回需求对齐 Builder：{}", trunc(&issues.join("；"), 240)), json!({"stageId": st_id, "attemptNo": attempt_no, "issues": issues}));
                }
                return Ok(true);
            }
            let q = requirement_confirm_question(&s(task, "workspace"));
            {
                let conn = state.db.lock().unwrap();
                let gate = json!({"pass": false, "verdict": "HUMAN", "mode": "requirement_confirm"});
                let _ = conn.execute("UPDATE stage_attempts SET status='blocked', verdict='HUMAN', gate_kind='requirement-gate', gate=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![gate.to_string(), trunc(&q, 400), now_ms(), attempt_id]);
                let _ = conn.execute("UPDATE task_stages SET status='blocked', verdict='HUMAN', summary=?, ended_at=? WHERE id=?", rusqlite::params![trunc(&q, 400), now_ms(), st_id]);
                let _ = create_decision(&conn, &tid, &st_id, "requirement_gate", &q, json!(["确认", "我要修改（直接说修改意见）"]), &s(stage, "stage_key"));
                add_event_conn(&conn, &tid, "stage_blocked", &format!("人工门「{}」等待确认需求对齐单（{} 字）", title, q.chars().count()), json!({"stageId": st_id, "reason": "requirement-confirm"}));
            }
            crate::pipeline::finish_needs_input(state, task, &q).await;
            return Ok(false);
        }
        let conditional = s(stage, "when_cond") == "plan_pending";
        let pending = if conditional { plan_pending_items(&s(task, "workspace")) } else { vec![] };
        if conditional && pending.is_empty() {
            let summary = "PLAN.md 未列出待确认项 → 方案确认门自动通过".to_string();
            {
                let conn = state.db.lock().unwrap();
                let gate = json!({"pass": true, "verdict": "AUTO", "pending": 0, "reason": "no-pending-items"});
                let _ = conn.execute("UPDATE stage_attempts SET status='passed', verdict='AUTO', gate_kind='plan-pending', gate=?, run_id=NULL, summary=?, ended_at=? WHERE id=?", rusqlite::params![gate.to_string(), summary, now_ms(), attempt_id]);
                let _ = conn.execute("UPDATE task_stages SET status='passed', verdict='AUTO', summary=?, ended_at=? WHERE id=?", rusqlite::params![summary, now_ms(), st_id]);
                add_event_conn(&conn, &tid, "stage_passed", &format!("阶段 {}/{}「{}」· 无待确认项，自动通过", seq, total, title), json!({"stageId": st_id, "attemptNo": attempt_no, "reason": "plan-pending-none"}));
            }
            return Ok(true);
        }
        let q = if !pending.is_empty() {
            let list = pending.iter().enumerate().map(|(i, x)| format!("{}. {}", i + 1, x)).collect::<Vec<_>>().join("\n");
            format!("方案「{}」有待确认项（摘自 PLAN.md，共 {} 项），请逐项确认或直接回复你的决定：\n{}\n\n确认后将进入下一阶段；也可以直接回复修改意见（例如「第 2 项按默认，其余按你的建议」）。", title, pending.len(), list)
        } else if detail.trim().is_empty() {
            format!("请确认：{}", title)
        } else {
            format!("{}：{}", title, detail)
        };
        {
            let conn = state.db.lock().unwrap();
            let gate = json!({"pass": false, "verdict": "HUMAN", "pending": pending.len(), "pendingItems": pending, "conditional": conditional});
            let _ = conn.execute("UPDATE stage_attempts SET status='blocked', verdict='HUMAN', gate_kind='human-gate', gate=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![gate.to_string(), q, now_ms(), attempt_id]);
            let _ = conn.execute("UPDATE task_stages SET status='blocked', verdict='HUMAN', summary=?, ended_at=? WHERE id=?", rusqlite::params![q, now_ms(), st_id]);
            let _ = create_decision(&conn, &tid, &st_id, "gate", &q, json!(["确认继续（回复说明）"]), &s(stage, "stage_key"));
            let wait = if pending.is_empty() { String::new() } else { format!("（{} 项待确认）", pending.len()) };
            add_event_conn(&conn, &tid, "stage_blocked", &format!("人工门「{}」等待确认{}", title, wait), json!({"stageId": st_id, "reason": "human-gate", "pendingItems": pending.len()}));
        }
        crate::pipeline::finish_needs_input(state, task, &q).await;
        return Ok(false);
    }

    set_task_stage_status(state, &tid, role_status(&role), &role);

    let prompt = build_stage_prompt(state, task, stages, stage, attempt_no);
    let input_kind = stage_input_kind(&role, &mode, attempt_no, &s(stage, "feedback_kind"));
    // The diagnosis investigation (Builder) and its conclusion review (Reviewer) are
    // read-only: snapshot every checked-out repo before the run and compare afterwards.
    // Any worktree/HEAD/ref change fails the attempt instead of silently accepting a
    // "diagnosis" that already changed code.
    let readonly_mode = (role == "builder" && mode == "diagnose") || (role == "reviewer" && mode == "diagnose_review");
    if readonly_mode {
        // First stage of a fresh task: run_agent materializes the workspace/repos. Do it
        // before the baseline snapshot so the initial clone itself is not mistaken for an
        // agent modification (and so the baseline really includes the repos).
        crate::pipeline::prepare_task_runtime(state, task).await?;
    }
    let repos_before = if readonly_mode { Some(crate::diagnosis::repos_state(&s(task, "workspace"))) } else { None };
    let rv = match crate::pipeline::run_agent_steerable(state, task, &role, prompt, &input_kind).await {
        Ok(r) => r,
        Err(e) => {
            {
                let conn = state.db.lock().unwrap();
                let _ = conn.execute("UPDATE stage_attempts SET status='error', summary=?, ended_at=? WHERE id=?", rusqlite::params![trunc(&e, 800), now_ms(), attempt_id]);
                let _ = conn.execute("UPDATE task_stages SET status='pending', summary=? WHERE id=?", rusqlite::params![trunc(&e, 800), st_id]);
                add_event_conn(&conn, &tid, "stage_attempt_error", &format!("阶段 {}/{} {} 第 {} 次尝试失败：{}", seq, total, role_label(&role), attempt_no, trunc(&e, 200)), json!({"stageId": st_id, "attemptNo": attempt_no}));
            }
            return Err(e);
        }
    };
    // Mid-run steering: the watcher marked pending steer input(s) as `delivered` and
    // soft-cancelled the current ACP prompt. This is NOT a user stop: keep the same
    // stage + same Agent Session alive and continue with the steer text as feedback.
    let steered_inputs = crate::pipeline::take_steer_deliveries(state, &tid, &rv.run_id);
    let task_cancelled = { let conn = state.db.lock().unwrap(); get_task(&conn, &tid).map(|t| s(&t, "status") == "cancelled").unwrap_or(false) };
    if !steered_inputs.is_empty() && !task_cancelled {
        let steer_text = inputs_text(&steered_inputs);
        let input_ids: Vec<String> = steered_inputs.iter().map(|r| s(r, "id")).collect();
        {
            let conn = state.db.lock().unwrap();
            let _ = conn.execute("UPDATE runs SET stop_reason='interrupt_resume' WHERE id=?", &[&rv.run_id]);
            let att_summary = if rv.cancelled {
                format!("用户插话打断当前轮（interrupt_resume），已保留同一会话继续：{}", trunc(&steer_text, 200))
            } else {
                format!("运行结束时收到用户插话，已保留会话继续：{}", trunc(&steer_text, 200))
            };
            let _ = conn.execute("UPDATE stage_attempts SET status='steered', verdict='STEERED', gate_kind='interrupt_resume', run_id=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![rv.run_id, att_summary, now_ms(), attempt_id]);
            let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='steer', ended_at=NULL, verdict=NULL, summary=NULL, max_attempts=CASE WHEN role IN ('reviewer','tester') AND max_attempts>0 THEN max_attempts+1 ELSE max_attempts END WHERE id=?", rusqlite::params![steer_text, st_id]);
            add_event_conn(&conn, &tid, "steer_applied", &format!("用户插话已并入 {} 阶段「{}」下一轮尝试（同会话继续）", role_label(&role), s(stage, "title")), json!({"stageId": st_id, "attemptNo": attempt_no, "runId": rv.run_id, "inputIds": input_ids, "cancelled": rv.cancelled}));
        }
        return Ok(true);
    }
    if rv.cancelled {
        {
            let conn = state.db.lock().unwrap();
            let _ = conn.execute("UPDATE stage_attempts SET status='cancelled', ended_at=? WHERE id=?", rusqlite::params![now_ms(), attempt_id]);
        }
        crate::pipeline::finish_cancelled(state, &tid).await;
        return Ok(false);
    }

    let ro_violation = repos_before.as_ref().and_then(|b| crate::diagnosis::read_only_violation(b, &crate::diagnosis::repos_state(&s(task, "workspace"))));
    let output = if let Some(v) = &ro_violation { format!("【平台只读校验】{}\n\n{}", v, rv.output) } else { rv.output.clone() };
    let summary = crate::pipeline::compact_text(&output, 1400);
    let display_summary = crate::pipeline::format_delivery_summary(&output, 900);
    let run_id = rv.run_id.clone();

    if role == "builder" {
        // Builder can escalate to a human with NEEDS_USER; otherwise the stage passes.
        if let Some(q) = crate::pipeline::parse_needs_user(&output) {
            {
                let conn = state.db.lock().unwrap();
                let _ = conn.execute("UPDATE stage_attempts SET status='blocked', verdict='NEEDS_USER', gate_kind='builder-question', run_id=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![run_id, summary, now_ms(), attempt_id]);
                let _ = conn.execute("UPDATE task_stages SET status='blocked', verdict='NEEDS_USER', summary=?, ended_at=? WHERE id=?", rusqlite::params![summary, now_ms(), st_id]);
                let _ = create_decision(&conn, &tid, &st_id, "question", &q, json!(["回复你的选择 / 补充即可继续"]), &s(stage, "stage_key"));
                add_event_conn(&conn, &tid, "stage_blocked", &format!("阶段「{}」需要人工确认：{}", s(stage, "title"), trunc(&q, 200)), json!({"stageId": st_id, "reason": "NEEDS_USER"}));
            }
            let context = format!("Builder 在阶段「{}」遇到问题：", s(stage, "title"));
            crate::pipeline::finish_needs_input(state, task, &q).await;
            return Ok(false);
        }
        // dev requirement alignment: REQUIREMENTS.md must pass the shape checks (7 sections,
        // AC ids, scenario table, every workspace repo named, sane length) before it may be
        // shown to the user at the requirement_confirm gate. Issues go back to the same
        // Builder stage as feedback — the user is not bothered with a malformed draft.
        if mode == "align" {
            let issues = requirement_doc_issues(&s(task, "workspace"));
            if !issues.is_empty() {
                let fb = format!("REQUIREMENTS.md 未通过平台完整性校验：\n- {}", issues.join("\n- "));
                let conn = state.db.lock().unwrap();
                let _ = conn.execute("UPDATE stage_attempts SET status='failed', verdict='REQUIREMENT_INVALID', gate_kind='requirement-doc', gate=?, run_id=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![json!({"ok": false, "issues": issues}).to_string(), run_id, fb, now_ms(), attempt_id]);
                let _ = conn.execute("UPDATE task_stages SET status='pending', verdict='REQUIREMENT_INVALID', summary=?, ended_at=NULL, feedback=?, feedback_kind='alignment_fix' WHERE id=?", rusqlite::params![fb, fb, st_id]);
                let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![fb, tid]);
                add_event_conn(&conn, &tid, "requirement_doc_invalid", &format!("阶段「{}」需求对齐单未通过校验：{}", s(stage, "title"), trunc(&issues.join("；"), 300)), json!({"stageId": st_id, "attemptNo": attempt_no, "issues": issues}));
                return Ok(true);
            }
        }
        // diagnose workflow: the Builder must leave a valid diagnosis.md + diagnosis.json
        // and must not have touched repos/**. Invalid output retries the same stage with
        // concrete feedback; repeated failure escalates to the human (never silently passes
        // an unsupported or malformed conclusion to the Reviewer).
        if mode == "diagnose" {
            let mut errors: Vec<String> = vec![];
            if let Some(v) = &ro_violation { errors.push(v.clone()); }
            if errors.is_empty() {
                if let Err(errs) = crate::diagnosis::validate_workspace(&s(task, "workspace")) { errors.extend(errs); }
            }
            if !errors.is_empty() {
                let dsum = format!("定位阶段产出未通过平台校验：\n- {}", errors.join("\n- "));
                let limit = if i(stage, "max_attempts") > 0 { i(stage, "max_attempts") } else { 3 };
                let mut notify_question: Option<(String, String)> = None;
                {
                    let conn = state.db.lock().unwrap();
                    let _ = conn.execute("UPDATE stage_attempts SET status='failed', verdict='DIAGNOSIS_INVALID', gate_kind='diagnosis', gate=?, run_id=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![json!({"ok": false, "errors": errors}).to_string(), run_id, dsum, now_ms(), attempt_id]);
                    let _ = conn.execute("UPDATE task_stages SET verdict='DIAGNOSIS_INVALID', summary=?, ended_at=?, feedback=?, feedback_kind='diagnose_fix' WHERE id=?", rusqlite::params![dsum, now_ms(), dsum, st_id]);
                    let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![dsum, tid]);
                    add_event_conn(&conn, &tid, "diagnosis_failed", &format!("阶段「{}」诊断产出未通过校验：{}", s(stage, "title"), trunc(&dsum, 300)), json!({"stageId": st_id, "attemptNo": attempt_no, "errors": errors}));
                    if attempt_limit_reached(attempt_no, limit) {
                        let question = format!("{}\n\n请补充或修正后重试（可回复说明，引擎会给一次加试）。", dsum);
                        let _ = create_decision(&conn, &tid, &st_id, "escalation", &question, json!(["继续修订（回复后重试）", "停止任务"]), &s(stage, "stage_key"));
                        let _ = conn.execute("UPDATE task_stages SET status='blocked' WHERE id=?", &[&st_id]);
                        add_event_conn(&conn, &tid, "stage_escalated", &format!("阶段「{}」诊断产出连续 {} 次未通过校验 → 升级给人", s(stage, "title"), attempt_no), json!({"stageId": st_id, "attemptNo": attempt_no, "limit": limit}));
                        notify_question = Some((dsum.clone(), "请补充或修正后回复，引擎会给一次加试。".to_string()));
                    } else {
                        let _ = conn.execute("UPDATE task_stages SET status='pending', ended_at=NULL WHERE id=?", &[&st_id]);
                        add_event_conn(&conn, &tid, "stage_rework", &format!("阶段「{}」诊断产出未通过校验（{}/{}）→ 本阶段重试", s(stage, "title"), attempt_no, limit), json!({"stageId": st_id, "attemptNo": attempt_no}));
                    }
                }
                if let Some((question, next)) = notify_question {
                    crate::pipeline::finish_needs_input(state, task, &question).await;
                    return Ok(false);
                }
                return Ok(true);
            }
        }
        // 交付要求（Git 分支等）在阶段通过前按真实证据核验。
        let reqs = crate::deliverables::requires_from_stage(stage);
        if !reqs.is_empty() {
            let ev = crate::deliverables::evaluate_stage(task, stage, &output).await;
            let mut notify_question: Option<(String, String)> = None;
            {
                let conn = state.db.lock().unwrap();
                crate::deliverables::save_evaluation(&conn, &tid, stage, &ev, attempt_no, &run_id);
                if ev.ok {
                    add_event_conn(&conn, &tid, "deliverables_verified", &ev.summary, json!({"stageId": st_id, "attemptNo": attempt_no, "types": reqs}));
                } else {
                    let dsum = trunc(&ev.summary, 900);
                    let _ = conn.execute("UPDATE stage_attempts SET status='failed', verdict='DELIVERABLE_FAIL', gate_kind='deliverables', gate=?, run_id=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![json!({"ok": false, "items": ev.items}).to_string(), run_id, dsum, now_ms(), attempt_id]);
                    let _ = conn.execute("UPDATE task_stages SET verdict='DELIVERABLE_FAIL', summary=?, ended_at=?, feedback=?, feedback_kind='deliverable_fix' WHERE id=?", rusqlite::params![dsum, now_ms(), dsum, st_id]);
                    let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![dsum, tid]);
                    add_event_conn(&conn, &tid, "deliverables_failed", &format!("阶段「{}」交付要求未满足：{}", s(stage, "title"), trunc(&ev.summary, 300)), json!({"stageId": st_id, "attemptNo": attempt_no}));
                    let dlimit = if i(stage, "max_attempts") > 0 { i(stage, "max_attempts") } else { 3 };
                    if attempt_limit_reached(attempt_no, dlimit) {
                        let question_body = format!("Builder 在阶段「{}」连续 {} 次未能满足交付要求：\n{}", s(stage, "title"), attempt_no, dsum);
                        let question = format!("{}\n\n请补充或修正后重试（可回复说明，引擎会给一次加试）。", question_body);
                        let _ = create_decision(&conn, &tid, &st_id, "escalation", &question, json!(["继续修订（回复后重试）", "停止任务"]), &s(stage, "stage_key"));
                        let _ = conn.execute("UPDATE task_stages SET status='blocked' WHERE id=?", &[&st_id]);
                        add_event_conn(&conn, &tid, "stage_escalated", &format!("阶段「{}」交付要求连续 {} 次未满足 → 升级给人", s(stage, "title"), attempt_no), json!({"stageId": st_id, "attemptNo": attempt_no}));
                        notify_question = Some((question_body, "请补充或修正后回复，引擎会给一次加试。".to_string()));
                    } else {
                        // Same stage again (first non-passed stage is this Builder stage); feedback drives the fix prompt.
                        let _ = conn.execute("UPDATE task_stages SET status='pending', ended_at=NULL WHERE id=?", &[&st_id]);
                        add_event_conn(&conn, &tid, "stage_rework", &format!("阶段「{}」交付要求未满足（{}/{}）→ 本阶段重试", s(stage, "title"), attempt_no, dlimit), json!({"stageId": st_id, "attemptNo": attempt_no}));
                    }
                }
            }
            if let Some((question, next)) = notify_question {
                crate::pipeline::finish_needs_input(state, task, &question).await;
                return Ok(false);
            }
            if !ev.ok { return Ok(true); }
        }
        {
            let conn = state.db.lock().unwrap();
            let _ = conn.execute("UPDATE stage_attempts SET status='passed', verdict='PASS', gate_kind=?, run_id=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![if reqs.is_empty() { "artifact" } else { "deliverables+artifact" }, run_id, summary, now_ms(), attempt_id]);
            let _ = conn.execute("UPDATE task_stages SET status='passed', verdict='PASS', summary=?, ended_at=?, feedback='', feedback_kind='' WHERE id=?", rusqlite::params![summary, now_ms(), st_id]);
            let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![display_summary, tid]);
            add_event_conn(&conn, &tid, "stage_passed", &format!("阶段 {}/{}「{}」· {} 通过", seq, total, s(stage, "title"), role_label(&role)), json!({"stageId": st_id, "attemptNo": attempt_no, "runId": run_id}));
        }
        return Ok(true);
    }

    if role != "reviewer" && role != "tester" {
        return Err(format!("未知阶段角色：{}", role));
    }

    // ----- Reviewer / Tester gate -----
    let (mut text_pass, mut explicit) = crate::pipeline::parse_verdict(&output);
    // A Reviewer that changed the repos during the read-only conclusion review fails
    // regardless of the text it produced.
    if role == "reviewer" && mode == "diagnose_review" && ro_violation.is_some() {
        text_pass = false;
        explicit = true;
    }
    let gate_json: Value;
    let pass: bool;
    let verdict: String;
    let gate_kind: String;
    let mut final_summary: String;
    if role == "tester" && mode == "test_pre" {
        let g = verify::gate_after_tester_pre(&s(task, "workspace"), started, text_pass, explicit);
        let source = s(&g, "source");
        gate_kind = if source.is_empty() { "precheck".into() } else { source.clone() };
        pass = g.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
        verdict = { let v = s(&g, "verdict"); if v.is_empty() { if pass { "PASS".into() } else { "FAIL".into() } } else { v } };
        final_summary = if pass { "VERDICT: PASS\nTester 预验收（非 E2E）通过：预验收记录、环境分析、部署请求已就绪，进入部署门。".to_string() } else { verify::precheck_feedback(&g, started) };
        gate_json = g;
    } else if role == "tester" {
        let wfid = s(task, "workflow");
        let waived = verify::task_e2e_waived(task) && verify::e2e_waiver_allowed(&wfid);
        let require_e2e = verify::require_e2e_workflow(&wfid) && !waived;
        let g = if mode == "test_e2e_remote" {
            if waived { verify::gate_after_tester_waived(&s(task, "workspace"), started, text_pass, explicit) }
            else { let conn = state.db.lock().unwrap(); verify::gate_after_tester_remote(&conn, task, &s(task, "workspace"), started, text_pass, explicit) }
        } else if waived {
            verify::gate_after_tester_waived(&s(task, "workspace"), started, text_pass, explicit)
        } else {
            let conn = state.db.lock().unwrap();
            let fb = crate::deliverables::task_touches_frontend(&conn, &tid);
            verify::gate_after_tester_attested(&conn, &tid, &s(task, "workspace"), started, text_pass, explicit, require_e2e, fb)
        };
        let source = s(&g, "source");
        gate_kind = if source == "verdict-text" { "verdict-text".into() } else { format!("e2e:{}", source) };
        pass = g.get("pass").and_then(|v| v.as_bool()).unwrap_or(false);
        verdict = { let v = s(&g, "verdict"); if v.is_empty() { if pass { "PASS".into() } else { "FAIL".into() } } else { v } };
        final_summary = if source == "verdict-text" {
            if explicit { summary.clone() } else { format!("Tester 未给出 VERDICT（fail closed）：{}", trunc(&summary, 600)) }
        } else { verify::gate_feedback(&g) };
        if waived && source == "verdict-text" {
            let reason = s(task, "e2e_waiver_reason");
            final_summary.push_str(&format!("\n\n【人工豁免】用户已豁免 E2E 验收{}（不再要求 puck.verify.json / verification/report.json）。", if reason.trim().is_empty() { String::new() } else { format!("：{}", trunc(&reason, 200)) }));
        }
        gate_json = g;
    } else {
        // Reviewer: the VERDICT line is the gate contract; a missing verdict fails closed.
        gate_kind = "verdict-text".into();
        if explicit {
            pass = text_pass; verdict = if text_pass { "PASS".into() } else { "FAIL".into() };
            final_summary = summary.clone();
        } else {
            pass = false; verdict = "INVALID".into();
            final_summary = format!("Reviewer 未给出 VERDICT（fail closed，不默认通过）：{}", trunc(&summary, 600));
        }
        gate_json = json!({"pass": pass, "verdict": verdict, "source": "verdict-text", "explicit": explicit, "errors": if explicit { json!([]) } else { json!(["missing VERDICT"]) }});
    }

    // `review` lane: the Reviewer's verdict is about someone else's artifact and is the
    // deliverable itself — it must NOT trigger a rework loop on the review task. The
    // stage completes once the report is written; the verdict stays visible in summary/gate.
    let pass = if role == "reviewer" && mode == "review_only" { true } else { pass };

    let limit = i(stage, "max_attempts").max(1);
    // notify = Some((question, next)) → task goes to needs_input with a DecisionRequest.
    let mut notify: Option<(String, String)> = None;

    {
        let conn = state.db.lock().unwrap();
        let att_status = if verdict == "BLOCKED" { "blocked" } else if pass { "passed" } else { "failed" };
        let _ = conn.execute("UPDATE stage_attempts SET status=?, verdict=?, gate_kind=?, gate=?, run_id=?, summary=?, ended_at=? WHERE id=?",
            rusqlite::params![att_status, verdict, gate_kind, gate_json.to_string(), run_id, final_summary, now_ms(), attempt_id]);
        let _ = conn.execute("UPDATE task_stages SET verdict=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![verdict, final_summary, now_ms(), st_id]);
        if role == "reviewer" {
            let _ = conn.execute("UPDATE tasks SET review_summary=? WHERE id=?", rusqlite::params![final_summary, tid]);
            if mode == "review_only" {
                let _ = conn.execute("UPDATE tasks SET builder_summary=? WHERE id=?", rusqlite::params![display_summary, tid]);
            }
            add_event_conn(&conn, &tid, "review_result", &format!("Reviewer {}（阶段「{}」· 第 {} 次）", verdict, s(stage, "title"), attempt_no), json!({"stageId": st_id, "attemptNo": attempt_no, "runId": run_id, "pass": pass, "verdict": verdict, "explicit": explicit}));
        } else {
            let _ = conn.execute("UPDATE tasks SET test_summary=? WHERE id=?", rusqlite::params![final_summary, tid]);
            add_event_conn(&conn, &tid, "test_result", &format!("Tester {}（阶段「{}」· 第 {} 次{}）", verdict, s(stage, "title"), attempt_no, if gate_kind == "verdict-text" { "" } else { " · E2E 报告门禁" }), json!({"stageId": st_id, "attemptNo": attempt_no, "runId": run_id, "pass": pass, "verdict": verdict, "gateKind": gate_kind}));
        }

        let e2e_gate = role == "tester" && gate_kind.starts_with("e2e:");
        let waiver_hint = "\n若本任务无需 E2E 验证（如运维巡检、监控数据报告、文档类交付），可直接回复「不需要 E2E」或「豁免 E2E」：平台会记录人工豁免并按交付物结论验收，不再要求 puck.verify.json / verification/report.json，也不会重走 Builder → Reviewer。";
        if verdict == "BLOCKED" {
            let next = format!("修复环境后回复「重试 {}」继续。", s(task, "code"));
            let body = format!("Tester 端到端验证被环境/外部依赖阻塞（BLOCKED），未交由 Builder 返工。\n{}", crate::pipeline::format_delivery_summary(&final_summary, 700));
            let q = if e2e_gate { format!("{}{}\n\n下一步：{}", body, waiver_hint, next) } else { format!("{}\n\n下一步：{}", body, next) };
            let options = if e2e_gate { json!(["修复环境后重试", "豁免 E2E 并交付"]) } else { json!(["修复环境后重试"]) };
            let _ = create_decision(&conn, &tid, &st_id, "blocked", &q, options, &s(stage, "stage_key"));
            let _ = conn.execute("UPDATE task_stages SET status='blocked' WHERE id=?", &[&st_id]);
            add_event_conn(&conn, &tid, "stage_blocked", &format!("阶段「{}」被环境阻塞", s(stage, "title")), json!({"stageId": st_id, "verdict": "BLOCKED"}));
            notify = Some((if e2e_gate { format!("{}{}", body, waiver_hint) } else { body }, next));
        } else if pass {
            let _ = conn.execute("UPDATE task_stages SET status='passed', feedback='', feedback_kind='' WHERE id=?", &[&st_id]);
            add_event_conn(&conn, &tid, "stage_passed", &format!("阶段 {}/{}「{}」· {} 通过", seq, total, s(stage, "title"), role_label(&role)), json!({"stageId": st_id, "attemptNo": attempt_no, "runId": run_id}));
        } else if gate_kind == "e2e:e2e-remote-mismatch" {
            // Test env is stale / doesn't match the delivered commits: do NOT rework Builder.
            // Roll back to the deploy gate and ask the human to redeploy the latest commit.
            let stages_now = load_stages(&conn, &tid);
            if let Some(dep) = stages_now.iter().find(|x| s(x, "mode") == "deploy_gate" && i(x, "seq") < seq) {
                for x in &stages_now {
                    if i(x, "seq") >= i(dep, "seq") {
                        let _ = conn.execute("UPDATE task_stages SET status='pending', ended_at=NULL, verdict=NULL, summary=NULL, feedback='', feedback_kind='' WHERE id=?", &[&s(x, "id")]);
                    }
                }
                let _ = conn.execute("UPDATE tasks SET e2e_deploy=NULL, updated_at=? WHERE id=?", rusqlite::params![now_ms(), tid]);
                add_event_conn(&conn, &tid, "deploy_stale", &format!("阶段「{}」：测试环境与交付 commit 不一致或未确认 → 回到部署门重新确认", s(stage, "title")), json!({"stageId": st_id, "attemptNo": attempt_no}));
            } else {
                let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='answer' WHERE id=?", rusqlite::params![final_summary, st_id]);
                add_event_conn(&conn, &tid, "stage_rework", &format!("阶段「{}」未通过 → 原阶段重试", s(stage, "title")), json!({"stageId": st_id, "attemptNo": attempt_no}));
            }
        } else if attempt_limit_reached(attempt_no, limit) {
            let detail = if gate_kind == "verdict-text" { crate::pipeline::format_delivery_summary(&output, 700) } else { crate::pipeline::format_delivery_summary(&final_summary, 700) };
            let question_body = format!("{} 在阶段「{}」连续 {} 轮未通过（上限 {}）。\n{}", role_label(&role), s(stage, "title"), attempt_no, limit, detail);
            let next = if e2e_gate {
                format!("直接回复你的补充或修改要求，可再给一轮；回复「不需要 E2E」可直接豁免 E2E 并交付；或回复「停止 {}」停止任务。", s(task, "code"))
            } else {
                format!("直接回复你的补充或修改要求，可再给一轮；或回复「停止 {}」停止任务。", s(task, "code"))
            };
            let question = if e2e_gate { format!("{}{}\n\n下一步：{}", question_body, waiver_hint, next) } else { format!("{}\n\n下一步：{}", question_body, next) };
            let options = if e2e_gate { json!(["继续修订（回复你的要求后重试）", "豁免 E2E 并交付", "停止任务"]) } else { json!(["继续修订（回复你的要求后重试）", "停止任务"]) };
            let _ = create_decision(&conn, &tid, &st_id, "escalation", &question, options, &s(stage, "stage_key"));
            let _ = conn.execute("UPDATE task_stages SET status='blocked' WHERE id=?", &[&st_id]);
            add_event_conn(&conn, &tid, "stage_escalated", &format!("阶段「{}」{} 已到上限（{}/{}）→ 升级给人", s(stage, "title"), role_label(&role), attempt_no, limit), json!({"stageId": st_id, "attemptNo": attempt_no, "limit": limit}));
            notify = Some((if e2e_gate { format!("{}{}", question_body, waiver_hint) } else { question_body }, next));
        } else {
            // Rework: keep the same stages alive; send the producer back to work with this feedback.
            let stages_now = load_stages(&conn, &tid);
            let target = stages_now.iter().rev().find(|x| i(x, "seq") < seq && s(x, "role") == "builder").cloned();
            if let Some(tgt) = &target {
                let tseq = i(tgt, "seq");
                for x in &stages_now {
                    if i(x, "seq") >= tseq {
                        let _ = conn.execute("UPDATE task_stages SET status='pending', ended_at=NULL WHERE id=?", &[&s(x, "id")]);
                    }
                }
                let fk = if role == "tester" { "test_fix" } else { "review_fix" };
                let _ = conn.execute("UPDATE task_stages SET feedback=?, feedback_kind=? WHERE id=?", rusqlite::params![final_summary, fk, s(tgt, "id")]);
                add_event_conn(&conn, &tid, "stage_rework", &format!("阶段「{}」{} 未通过（{}/{}）→ 退回「{}」修订，复用原阶段", s(stage, "title"), role_label(&role), attempt_no, limit, s(tgt, "title")), json!({"stageId": st_id, "attemptNo": attempt_no, "reworkTo": s(tgt, "id"), "limit": limit}));
            } else {
                let _ = conn.execute("UPDATE task_stages SET status='pending', feedback=?, feedback_kind='answer' WHERE id=?", rusqlite::params![final_summary, st_id]);
                add_event_conn(&conn, &tid, "stage_rework", &format!("阶段「{}」{} 未通过（{}/{}）→ 原阶段重试", s(stage, "title"), role_label(&role), attempt_no, limit), json!({"stageId": st_id, "attemptNo": attempt_no, "limit": limit}));
            }
        }
    }

    // Review-only lane: the Reviewer writes `review-report.md` itself and returns a concise
    // delivery summary. Fall back to saving the raw reply if no fresh report file exists.
    if pass && role == "reviewer" && mode == "review_only" {
        let report_kept = crate::pipeline::ensure_review_report(&s(task, "workspace"), &s(task, "code"), &s(task, "title"), &output, started);
        if !report_kept {
            let conn = state.db.lock().unwrap();
            add_event_conn(&conn, &tid, "review_report_fallback", "Reviewer 未写出新的 review-report.md，已用最终回复落盘（降级）", json!({"stageId": st_id, "attemptNo": attempt_no}));
        }
    }

    if let Some((q, next)) = notify {
        crate::pipeline::finish_needs_input(state, task, &q).await;
        return Ok(false);
    }
    Ok(true)
}

/// Set the task-level status for UI compatibility, but keep the stage key visible.
fn set_task_stage_status(state: &AppState, task_id: &str, status: &str, stage: &str) {
    crate::pipeline::set_status(state, task_id, status, stage);
    let _ = stage;
}


// ---------------------------------------------------------------------------
// Deploy gate: human deployment confirmation + deploy info validation
// ---------------------------------------------------------------------------

fn deploy_host_allowed(snap: &Value, url: &str) -> bool {
    let allowed: Vec<String> = snap.pointer("/e2eConfig/deploy/allowedHosts").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|t| t.trim().to_lowercase())).collect()).unwrap_or_default();
    if allowed.is_empty() { return true; }
    let host = url.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("").split(':').next().unwrap_or("").to_lowercase();
    allowed.iter().any(|h| { let hh = h.trim_start_matches("*.").to_string(); host == h.trim() || host == hh || host.ends_with(&format!(".{}", hh)) })
}

fn deploy_gate_question(conn: &rusqlite::Connection, task: &Value) -> String {
    let tid = task_id(task);
    let branches = crate::deliverables::git_branches_for_task(conn, &tid);
    let mut manifest = String::new();
    if branches.is_empty() {
        manifest.push_str("- （未找到 git_branch 交付证据；请按交付说明部署对应服务）\n");
    } else {
        for b in &branches {
            manifest.push_str(&format!("- repo: `{}` · 分支 `{}` · HEAD `{}`\n", { let r = s(b, "repo"); if r.is_empty() { "(workspace)".to_string() } else { r } }, s(b, "branch"), s(b, "head")));
        }
    }
    let snap = crate::projects::snapshot_of_task(task);
    let pname = s(&snap, "name");
    let guide = s(&snap, "e2eGuide");
    let precheck = std::fs::read_to_string(std::path::Path::new(&s(task, "workspace")).join("verification/precheck.md")).map(|t| t.chars().take(1200).collect::<String>()).unwrap_or_default();
    let mut q = format!("【部署到测试环境（你）】任务 {}\n请人工把本轮交付的代码部署到专用测试环境（只部署测试环境、只用测试数据；不要合入 master、不要触碰生产）。\n\n部署清单（来自已核验的交付分支）：\n{}\n请把以上全部 repo 的最新 commit 部署到测试环境；如果某个 repo 不应部署/无需部署，请说明原因。", s(task, "code"), manifest);
    if !pname.is_empty() { q.push_str(&format!("\n所属项目：{}，E2E 模式：deploy。", pname)); }
    if !guide.trim().is_empty() { q.push_str(&format!("\n项目 E2E 手册摘要：\n{}", guide.chars().take(1200).collect::<String>())); }
    if !precheck.trim().is_empty() { q.push_str(&format!("\n预验收摘要：\n{}", precheck.chars().take(900).collect::<String>())); }
    q.push_str("\n\n部署完成后请回复以下信息（缺一不可，否则不会进入 E2E）：\n1) 测试环境 URL（http/https）\n2) 每个 repo 的部署 commit（建议完整 sha；短 sha 也可，必须与交付 HEAD 一致）\n3) 测试账号/登录说明（用于浏览器登录；不要发生产账号）\n4) 数据范围/清理约定（可用测试数据前缀）\n回复示例：`已部署 https://staging.example.com/ api=<sha> web=<sha>；测试账号：tester / ******；数据用 puck-test- 前缀`\n也可以在任务详情「部署门」卡片中填写并确认。\n若本次无需 E2E，可回复「豁免 E2E」；要停止任务请回复「停止 <任务编号>」。");
    q
}

fn normalize_deploy_commits(conn: &rusqlite::Connection, task: &Value, input: &[Value]) -> Vec<Value> {
    let tid = task_id(task);
    let branches = crate::deliverables::git_branches_for_task(conn, &tid);
    let mut out: Vec<Value> = vec![];
    // explicit {repo, commit}
    for c in input {
        let repo = s(c, "repo"); let commit = s(c, "commit").trim().to_string();
        if commit.is_empty() { continue; }
        let branch = c.get("branch").and_then(|v| v.as_str()).unwrap_or("").to_string();
        out.push(json!({"repo": repo, "branch": branch, "commit": commit}));
    }
    // fill repo from a lone expected branch when caller omitted repo
    if out.len() == 1 && s(&out[0], "repo").is_empty() && branches.len() == 1 { out[0]["repo"] = json!(s(&branches[0], "repo")); }
    // attach branches for traceability
    for c in out.iter_mut() {
        let repo = s(c, "repo");
        if let Some(b) = branches.iter().find(|b| s(b, "repo") == repo) { if s(c, "branch").is_empty() { c["branch"] = json!(s(b, "branch")); } }
    }
    out
}

fn validate_deploy_payload(conn: &rusqlite::Connection, task: &Value, payload: &Value) -> Result<Value, String> {
    let url = payload.get("url").and_then(|v| v.as_str()).unwrap_or("").trim().trim_end_matches('/').to_string();
    if url.is_empty() { return Err("缺少测试环境 URL".into()); }
    if !(url.starts_with("http://") || url.starts_with("https://")) { return Err("测试环境 URL 必须是 http(s) 地址".into()); }
    let snap = crate::projects::snapshot_of_task(task);
    if !deploy_host_allowed(&snap, &url) { return Err("测试环境 URL 的域名不在项目 allowedHosts 白名单内（请检查项目 E2E 配置）".into()); }
    let arr: Vec<Value> = payload.get("commits").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let commits = normalize_deploy_commits(conn, task, &arr);
    let branches = crate::deliverables::git_branches_for_task(conn, &task_id(task));
    for b in &branches {
        let repo = s(b, "repo"); let head = s(b, "head"); let branch = s(b, "branch");
        if head.is_empty() { continue; }
        let hit = commits.iter().find(|c| s(c, "repo") == repo || (repo.is_empty() && commits.len() == 1));
        let Some(c) = hit else { return Err(format!("部署 commit 缺少 {} 分支 {} 的确认（交付 HEAD {}）；请对每个交付 repo 提供 repo=commit", if repo.is_empty() { "(workspace)" } else { &repo }, branch, &head.chars().take(12).collect::<String>())); };
        let dc = s(c, "commit");
        if !(head == dc || head.starts_with(&dc) || dc.starts_with(&head)) {
            return Err(format!("部署 commit 与交付 HEAD 不一致：{} 交付 HEAD={}，你填写={}；请部署最新代码后再确认（不要把旧 commit 当作本轮验收版本）", if repo.is_empty() { "(workspace)" } else { &repo }, &head.chars().take(12).collect::<String>(), &dc.chars().take(12).collect::<String>()));
        }
        if s(c, "commit").len() < 7 { return Err(format!("{} 的部署 commit 太短，请填 7 位以上 sha", if repo.is_empty() { "(workspace)" } else { &repo })); }
    }
    let now = now_ms();
    let saved = json!({
        "url": url, "commits": commits,
        "note": payload.get("note").and_then(|v| v.as_str()).unwrap_or("").chars().take(1000).collect::<String>(),
        "accountNote": payload.get("accountNote").and_then(|v| v.as_str()).unwrap_or("").chars().take(1000).collect::<String>(),
        "confirmedAt": now, "source": payload.get("source").and_then(|v| v.as_str()).unwrap_or("api"),
    });
    Ok(saved)
}

/// Parse a deploy reply into the structured payload. Accepts `已部署 <url> repo=<sha>...`.
pub fn parse_deploy_reply(conn: &rusqlite::Connection, task: &Value, text: &str) -> Result<Value, String> {
    let url_re = regex::Regex::new(r"https?://[^\s，,；;）)】]+").map_err(|e| e.to_string())?;
    let url = url_re.find(text).map(|m| m.as_str().trim_end_matches(['.', '。', '；', ';', ')', '）', '】']).to_string()).unwrap_or_default();
    if url.is_empty() { return Err("没有找到测试环境 URL（http/https）".into()); }
    let branches = crate::deliverables::git_branches_for_task(conn, &task_id(task));
    let mut commits: Vec<Value> = vec![];
    for b in &branches {
        let repo = s(b, "repo");
        if repo.is_empty() { continue; }
        let re = regex::Regex::new(&format!(r"(?i)(?:^|[\s,，;；|/]){}\s*(?:=|:|@|：)\s*([0-9a-f]{{7,40}})", regex::escape(&repo))).map_err(|e| e.to_string())?;
        if let Some(c) = re.captures(text) { commits.push(json!({"repo": repo, "commit": c.get(1).map(|m| m.as_str()).unwrap_or("")})); }
    }
    if commits.is_empty() {
        let cre = regex::Regex::new(r"(?i)(?:commit|commits|sha|部署版本)\s*(?:=|:|：|为)?\s*([0-9a-f]{7,40})").map_err(|e| e.to_string())?;
        if let Some(c) = cre.captures(text) { commits.push(json!({"repo": if branches.len() == 1 { s(&branches[0], "repo") } else { String::new() }, "commit": c.get(1).map(|m| m.as_str()).unwrap_or("")})); }
    }
    if commits.is_empty() && branches.len() == 1 {
        let any = regex::Regex::new(r"(?i)\b([0-9a-f]{7,40})\b").map_err(|e| e.to_string())?;
        if let Some(c) = any.captures(text) { commits.push(json!({"repo": s(&branches[0], "repo"), "commit": c.get(1).map(|m| m.as_str()).unwrap_or("")})); }
    }
    let note = regex::Regex::new(r"(?i)(?:测试账号|账号|登录)[^\n；;]{0,120}").ok().and_then(|re| re.find(text).map(|m| m.as_str().to_string())).unwrap_or_default();
    let payload = json!({"url": url, "commits": commits, "accountNote": note, "note": ""});
    validate_deploy_payload(conn, task, &payload)
}

fn mark_stage_passed(conn: &rusqlite::Connection, stage: &Value, summary: &str, verdict: &str, gate: &Value) {
    let sid = s(stage, "id");
    let _ = conn.execute("UPDATE task_stages SET status='passed', verdict=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![verdict, summary, now_ms(), sid]);
    if let Some(att) = q1(conn, "SELECT * FROM stage_attempts WHERE stage_id=? ORDER BY attempt_no DESC LIMIT 1", &[&sid]) {
        let _ = conn.execute("UPDATE stage_attempts SET status='passed', verdict=?, gate_kind=?, gate=?, summary=?, ended_at=? WHERE id=?", rusqlite::params![verdict, if s(stage, "mode") == "deploy_gate" { "deploy-gate" } else { "human-gate" }, gate.to_string(), summary, now_ms(), s(&att, "id")]);
    }
}

/// Apply an explicit E2E waiver at the deploy gate: record waiver, pass the deploy gate and
/// skip the remaining remote E2E Tester stage. Used for both API and workbench answers.
fn apply_deploy_waiver(conn: &rusqlite::Connection, task_id: &str, stage: &Value, text: &str) {
    let now = now_ms();
    let _ = conn.execute("UPDATE tasks SET e2e_waived=1, e2e_waiver_reason=?, e2e_waived_at=?, e2e_deploy=NULL, updated_at=? WHERE id=?", rusqlite::params![text, now, now, task_id]);
    let gate = json!({"pass": true, "verdict": "HUMAN", "waived": true, "waiverReason": text, "mode": "deploy_gate"});
    mark_stage_passed(conn, stage, &format!("人工豁免 E2E：{}", text), "HUMAN", &gate);
    let stages = load_stages(conn, task_id);
    let seq = i(stage, "seq");
    for st in stages.iter().filter(|x| i(x, "seq") > seq && s(x, "mode") == "test_e2e_remote" && s(x, "status") != "passed") {
        mark_stage_passed(conn, st, "用户已豁免 E2E，跳过指定测试环境验收", "WAIVED", &json!({"pass": true, "verdict": "WAIVED", "waived": true}));
    }
    add_event_conn(conn, task_id, "e2e_waived", &format!("用户已豁免 E2E 验收：{}", trunc(text, 200)), json!({"reason": text, "via": "deploy_gate", "stageId": s(stage, "id")}));
}

/// API + shared helper: confirm the deployment for a task waiting at its deploy gate.
/// Validates URL / allowedHosts / per-repo commit vs delivered HEAD, saves tasks.e2e_deploy,
/// passes the deploy stage and resumes the pipeline.
pub fn confirm_deploy(state: &AppState, task_id_or_code: &str, payload: &Value) -> Result<Value, String> {
    let task = { let conn = state.db.lock().unwrap(); get_task(&conn, task_id_or_code).ok_or("任务不存在")? };
    let tid = task_id(&task);
    if s(&task, "status") == "archived" { return Err("任务已归档，仅保留过程记录与交付物，不可继续部署确认或执行".into()); }
    if s(&task, "e2e_mode") != "deploy" { return Err("当前任务不是 deploy E2E 模式，无需部署确认".into()); }
    let conn = state.db.lock().unwrap();
    let stages = load_stages(&conn, &tid);
    let stage = stages.iter().find(|x| s(x, "mode") == "deploy_gate" && s(x, "status") != "passed").cloned().ok_or("当前不在等待部署确认（部署门已通过或尚未到达）")?;
    let mut p = payload.clone();
    if p.get("source").is_none() { p["source"] = json!("api"); }
    let saved = validate_deploy_payload(&conn, &task, &p)?;
    let _ = conn.execute("UPDATE tasks SET e2e_deploy=?, updated_at=? WHERE id=?", rusqlite::params![saved.to_string(), now_ms(), tid]);
    let summary = format!("人工确认部署：{}（{} 个 repo commit）", s(&saved, "url"), saved.get("commits").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0));
    mark_stage_passed(&conn, &stage, &summary, "HUMAN", &json!({"pass": true, "verdict": "HUMAN", "deploy": saved, "mode": "deploy_gate"}));
    let _ = conn.execute("UPDATE decision_requests SET status='answered', answer=?, answered_at=? WHERE task_id=? AND status='open' AND kind='deploy_gate'", rusqlite::params![format!("已确认部署 {}", s(&saved, "url")), now_ms(), tid]);
    add_event_conn(&conn, &tid, "deploy_confirmed", &format!("部署确认：{}", s(&saved, "url")), json!({"deploy": saved}));
    drop(conn);
    crate::pipeline::start_pipeline(state.clone(), tid.clone());
    let conn = state.db.lock().unwrap();
    let fresh = get_task(&conn, &tid).unwrap_or(task);
    Ok(json!({"task": fresh, "deploy": saved}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_budget_is_inclusive_of_the_last_allowed_attempt() {
        assert!(!attempt_limit_reached(1, 2));
        assert!(attempt_limit_reached(2, 2));
        assert!(attempt_limit_reached(3, 2));
        assert!(attempt_limit_reached(1, 1));
        // Builder stages use 0 = unlimited.
        assert!(!attempt_limit_reached(99, 0));
    }

    #[test]
    fn inputs_text_joins_and_inputs_kind_uses_newest() {
        let rows = vec![json!({"text":"第一个补充","kind":"steer"}), json!({"text":"A 方案","kind":"answer"})];
        assert_eq!(inputs_text(&rows), "第一个补充\nA 方案");
        assert_eq!(inputs_kind(&rows), "answer");
    }

    #[test]
    fn user_followups_block_keeps_latest_applied_user_requirements_for_judges() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE task_inputs (id TEXT PRIMARY KEY, task_id TEXT, text TEXT, kind TEXT, status TEXT, created_at INTEGER);").unwrap();
        for (id, task, text, kind, status, at) in [
            ("i1", "t1", "需要加个broker集群id", "answer", "applied", 10),
            ("i2", "t1", "把feature/lim845-meta-extract-master这个分支的修改也merge进来吧", "signoff_fix", "applied", 20),
            ("i3", "t1", "已丢弃的旧插话", "steer", "discarded", 30),
            ("i4", "t1", "还待处理的插话", "steer", "pending", 40),
            ("i5", "t2", "别的任务的补充", "signoff_fix", "applied", 50),
        ] {
            conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at) VALUES(?,?,?,?,?,?)",
                rusqlite::params![id, task, text, kind, status, at]).unwrap();
        }
        let b = user_followups_block(&conn, "t1");
        assert!(b.contains("用户确认 / 回答"));
        assert!(b.contains("用户退回/修改要求"));
        assert!(b.contains("把feature/lim845-meta-extract-master这个分支的修改也merge进来吧"));
        assert!(!b.contains("已丢弃的旧插话"));
        assert!(!b.contains("还待处理的插话"));
        assert!(!b.contains("别的任务的补充"));
        assert!(b.find("broker").unwrap() < b.find("lim845").unwrap(), "input_notes should be in chronological order");
        assert!(b.contains("以用户最新要求为准"));

        let mut reviewer_body = "review".to_string();
        append_user_followups_for_judge("reviewer", &mut reviewer_body, &conn, "t1");
        assert!(reviewer_body.contains("lim845"));
        let mut builder_body = "build".to_string();
        append_user_followups_for_judge("builder", &mut builder_body, &conn, "t1");
        assert_eq!(builder_body, "build", "builder already receives the current feedback explicitly");
    }

    #[test]
    fn user_followups_block_limits_to_latest_five_applied_inputs() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE task_inputs (id TEXT PRIMARY KEY, task_id TEXT, text TEXT, kind TEXT, status TEXT, created_at INTEGER);").unwrap();
        for n in 0..7 {
            conn.execute("INSERT INTO task_inputs(id,task_id,text,kind,status,created_at) VALUES(?,?,?,?,?,?)",
                rusqlite::params![format!("i{n}"), "t1", format!("要求{n}"), "steer", "applied", n]).unwrap();
        }
        let b = user_followups_block(&conn, "t1");
        assert!(!b.contains("要求0"));
        assert!(!b.contains("要求1"));
        assert!(b.contains("要求2"));
        assert!(b.contains("要求6"));
    }

    fn mem_conn_for_resume() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("
          CREATE TABLE task_stages (id TEXT PRIMARY KEY, task_id TEXT, seq INTEGER, stage_key TEXT, title TEXT, detail TEXT, role TEXT, mode TEXT, status TEXT, attempt_count INTEGER DEFAULT 0, max_attempts INTEGER DEFAULT 0, feedback TEXT DEFAULT '', feedback_kind TEXT DEFAULT '', verdict TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER, requires TEXT DEFAULT '[]');
          CREATE TABLE stage_attempts (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, attempt_no INTEGER, role TEXT, run_id TEXT, status TEXT, verdict TEXT, gate_kind TEXT, gate TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER);
          CREATE TABLE decision_requests (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, kind TEXT, question TEXT, options TEXT, resume_to TEXT, status TEXT, answer TEXT, created_at INTEGER, answered_at INTEGER);
          CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT, text TEXT, meta TEXT, created_at INTEGER);
        ").unwrap();
        c
    }

    #[test]
    fn review_only_return_reopens_reviewer_and_keeps_attempt_history_ids_unique() {
        let conn = mem_conn_for_resume();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,verdict) VALUES('r1','t1',1,'r1-review','Reviewer 评审','reviewer','review_only','passed',1,2,'FAIL')", []).unwrap();
        assert!(reopen_from_last_builder(&conn, "t1", "请更简洁，并补充改写建议", "signoff_fix"));
        let st = q1(&conn, "SELECT * FROM task_stages WHERE id='r1'", &[]).unwrap();
        assert_eq!(s(&st, "status"), "pending");
        // Next attempt_no = attempt_count + 1 = 2 → no collision with the existing -a1 row.
        assert_eq!(i(&st, "attempt_count"), 1);
        // Fresh budget: one full round of 2 more attempts (attempt_no 2 and 3).
        assert_eq!(i(&st, "max_attempts"), 3);
        assert_eq!(s(&st, "feedback"), "请更简洁，并补充改写建议");
        assert_eq!(s(&st, "feedback_kind"), "signoff_fix");
        // Existing attempt row stays intact (nothing deleted/overwritten by the reopen).
        conn.execute("INSERT INTO stage_attempts(id,task_id,stage_id,attempt_no,role,status,verdict,started_at) VALUES('r1-a1','t1','r1',1,'reviewer','passed','FAIL',1)", []).unwrap();
        conn.execute("INSERT INTO stage_attempts(id,task_id,stage_id,attempt_no,role,status,verdict,started_at) VALUES('r1-a2','t1','r1',2,'reviewer','passed','PASS',2)", []).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM stage_attempts WHERE stage_id='r1'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn escalation_resume_grows_budget_instead_of_rewinding_attempt_history() {
        let conn = mem_conn_for_resume();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status,attempt_count,max_attempts,verdict) VALUES('s1','t1',1,'s1-builder','Builder 产出','builder','blocked',3,3,'DELIVERABLE_FAIL')", []).unwrap();
        conn.execute("INSERT INTO decision_requests(id,task_id,stage_id,kind,question,status,created_at) VALUES('d1','t1','s1','escalation','q','open',1)", []).unwrap();
        resume_after_input(&conn, "t1", "按这个关联", "retry");
        let st = q1(&conn, "SELECT * FROM task_stages WHERE id='s1'", &[]).unwrap();
        assert_eq!(s(&st, "status"), "pending");
        assert_eq!(i(&st, "attempt_count"), 3, "history counter must not rewind");
        assert_eq!(i(&st, "max_attempts"), 4, "one extra attempt is granted by growing budget");
        assert!(s(&st, "feedback").contains("按这个关联"), "feedback={}", s(&st, "feedback"));
        assert_eq!(s(&st, "feedback_kind"), "answer");
        let dr = q1(&conn, "SELECT * FROM decision_requests WHERE id='d1'", &[]).unwrap();
        assert_eq!(s(&dr, "status"), "answered");
    }

    #[test]
    fn builder_deliverable_escalation_retries_same_stage_not_plan() {
        let conn = mem_conn_for_resume();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status,attempt_count,max_attempts,verdict) VALUES('p1','t1',1,'s1-builder','方案（Builder）','builder','passed',1,0,'PASS')", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status,attempt_count,max_attempts,verdict) VALUES('r1','t1',2,'s2-human','方案确认（你）','human','passed',1,0,'HUMAN')", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status,attempt_count,max_attempts,verdict) VALUES('b1','t1',3,'s3-builder','开发实现（Builder）','builder','blocked',6,3,'DELIVERABLE_FAIL')", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,status,attempt_count,max_attempts,verdict) VALUES('r2','t1',4,'s4-reviewer','Code Review（Reviewer）','reviewer','pending',0,2,NULL)", []).unwrap();
        conn.execute("INSERT INTO decision_requests(id,task_id,stage_id,kind,question,status,created_at) VALUES('d1','t1','b1','escalation','q','open',1)", []).unwrap();
        resume_after_input(&conn, "t1", "流水线已补好，请重新提交证据", "retry");
        let p = q1(&conn, "SELECT * FROM task_stages WHERE id='p1'", &[]).unwrap();
        let r = q1(&conn, "SELECT * FROM task_stages WHERE id='r1'", &[]).unwrap();
        let b = q1(&conn, "SELECT * FROM task_stages WHERE id='b1'", &[]).unwrap();
        assert_eq!(s(&p, "status"), "passed", "plan stage must stay passed");
        assert_eq!(s(&r, "status"), "passed", "human gate must stay passed");
        assert_eq!(s(&b, "status"), "pending");
        assert_eq!(i(&b, "max_attempts"), 4, "builder gets one extra attempt");
        assert!(s(&b, "feedback").contains("流水线已补好"));
        assert_eq!(s(&b, "feedback_kind"), "answer");
    }

    #[tokio::test]
    async fn deliverable_retry_uses_stage_budget_and_escalates_after_it_is_spent() {
        let dir = std::env::temp_dir().join(format!("puck-deliv-retry-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir); std::fs::create_dir_all(&dir).unwrap();
        // No repo → git_branch can never be verified → every attempt fails the deliverables gate.
        // evaluate_stage is the gate body; run it with growing attempt numbers to prove the
        // 3-attempt budget boundary (attempt 3 is the last one; resume grants 4 via max_attempts+1).
        let task = json!({"workspace": dir.to_str().unwrap()});
        let stage = json!({"id":"s1","seq":1,"role":"builder","requires":["git_branch"],"max_attempts":3});
        let ev = crate::deliverables::evaluate_stage(&task, &stage, "no evidence").await;
        assert!(!ev.ok);
        assert!(attempt_limit_reached(3, i(&stage, "max_attempts")));
        assert!(!attempt_limit_reached(2, i(&stage, "max_attempts")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_input_kind_maps_to_existing_labels() {
        assert_eq!(stage_input_kind("builder", "plan", 1, ""), "plan");
        assert_eq!(stage_input_kind("builder", "implement", 1, ""), "develop");
        assert_eq!(stage_input_kind("builder", "build", 1, ""), "initial");
        assert_eq!(stage_input_kind("builder", "build", 2, "review_fix"), "review_fix");
        assert_eq!(stage_input_kind("builder", "diagnose", 2, "diagnose_fix"), "diagnose_fix");
        assert_eq!(stage_input_kind("builder", "diagnose", 2, "diagnose_continue"), "diagnose_continue");
        assert_eq!(stage_input_kind("reviewer", "review", 1, ""), "review");
        assert_eq!(stage_input_kind("reviewer", "review", 2, ""), "recheck");
        assert_eq!(stage_input_kind("tester", "test", 1, ""), "test");
        assert_eq!(stage_input_kind("tester", "test", 2, ""), "retest");
        assert_eq!(stage_input_kind("tester", "test", 2, "e2e_waiver"), "retest");
    }

    #[test]
    fn extracts_numbered_pending_items_from_plan_md() {
        // Mirrors PUCK-4's PLAN.md section structure: a dedicated 「待确认项」 subsection
        // below 「风险与待确认项」; the risk table and later sections must not leak in.
        let md = "# 方案\n\n## 7. 风险与待确认项\n\n### 7.1 风险与缓解\n\n| 风险 | 说明 |\n| --- | --- |\n| 出向影响面 | 2000+ 服务 |\n\n### 7.2 待确认项\n\n1. **H2/H3/gRPC 跳过是否给业务可见提示**：本期仅内部指标可查，是否纳入本期范围待确认。\n2. **数据面性能**：需要压测验证，压测环境与基线指标待确认。\n3. **web 合入基线**：基于 feature 分支还是 master。\n\n## 8. 其他\n\n1. 不应被收集的条目\n";
        let items = extract_pending_items(md);
        assert_eq!(items.len(), 3, "items={:?}", items);
        assert!(items[0].contains("H2/H3"));
        assert!(items[1].contains("数据面性能"));
        assert!(items[2].contains("web 合入基线"));
        assert!(items.iter().all(|x| !x.contains("不应被收集")));
    }

    #[test]
    fn pending_items_treat_none_and_placeholders_as_empty() {
        assert!(extract_pending_items("## 待确认项\n\n无\n").is_empty());
        assert!(extract_pending_items("## 待确认项\n\n- 无\n- 暂无\n").is_empty());
        assert!(extract_pending_items("## 待确认项\n\n无待确认项。\n").is_empty());
        assert!(extract_pending_items("## 目标与范围\n\n没有待确认项小节的方案正文。\n").is_empty());
        assert!(extract_pending_items("").is_empty());
    }

    #[test]
    fn combined_risk_and_pending_section_is_used_when_no_dedicated_subsection() {
        let md = "## 7. 风险与待确认项\n\n1. 需要确认是否开启 X\n2. 需要确认基线分支\n\n## 8. 交付\n\n- 普通列表不算\n";
        let items = extract_pending_items(md);
        assert_eq!(items.len(), 2, "items={:?}", items);
        assert!(items[0].contains("是否开启 X"));
    }

    #[test]
    fn nested_bullets_stay_part_of_their_numbered_item() {
        let md = "## 待确认项\n\n1. **输出用 JSON 还是 YAML？**\n   - 要确认什么：序列化格式。\n   - 默认建议：JSON。\n2. **默认阈值选 10 还是 20？**\n   - 要确认什么：阈值。\n   - 默认建议：10。\n\n以上两项确认前不进入开发。\n";
        let items = extract_pending_items(md);
        assert_eq!(items.len(), 2, "items={:?}", items);
        assert!(items[0].contains("输出用 JSON 还是 YAML") && items[0].contains("默认建议"));
        assert!(items[1].contains("默认阈值") && items[1].contains("默认建议"));
    }

    #[test]
    fn pending_heading_without_pending_keeps_risks_out() {
        // A 「风险」-only section must not trigger the plan confirmation gate.
        let md = "## 5. 风险\n\n- 风险 A\n- 风险 B\n\n## 6. 结论\n\n暂无\n";
        assert!(extract_pending_items(md).is_empty());
    }

    #[test]
    fn plan_pending_items_reads_workspace_plan_md() {
        let dir = std::env::temp_dir().join(format!("puck-plan-pending-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(plan_pending_items(dir.to_str().unwrap()).is_empty(), "missing PLAN.md → no pending items");
        std::fs::write(dir.join("PLAN.md"), "## 待确认项\n\n1. 确认 A\n2. 确认 B\n").unwrap();
        let items = plan_pending_items(dir.to_str().unwrap());
        assert_eq!(items, vec!["确认 A", "确认 B"]);
        std::fs::write(dir.join("PLAN.md"), "## 待确认项\n\n无\n").unwrap();
        assert!(plan_pending_items(dir.to_str().unwrap()).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn mem_conn_for_waiver() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("
          CREATE TABLE tasks (id TEXT PRIMARY KEY, test_summary TEXT, e2e_waived INTEGER NOT NULL DEFAULT 0, e2e_waiver_reason TEXT, e2e_waived_at INTEGER);
          CREATE TABLE task_stages (id TEXT PRIMARY KEY, task_id TEXT, seq INTEGER, stage_key TEXT, title TEXT, detail TEXT, role TEXT, mode TEXT, status TEXT, attempt_count INTEGER DEFAULT 0, max_attempts INTEGER DEFAULT 0, feedback TEXT DEFAULT '', feedback_kind TEXT DEFAULT '', verdict TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER);
          CREATE TABLE stage_attempts (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, attempt_no INTEGER, role TEXT, run_id TEXT, status TEXT, verdict TEXT, gate_kind TEXT, gate TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER);
          CREATE TABLE decision_requests (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, kind TEXT, question TEXT, options TEXT, resume_to TEXT, status TEXT, answer TEXT, created_at INTEGER, answered_at INTEGER);
          CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT, text TEXT, meta TEXT, created_at INTEGER);
          CREATE TABLE runs (id TEXT PRIMARY KEY, output TEXT);
        ").unwrap();
        c
    }

    fn seed_tester_e2e_escalation(c: &rusqlite::Connection, tester_output: &str) {
        c.execute("INSERT INTO tasks(id,test_summary) VALUES('t1','E2E FAIL')", []).unwrap();
        c.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,verdict) VALUES('b1','t1',1,'s1-builder','Builder 产出','builder','build','passed',1,0,'PASS')", []).unwrap();
        c.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,verdict) VALUES('r1','t1',2,'s2-reviewer','Reviewer 审核','reviewer','review','passed',1,2,'PASS')", []).unwrap();
        c.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,verdict) VALUES('x1','t1',3,'s3-tester','Tester 验收','tester','test','blocked',2,2,'FAIL')", []).unwrap();
        c.execute("INSERT INTO runs(id,output) VALUES('run_t1',?)", [tester_output]).unwrap();
        let gate = json!({"pass":false,"verdict":"FAIL","source":"e2e-missing"}).to_string();
        c.execute("INSERT INTO stage_attempts(id,task_id,stage_id,attempt_no,role,run_id,status,verdict,gate_kind,gate,summary,started_at,ended_at) VALUES('x1-a1','t1','x1',1,'tester','run_t1','failed','FAIL','e2e:e2e-missing',?,'E2E FAIL',1,2)", [&gate]).unwrap();
        c.execute("INSERT INTO stage_attempts(id,task_id,stage_id,attempt_no,role,run_id,status,verdict,gate_kind,gate,summary,started_at,ended_at) VALUES('x1-a2','t1','x1',2,'tester','run_t1','failed','FAIL','e2e:e2e-missing',?,'E2E FAIL',3,4)", [&gate]).unwrap();
        c.execute("INSERT INTO decision_requests(id,task_id,stage_id,kind,question,options,resume_to,status,created_at) VALUES('d1','t1','x1','escalation','q','[]','s3-tester','open',5)", []).unwrap();
    }

    #[test]
    fn e2e_waiver_answer_honours_existing_tester_pass_without_builder_round() {
        let conn = mem_conn_for_waiver();
        seed_tester_e2e_escalation(&conn, "所有验收项通过。\n\nVERDICT: PASS\n");
        resume_after_input(&conn, "t1", "这个任务不需要e2e", "answer");
        let t = q1(&conn, "SELECT * FROM tasks WHERE id='t1'", &[]).unwrap();
        assert_eq!(i(&t, "e2e_waived"), 1);
        assert_eq!(s(&t, "e2e_waiver_reason"), "这个任务不需要e2e");
        let b = q1(&conn, "SELECT * FROM task_stages WHERE id='b1'", &[]).unwrap();
        let r = q1(&conn, "SELECT * FROM task_stages WHERE id='r1'", &[]).unwrap();
        let x = q1(&conn, "SELECT * FROM task_stages WHERE id='x1'", &[]).unwrap();
        assert_eq!(s(&b, "status"), "passed");
        assert_eq!(s(&r, "status"), "passed");
        assert_eq!(s(&x, "status"), "passed", "tester must pass via human waiver");
        assert_eq!(s(&x, "verdict"), "PASS");
        assert_eq!(i(&x, "attempt_count"), 2, "no extra Builder/Reviewer/Tester round");
        let a2 = q1(&conn, "SELECT * FROM stage_attempts WHERE id='x1-a2'", &[]).unwrap();
        assert_eq!(s(&a2, "status"), "passed");
        assert_eq!(s(&a2, "verdict"), "PASS");
        assert_eq!(s(&a2, "gate_kind"), "e2e:human-waiver");
        assert_eq!(s(&a2, "gate"), json!({"pass":true,"verdict":"PASS","source":"human-waiver","waived":true,"waiverReason":"这个任务不需要e2e","textVerdict":"PASS","explicit":true}).to_string());
        let d = q1(&conn, "SELECT * FROM decision_requests WHERE id='d1'", &[]).unwrap();
        assert_eq!(s(&d, "status"), "answered");
        let ev: i64 = conn.query_row("SELECT COUNT(*) FROM events WHERE task_id='t1' AND type='e2e_waived'", [], |r| r.get(0)).unwrap();
        assert_eq!(ev, 1);
    }

    #[test]
    fn e2e_waiver_without_text_pass_only_retries_tester() {
        let conn = mem_conn_for_waiver();
        seed_tester_e2e_escalation(&conn, "验收未完成。\n\nVERDICT: FAIL\n");
        resume_after_input(&conn, "t1", "不用 E2E 了，直接交付", "answer");
        let b = q1(&conn, "SELECT * FROM task_stages WHERE id='b1'", &[]).unwrap();
        let r = q1(&conn, "SELECT * FROM task_stages WHERE id='r1'", &[]).unwrap();
        let x = q1(&conn, "SELECT * FROM task_stages WHERE id='x1'", &[]).unwrap();
        assert_eq!(s(&b, "status"), "passed");
        assert_eq!(s(&r, "status"), "passed");
        assert_eq!(s(&x, "status"), "pending", "only Tester is retried");
        assert_eq!(s(&x, "feedback_kind"), "e2e_waiver");
        assert_eq!(i(&x, "max_attempts"), 3, "one extra attempt for the waived Tester retest");
        assert_eq!(i(&x, "attempt_count"), 2, "history counter preserved");
        assert!(s(&x, "feedback").contains("用户已豁免 E2E"));
        let ev: i64 = conn.query_row("SELECT COUNT(*) FROM events WHERE task_id='t1' AND type='e2e_waived'", [], |r| r.get(0)).unwrap();
        assert_eq!(ev, 1);
    }

    #[test]
    fn non_e2e_tester_escalation_keeps_existing_rework_behaviour() {
        let conn = mem_conn_for_waiver();
        seed_tester_e2e_escalation(&conn, "未通过。\n\nVERDICT: FAIL\n");
        // Make the last Tester failure a verdict-text failure (not an E2E gate) → normal path.
        conn.execute("UPDATE stage_attempts SET gate_kind='verdict-text', gate=NULL WHERE id='x1-a2'", []).unwrap();
        resume_after_input(&conn, "t1", "这个任务不需要e2e", "answer");
        let t = q1(&conn, "SELECT * FROM tasks WHERE id='t1'", &[]).unwrap();
        assert_eq!(i(&t, "e2e_waived"), 0, "waiver only applies to E2E gate failures");
        let b = q1(&conn, "SELECT * FROM task_stages WHERE id='b1'", &[]).unwrap();
        assert_eq!(s(&b, "status"), "pending", "normal escalation still rewinds to Builder");
    }

    #[test]
    fn failed_e2e_report_is_not_waived_into_a_pass() {
        let conn = mem_conn_for_waiver();
        seed_tester_e2e_escalation(&conn, "所有验收项通过。\n\nVERDICT: PASS\n");
        // A real report gate failure (failed checks) is NOT an E2E-only exemption.
        let report_gate = json!({"pass":false,"verdict":"FAIL","source":"report","failures":[{"id":"TC-1","result":"failed"}]}).to_string();
        conn.execute("UPDATE stage_attempts SET gate_kind='e2e:report', gate=? WHERE stage_id='x1'", [&report_gate]).unwrap();
        resume_after_input(&conn, "t1", "这个任务不需要e2e", "answer");
        let t = q1(&conn, "SELECT * FROM tasks WHERE id='t1'", &[]).unwrap();
        assert_eq!(i(&t, "e2e_waived"), 0, "waiver must not hide real report failures");
        let x = q1(&conn, "SELECT * FROM task_stages WHERE id='x1'", &[]).unwrap();
        assert_eq!(s(&x, "status"), "pending");
        let b = q1(&conn, "SELECT * FROM task_stages WHERE id='b1'", &[]).unwrap();
        assert_eq!(s(&b, "status"), "pending", "normal rework path preserved");
        assert_eq!(s(&b, "feedback_kind"), "test_fix");
        assert!(s(&b, "feedback").contains("不需要e2e"));
    }

    #[test]
    fn pending_steer_on_reviewer_or_tester_appends_feedback_instead_of_rewinding() {
        let conn = mem_conn_for_waiver();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts) VALUES('u1','t1',1,'s1-builder','Builder 产出','builder','build','passed',1,0)", []).unwrap();
        conn.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts) VALUES('rv1','t1',2,'s2-reviewer','Reviewer 审核','reviewer','review','pending',1,2)", []).unwrap();
        let rv = q1(&conn, "SELECT * FROM task_stages WHERE id='rv1'", &[]).unwrap();
        assert!(append_pending_feedback(&conn, &rv, "只看 region-b 集群", "steer"));
        let rv2 = q1(&conn, "SELECT * FROM task_stages WHERE id='rv1'", &[]).unwrap();
        assert_eq!(s(&rv2, "feedback"), "只看 region-b 集群");
        assert_eq!(s(&rv2, "feedback_kind"), "steer");
        assert_eq!(s(&q1(&conn, "SELECT * FROM task_stages WHERE id='u1'", &[]).unwrap(), "status"), "passed", "Builder must not be reopened");
        // A running stage cannot take feedback → caller falls back.
        conn.execute("UPDATE task_stages SET status='running' WHERE id='rv1'", []).unwrap();
        let running = q1(&conn, "SELECT * FROM task_stages WHERE id='rv1'", &[]).unwrap();
        assert!(!append_pending_feedback(&conn, &running, "迟到的插话", "steer"));
    }


    fn mem_conn_for_deploy() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("
          CREATE TABLE tasks (id TEXT PRIMARY KEY, code TEXT, title TEXT, prompt TEXT, status TEXT, project_id TEXT, project_source TEXT, project_snapshot TEXT, e2e_mode TEXT, e2e_deploy TEXT, workflow TEXT, workflow_config TEXT, workspace TEXT, group_id TEXT, created_at INTEGER, updated_at INTEGER);
          CREATE TABLE task_deliverables (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, stage_seq INTEGER DEFAULT 0, type TEXT, label TEXT, required INTEGER DEFAULT 1, status TEXT DEFAULT 'pending', value TEXT, url TEXT, external_id TEXT, title TEXT, detail TEXT, evidence TEXT, attempt_no INTEGER DEFAULT 0, run_id TEXT, checked_at INTEGER, created_at INTEGER);
          CREATE TABLE task_stages (id TEXT PRIMARY KEY, task_id TEXT, seq INTEGER, stage_key TEXT, title TEXT, detail TEXT, role TEXT, mode TEXT, status TEXT, attempt_count INTEGER DEFAULT 0, max_attempts INTEGER DEFAULT 0, feedback TEXT DEFAULT '', feedback_kind TEXT DEFAULT '', verdict TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER, requires TEXT DEFAULT '[]');
          CREATE TABLE stage_attempts (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, attempt_no INTEGER, role TEXT, run_id TEXT, status TEXT, verdict TEXT, gate_kind TEXT, gate TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER);
          CREATE TABLE decision_requests (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, kind TEXT, question TEXT, options TEXT, resume_to TEXT, status TEXT, answer TEXT, payload TEXT, created_at INTEGER, answered_at INTEGER);
          CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT, text TEXT, meta TEXT, created_at INTEGER);
        ").unwrap();
        c
    }

    fn seed_deploy_task(conn: &rusqlite::Connection) -> Value {
        let snap = json!({"id":"p1","name":"示例项目","slug":"example","e2eMode":"deploy","e2eConfig":{"deploy":{"allowedHosts":["staging.example.com","*.staging.example.com"]}}});
        conn.execute("INSERT INTO tasks(id,code,title,status,project_id,project_source,project_snapshot,e2e_mode,workflow,workspace,group_id,created_at,updated_at) VALUES('t1','PUCK-T','deploy test','testing','p1','explicit',?,'deploy','dev','/tmp/ws','default',1,1)", rusqlite::params![snap.to_string()]).unwrap();
        conn.execute("INSERT INTO task_deliverables(id,task_id,stage_seq,type,status,value,evidence,created_at) VALUES('d1','t1',1,'git_branch','verified',?,'',1)", rusqlite::params![json!([{"repo":"api","branch":"feature/x","head":"abcdef1234567890"},{"repo":"web","branch":"feature/x","head":"1234567890abcdef"}]).to_string()]).unwrap();
        get_task(conn, "t1").unwrap()
    }

    #[test]
    fn deploy_payload_validates_url_host_and_commit_against_delivered_head() {
        let conn = mem_conn_for_deploy();
        let task = seed_deploy_task(&conn);
        let ok = validate_deploy_payload(&conn, &task, &json!({
            "url":"https://staging.example.com/",
            "commits":[{"repo":"api","commit":"abcdef123456"},{"repo":"web","commit":"1234567890ab"}],
            "accountNote":"test user", "note":"cleanup"
        })).unwrap();
        assert_eq!(s(&ok, "url"), "https://staging.example.com");
        assert_eq!(ok["commits"].as_array().unwrap().len(), 2);
        // wrong commit → stale env must be rejected
        let e = validate_deploy_payload(&conn, &task, &json!({"url":"https://staging.example.com","commits":[{"repo":"api","commit":"deadbeef"},{"repo":"web","commit":"1234567890ab"}]})).unwrap_err();
        assert!(e.contains("不一致"), "got: {}", e);
        // missing repo confirmation
        let e = validate_deploy_payload(&conn, &task, &json!({"url":"https://staging.example.com","commits":[{"repo":"api","commit":"abcdef123456"}]})).unwrap_err();
        assert!(e.contains("缺少"), "got: {}", e);
        // host not in allowedHosts
        let e = validate_deploy_payload(&conn, &task, &json!({"url":"https://prod.example.com","commits":[{"repo":"api","commit":"abcdef123456"},{"repo":"web","commit":"1234567890abcdef"}]})).unwrap_err();
        assert!(e.contains("白名单"), "got: {}", e);
        // non-http url
        let e = validate_deploy_payload(&conn, &task, &json!({"url":"staging.example.com","commits":[]})).unwrap_err();
        assert!(e.contains("http"), "got: {}", e);
    }

    #[test]
    fn deploy_chat_reply_parses_url_commits_and_account_note() {
        let conn = mem_conn_for_deploy();
        let task = seed_deploy_task(&conn);
        let txt = "已部署 https://staging.example.com/ api=abcdef123456 web=1234567890ab；测试账号：tester / 密码见群公告";
        let saved = parse_deploy_reply(&conn, &task, txt).unwrap();
        assert_eq!(s(&saved, "url"), "https://staging.example.com");
        let cs = saved["commits"].as_array().unwrap();
        assert_eq!(cs.len(), 2);
        assert!(cs.iter().any(|c| s(c, "repo") == "api" && s(c, "commit") == "abcdef123456"));
        assert!(cs.iter().any(|c| s(c, "repo") == "web" && s(c, "commit") == "1234567890ab"));
        assert!(s(&saved, "accountNote").contains("测试账号"));
        // missing URL → error, not accepted
        assert!(parse_deploy_reply(&conn, &task, "已部署 api=abcdef123456 web=1234567890ab").is_err());
        // stale commit → error
        let e = parse_deploy_reply(&conn, &task, "已部署 https://staging.example.com/ api=deadbeef web=1234567890ab").unwrap_err();
        assert!(e.contains("不一致"), "got: {}", e);
    }

    #[test]
    fn skipped_branch_stages_are_terminal_not_pending() {
        assert!(!stage_open(&json!({"status": "passed"})));
        assert!(!stage_open(&json!({"status": "skipped"})));
        assert!(stage_open(&json!({"status": "pending"})));
        assert!(stage_open(&json!({"status": "blocked"})));
        assert!(stage_open(&json!({"status": "running"})));
    }

    #[test]
    fn continue_choice_reopens_diagnosis_and_review_but_not_fix_branch() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(r#"
          CREATE TABLE task_stages (id TEXT PRIMARY KEY, task_id TEXT, seq INTEGER, stage_key TEXT, title TEXT, role TEXT, mode TEXT, status TEXT, attempt_count INTEGER DEFAULT 0, max_attempts INTEGER DEFAULT 0, feedback TEXT DEFAULT '', feedback_kind TEXT DEFAULT '', verdict TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER, branch TEXT DEFAULT '');
          CREATE TABLE tasks (id TEXT PRIMARY KEY, diagnosis_choice TEXT, outcome TEXT, diagnosis_status TEXT, error TEXT, updated_at INTEGER);
          CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT, text TEXT, meta TEXT, created_at INTEGER);
          INSERT INTO tasks(id, diagnosis_choice, outcome, diagnosis_status) VALUES('t1', '', '', 'located');
          INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,branch) VALUES
            ('s1','t1',1,'s1-builder','问题定位（只查不改）','builder','diagnose','passed',1,3,''),
            ('s2','t1',2,'s2-reviewer','结论复核（Reviewer）','reviewer','diagnose_review','passed',1,2,''),
            ('s3','t1',3,'s3-human','是否跟进修复（你）','human','fix_decision','blocked',1,0,''),
            ('s4','t1',4,'s4-builder','修复实现（Builder）','builder','fix','pending',0,0,'fix');
        "#).unwrap();
        let gate = q1(&conn, "SELECT * FROM task_stages WHERE id='s3'", &[]).unwrap();
        assert!(reopen_diagnosis_for_continue(&conn, "t1", &gate, "日志补充：连接超时，请继续定位", "located"));
        let b = q1(&conn, "SELECT * FROM task_stages WHERE id='s1'", &[]).unwrap();
        let r = q1(&conn, "SELECT * FROM task_stages WHERE id='s2'", &[]).unwrap();
        let g = q1(&conn, "SELECT * FROM task_stages WHERE id='s3'", &[]).unwrap();
        let f = q1(&conn, "SELECT * FROM task_stages WHERE id='s4'", &[]).unwrap();
        assert_eq!(s(&b, "status"), "pending");
        assert_eq!(s(&b, "feedback_kind"), "diagnose_continue");
        assert!(s(&b, "feedback").contains("连接超时"));
        assert_eq!(s(&r, "status"), "pending");
        assert_eq!(i(&r, "max_attempts"), 3, "reviewer gets a fresh round budget (2+1)");
        assert_eq!(s(&g, "status"), "pending");
        assert_eq!(s(&g, "feedback"), "");
        assert_eq!(s(&f, "status"), "pending");
        assert_eq!(s(&f, "branch"), "fix");
        let t = q1(&conn, "SELECT * FROM tasks WHERE id='t1'", &[]).unwrap();
        assert_eq!(s(&t, "diagnosis_choice"), "");
        assert_eq!(s(&t, "outcome"), "");
        let ev = q1(&conn, "SELECT * FROM events WHERE task_id='t1' ORDER BY id DESC LIMIT 1", &[]).unwrap();
        assert_eq!(s(&ev, "type"), "stage_reopened");
    }

    fn requirement_doc_fixture(ws: &str, include_beta: bool) {
        std::fs::create_dir_all(std::path::Path::new(ws).join("repos/alpha/.git")).unwrap();
        std::fs::create_dir_all(std::path::Path::new(ws).join("repos/beta/.git")).unwrap();
        let beta = if include_beta { "| beta | 不改 | 不在本次范围 |\n" } else { "" };
        let doc = format!("# 需求对齐单\n\n## 1. 目标复述\n用户原话：实现一个开关；引用原话完整表述。\n\n## 2. 交付面（逐仓库）\n| 仓库 | 改什么 | 不改什么 |\n| --- | --- | --- |\n| alpha | 实现开关 | 不改协议 |\n{beta}\n## 3. 关键行为场景\n| # | 前置状态 → 操作 | 期望结果 | 依据 |\n| --- | --- | --- | --- |\n| 1 | 首次开通 → 自动开启 | 开关变开 | 用户原话 |\n| 2 | 存量已开 → 不动 | 不自动开 | 用户原话 |\n\n## 4. 验收标准\n- AC-1 首次开通后开关变开\n- AC-2 存量不变化\n\n## 5. 默认假设\n- A-1 只改 alpha 仓库\n\n## 6. 这次不做\n- 不改其他仓库\n\n## 7. 需要你确认\n- 无\n");
        std::fs::write(std::path::Path::new(ws).join("REQUIREMENTS.md"), doc).unwrap();
    }

    #[test]
    fn requirement_doc_issues_requires_structure_ac_scenarios_and_all_workspace_repos() {
        let ws = std::env::temp_dir().join(format!("puck-req-doc-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        let w = ws.to_str().unwrap();
        assert!(!requirement_doc_issues(w).is_empty(), "missing REQUIREMENTS.md must be reported");

        requirement_doc_fixture(w, false);
        let issues = requirement_doc_issues(w);
        assert!(issues.iter().any(|x| x.contains("beta")), "missing repo must be reported: {:?}", issues);

        requirement_doc_fixture(w, true);
        let issues = requirement_doc_issues(w);
        assert!(issues.is_empty(), "valid doc must pass: {:?}", issues);

        // Remove the AC list → validation must complain.
        let p = ws.join("REQUIREMENTS.md");
        let doc = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, doc.replace("AC-1", "第一条").replace("AC-2", "第二条")).unwrap();
        assert!(requirement_doc_issues(w).iter().any(|x| x.contains("AC")), "missing AC ids must be reported");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn requirement_confirm_question_contains_the_alignment_doc_and_confirmation_hint() {
        let ws = std::env::temp_dir().join(format!("puck-req-q-{}-{}", now_ms(), std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("REQUIREMENTS.md"), "# 需求对齐单\n\n## 1. 目标复述\n用户原话：只改 alpha\n").unwrap();
        let q = requirement_confirm_question(ws.to_str().unwrap());
        assert!(q.contains("用户原话：只改 alpha"));
        assert!(q.contains("确认"));
        assert!(q.contains("修改"));
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn requirement_confirmation_requires_explicit_plain_confirmation() {
        for ok in ["确认", " 确认。 ", "确认，继续", "同意，按这个来", "可以", "没问题", "ok", "OK"] {
            assert!(is_requirement_confirmation(ok), "should confirm: {ok:?}");
        }
        for no in ["", "确认，但是第 3 条要改", "不对，关闭后再开不应该自动开", "第 2 项按默认，其余按你的建议", "确认吗？", "不确认"] {
            assert!(!is_requirement_confirmation(no), "must not confirm: {no:?}");
        }
    }

    fn mem_conn_for_requirement_gate() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("
          CREATE TABLE task_stages (id TEXT PRIMARY KEY, task_id TEXT, seq INTEGER, stage_key TEXT, title TEXT, detail TEXT, role TEXT, mode TEXT, status TEXT, attempt_count INTEGER DEFAULT 0, max_attempts INTEGER DEFAULT 0, feedback TEXT DEFAULT '', feedback_kind TEXT DEFAULT '', verdict TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER, requires TEXT DEFAULT '[]', when_cond TEXT DEFAULT '', branch TEXT DEFAULT '');
          CREATE TABLE stage_attempts (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, attempt_no INTEGER, role TEXT, run_id TEXT, status TEXT, verdict TEXT, gate_kind TEXT, gate TEXT, summary TEXT, started_at INTEGER, ended_at INTEGER);
          CREATE TABLE decision_requests (id TEXT PRIMARY KEY, task_id TEXT, stage_id TEXT, kind TEXT, question TEXT, options TEXT, resume_to TEXT, status TEXT, answer TEXT, created_at INTEGER, answered_at INTEGER);
          CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, type TEXT, text TEXT, meta TEXT, created_at INTEGER);
        ").unwrap();
        c.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,verdict,when_cond) VALUES('a1','t1',1,'s1-builder','需求对齐（Builder）','builder','align','passed',1,0,'PASS','')", []).unwrap();
        c.execute("INSERT INTO task_stages(id,task_id,seq,stage_key,title,role,mode,status,attempt_count,max_attempts,verdict,when_cond) VALUES('g1','t1',2,'s2-human','需求确认（你）','human','gate','blocked',1,0,'HUMAN','requirement_confirm')", []).unwrap();
        c.execute("INSERT INTO decision_requests(id,task_id,stage_id,kind,question,options,resume_to,status,created_at) VALUES('d1','t1','g1','requirement_gate','q','[\"确认\"]','s2-human','open',1)", []).unwrap();
        c
    }

    #[test]
    fn requirement_gate_confirmation_passes_the_gate_and_records_the_answer() {
        let conn = mem_conn_for_requirement_gate();
        resume_after_input(&conn, "t1", "确认", "answer");
        let g = q1(&conn, "SELECT * FROM task_stages WHERE id='g1'", &[]).unwrap();
        assert_eq!(s(&g, "status"), "passed");
        assert_eq!(s(&g, "verdict"), "HUMAN");
        assert!(s(&g, "summary").contains("用户确认需求对齐单"));
        let d = q1(&conn, "SELECT * FROM decision_requests WHERE id='d1'", &[]).unwrap();
        assert_eq!(s(&d, "status"), "answered");
        assert_eq!(s(&d, "answer"), "确认");
        let confirmed = q1(&conn, "SELECT * FROM events WHERE task_id='t1' AND type='requirement_confirmed'", &[]);
        assert!(confirmed.is_some(), "requirement_confirmed event must be recorded");
        let a = q1(&conn, "SELECT * FROM task_stages WHERE id='a1'", &[]).unwrap();
        assert_eq!(s(&a, "status"), "passed", "alignment builder stays passed");
    }

    #[test]
    fn requirement_gate_non_confirmation_reopens_alignment_builder_with_feedback() {
        let conn = mem_conn_for_requirement_gate();
        resume_after_input(&conn, "t1", "关闭后再开不算首次，存量不要自动开", "answer");
        let a = q1(&conn, "SELECT * FROM task_stages WHERE id='a1'", &[]).unwrap();
        let g = q1(&conn, "SELECT * FROM task_stages WHERE id='g1'", &[]).unwrap();
        assert_eq!(s(&a, "status"), "pending");
        assert_eq!(s(&a, "feedback_kind"), "alignment_fix");
        assert!(s(&a, "feedback").contains("关闭后再开不算首次"));
        assert_eq!(s(&g, "status"), "pending");
        let ev = q1(&conn, "SELECT * FROM events WHERE task_id='t1' AND type='requirement_revision_requested'", &[]);
        assert!(ev.is_some(), "revision event must be recorded");
        let confirmed = q1(&conn, "SELECT * FROM events WHERE task_id='t1' AND type='requirement_confirmed'", &[]);
        assert!(confirmed.is_none(), "a revision must not count as confirmation");
    }

}
