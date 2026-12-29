//! Diagnosis workflow helpers: the `diagnosis.md` / `diagnosis.json` contract,
//! status-aware human decisions, and the read-only boundary for the investigation stage.
//!
//! The `diagnose` workflow (`builder diagnose -> reviewer diagnose_review -> fix_decision
//! gate -> fix branch`) is the only workflow that branches on a human answer. The branch
//! semantics live in `stage_engine`; this module keeps the contract parsing/validation
//! testable without spinning up the whole engine.

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

pub const DIAGNOSIS_MD: &str = "diagnosis.md";
pub const DIAGNOSIS_JSON: &str = "diagnosis.json";

/// Canonical option labels stored in `decision_requests.options`. the workbench displays them
/// numbered; the web panel renders them as buttons. Both routes send the label back as
/// the answer text, so the stage engine can branch deterministically.
pub const OPT_FIX: &str = "需要跟进修复";
pub const OPT_FIX_SUSPECTED: &str = "按疑似根因尝试修复";
pub const OPT_NO_FIX: &str = "无需跟进，验收结束";
pub const OPT_NO_FIX_SUSPECTED: &str = "暂不跟进，结案";
pub const OPT_NO_FIX_NOT_LOCATED: &str = "带未定位结论结束";
pub const OPT_CONTINUE: &str = "补充信息，继续定位";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixChoice {
    Fix,
    NoFix,
    Continue,
    Unknown,
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "located" => "已定位",
        "suspected" => "疑似根因",
        "not_located" => "未定位",
        "need_info" => "需要补充信息",
        _ => "状态未知",
    }
}

pub fn confidence_label(confidence: &str) -> &'static str {
    match confidence {
        "high" => "高",
        "medium" => "中",
        "low" => "低",
        _ => "未说明",
    }
}

/// Task-level outcome recorded when the user closes the task without following up.
/// Kept distinct so lists/analytics can tell "已定位·无需修复" from "已修复".
pub fn outcome_for_no_fix(status: &str) -> &'static str {
    match status {
        "located" => "located_no_fix",
        "suspected" => "suspected_no_fix",
        "need_info" => "not_located_no_fix",
        _ => "not_located_no_fix",
    }
}

/// Options offered at the `是否跟进修复` gate, keyed by the diagnosis status. The order is
/// the numbering shown to the user: fix-ish first (when allowed), no-fix-ish second,
/// continue last. `not_located` / `need_info` never offer "修复".
pub fn options_for_status(status: &str) -> Vec<&'static str> {
    match status {
        "located" => vec![OPT_FIX, OPT_NO_FIX, OPT_CONTINUE],
        "suspected" => vec![OPT_FIX_SUSPECTED, OPT_NO_FIX_SUSPECTED, OPT_CONTINUE],
        "not_located" => vec![OPT_NO_FIX_NOT_LOCATED, OPT_CONTINUE],
        "need_info" => vec![OPT_CONTINUE],
        _ => vec![OPT_FIX, OPT_NO_FIX, OPT_CONTINUE],
    }
}

pub fn choice_for_option(option: &str) -> FixChoice {
    match option.trim() {
        OPT_FIX | OPT_FIX_SUSPECTED => FixChoice::Fix,
        OPT_NO_FIX | OPT_NO_FIX_SUSPECTED | OPT_NO_FIX_NOT_LOCATED => FixChoice::NoFix,
        OPT_CONTINUE => FixChoice::Continue,
        _ => FixChoice::Unknown,
    }
}

fn arabic_or_cn_number(text: &str) -> Option<usize> {
    let t = text.trim();
    if t.is_empty() { return None; }
    // "1" / "1." / "选1" / "第1个" / "①"
    let circled = ["①", "②", "③", "④", "⑤"];
    if let Some(i) = circled.iter().position(|c| t.contains(c)) { return Some(i + 1); }
    let digits: String = t.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() == 1 && t.chars().count() <= 6 {
        if let Ok(n) = digits.parse::<usize>() { if n > 0 { return Some(n); } }
    }
    match t.trim_matches(|c: char| c.is_whitespace() || "。.!！".contains(c)) {
        "一" | "第一个" | "第一个选项" => Some(1),
        "二" | "第二个" | "第二个选项" => Some(2),
        "三" | "第三个" | "第三个选项" => Some(3),
        _ => None,
    }
}

/// Parse a human answer to the fix-decision gate. Numeric replies map to the exact
/// `options` order; free text is normalised with conservative synonym rules. Anything
/// ambiguous returns `Unknown` so the engine re-asks instead of guessing into a fix.
pub fn parse_choice(text: &str, options: &[String]) -> FixChoice {
    let raw = text.trim();
    if raw.is_empty() { return FixChoice::Unknown; }
    let flat: String = raw.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();

    // 1) Exact canonical option (buttons in the panel post the option text verbatim).
    for opt in options {
        let oflat: String = opt.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        if !oflat.is_empty() && flat == oflat {
            let c = choice_for_option(opt);
            if c != FixChoice::Unknown { return c; }
        }
    }
    // 2) Numbered reply (the workbench accepts numbered answers).
    if let Some(n) = arabic_or_cn_number(raw) {
        if n >= 1 && n <= options.len() {
            let c = choice_for_option(&options[n - 1]);
            if c != FixChoice::Unknown { return c; }
        }
    }

    let q = raw.ends_with('?') || raw.ends_with('？');
    let has = |keys: &[&str]| keys.iter().any(|k| flat.contains(k));

    // 3) "Keep investigating" wins over a passing "先不修" (e.g. 先不修，继续查).
    if has(&["继续定位", "继续查", "继续排查", "继续找", "继续分析", "补充信息", "补充一下", "再查", "再排查", "再定位", "重新定位", "重开定位", "继续看看", "继续看下", "继续研究", "不对", "不是这个原因", "信息不够", "再确认"]) {
        return FixChoice::Continue;
    }
    // A direct question at this gate is not a decision.
    if q && !has(&["无需跟进", "不用跟进", "不跟进", "不修", "需要跟进修复", "需要修复", "要修", "修复吧", "结案", "验收结束"]) {
        return FixChoice::Unknown;
    }
    // 4) Close / no follow-up.
    if has(&["无需跟进", "不用跟进", "不跟进", "不用修", "不需要修", "不需要修复", "不修了", "不修", "暂不修", "暂不跟进", "先不修", "先不用", "先不处理", "不用了", "不需要了", "先这样", "结案", "验收结束", "不用处理", "不处理"]) {
        return FixChoice::NoFix;
    }
    // 5) Follow-up repair.
    if has(&["需要跟进修复", "需要修复", "要修", "要跟进", "跟进修复", "修吧", "修复吧", "安排修复", "开始修复", "按疑似", "尝试修复", "可以修", "修一下", "帮忙修", "跟进修复", "需要跟进", "同意修复"]) {
        return FixChoice::Fix;
    }
    if flat == "修复" || flat == "修" { return FixChoice::Fix; }
    if flat == "继续" { return FixChoice::Continue; }

    // 6) Long free text without a clear dismissal is usually extra evidence for the
    // investigation, not a consent to modify code. Short / ambiguous replies re-ask.
    if raw.chars().count() >= 12 {
        return FixChoice::Continue;
    }
    FixChoice::Unknown
}

fn trunc(s: &str, n: usize) -> String { s.chars().take(n).collect() }

/// Human-facing conclusion + numbered options for the fix-decision gate. Kept compact so
/// the summary stays readable; the full report is attached separately.
pub fn gate_question(diag: &Value, status: &str, options: &[&str]) -> String {
    let summary = diag.get("summary").and_then(|v| v.as_str()).unwrap_or("").trim();
    let root_cause = diag.get("rootCause").and_then(|v| v.as_str()).unwrap_or("").trim();
    let confidence = diag.get("confidence").and_then(|v| v.as_str()).unwrap_or("");
    let impact = diag.get("impact").and_then(|v| v.as_str()).unwrap_or("").trim();
    let category = diag.get("category").and_then(|v| v.as_str()).unwrap_or("");
    let fix_proposal = diag.get("fix").and_then(|v| v.get("proposal")).and_then(|v| v.as_str()).unwrap_or("").trim();
    let evidence_n = diag.get("evidence").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);

    let mut parts: Vec<String> = vec![];
    parts.push(format!("【定位结论】（{} · 置信度{}）", status_label(status), confidence_label(confidence)));
    if !summary.is_empty() { parts.push(format!("结论：{}", trunc(summary, 180))); }
    if !root_cause.is_empty() && root_cause != summary && status != "not_located" && status != "need_info" {
        parts.push(format!("根因：{}", trunc(root_cause, 260)));
    }
    if !impact.is_empty() { parts.push(format!("影响：{}", trunc(impact, 160))); }
    if !category.is_empty() && category != "unknown" {
        let cl = match category {
            "code_defect" => "代码缺陷", "config" => "配置", "data" => "数据", "environment" => "环境",
            "usage" => "使用方式", "external" => "外部依赖", _ => "未分类",
        };
        parts.push(format!("类别：{}", cl));
    }
    if evidence_n > 0 { parts.push(format!("证据：{} 条（详见报告）", evidence_n)); }
    if status == "located" || status == "suspected" {
        if !fix_proposal.is_empty() { parts.push(format!("建议修复：{}", trunc(fix_proposal, 220))); }
    }
    parts.push("定位阶段只查不改，未修改任何代码/配置；完整报告见 `diagnosis.md` 附件。".to_string());
    if status == "not_located" {
        parts.push("未定位：暂未找到可验证的根因，可以选择继续定位，或带未定位结论结束。".to_string());
    } else if status == "need_info" {
        parts.push("需要补充信息：请直接回复缺少的关键信息，我会继续定位。".to_string());
    }
    let option_lines = options.iter().enumerate().map(|(i, o)| format!("{}. {}", i + 1, o)).collect::<Vec<_>>().join("\n");
    parts.push(format!("请选择下一步（回复编号或原词）：\n{}", option_lines));
    parts.join("\n\n")
}

/// Validate the diagnosis stage deliverables. Returns the parsed JSON on success.
/// The contract is intentionally tolerant on optional fields while enforcing the facts the
/// gate depends on: a recognised status, a non-empty summary, honest confidence, and for
/// located/suspected a root cause plus at least one concrete evidence ref.
pub fn validate_workspace(workspace: &str) -> Result<Value, Vec<String>> {
    let mut errors: Vec<String> = vec![];
    let md_path = Path::new(workspace).join(DIAGNOSIS_MD);
    match std::fs::read_to_string(&md_path) {
        Ok(md) => {
            if md.trim().chars().count() < 20 {
                errors.push("diagnosis.md 为空或过短：需要写完整的人读定位报告（不能只有占位符）".into());
            }
        }
        Err(_) => errors.push("缺少工作区根目录 diagnosis.md（人读定位报告）".into()),
    }
    let json_path = Path::new(workspace).join(DIAGNOSIS_JSON);
    let raw = match std::fs::read_to_string(&json_path) {
        Ok(r) => r,
        Err(_) => {
            errors.push("缺少工作区根目录 diagnosis.json（机读定位结论）".into());
            return Err(errors);
        }
    };
    let diag: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            errors.push(format!("diagnosis.json 不是合法 JSON：{}", trunc(&e.to_string(), 160)));
            return Err(errors);
        }
    };
    let Some(obj) = diag.as_object() else {
        errors.push("diagnosis.json 必须是 JSON 对象".into());
        return Err(errors);
    };
    let status = obj.get("status").and_then(|v| v.as_str()).unwrap_or("").trim();
    let valid_status = ["located", "suspected", "not_located", "need_info"];
    if !valid_status.contains(&status) {
        errors.push(format!("diagnosis.json.status 必须是 located / suspected / not_located / need_info 之一（当前：{}）", if status.is_empty() { "空" } else { status }));
    }
    let summary = obj.get("summary").and_then(|v| v.as_str()).unwrap_or("").trim();
    if summary.is_empty() { errors.push("diagnosis.json.summary 不能为空（一句话结论）".into()); }
    let confidence = obj.get("confidence").and_then(|v| v.as_str()).unwrap_or("").trim();
    if !["high", "medium", "low"].contains(&confidence) {
        errors.push("diagnosis.json.confidence 必须是 high / medium / low".into());
    }
    let root_cause = obj.get("rootCause").and_then(|v| v.as_str()).unwrap_or("").trim();
    if matches!(status, "located" | "suspected") && root_cause.is_empty() {
        errors.push(format!("status={} 时 rootCause 不能为空（疑似也要写出疑似根因）", status));
    }
    let evidence = obj.get("evidence").and_then(|v| v.as_array());
    if matches!(status, "located" | "suspected") {
        match evidence {
            Some(a) if !a.is_empty() => {}
            _ => errors.push(format!("status={} 时 evidence 至少要有 1 条具体证据（文件:行 / 日志查询 / 复现结果）", status)),
        }
    }
    if let Some(arr) = evidence {
        for (i, ev) in arr.iter().enumerate() {
            let (refs, kind) = match ev {
                Value::String(s) => (s.trim().to_string(), "".to_string()),
                Value::Object(o) => (
                    o.get("ref").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
                    o.get("kind").and_then(|v| v.as_str()).unwrap_or("").trim().to_string(),
                ),
                _ => (String::new(), String::new()),
            };
            if refs.is_empty() {
                errors.push(format!("evidence[{}] 缺少具体 ref（文件:行 / 查询 / 复现命令）", i));
                continue;
            }
            if kind.is_empty() && ev.is_object() {
                errors.push(format!("evidence[{}] 缺少 kind（code/log/metric/repro/doc/other）", i));
            }
            // Evidence files must be real, non-empty files under workspace/diagnosis/**.
            if refs.starts_with("diagnosis/") {
                let token = refs.split_whitespace().next().unwrap_or(&refs).trim_end_matches(|c: char| ",;，；。".contains(c));
                let file_candidate = strip_line_suffix(token);
                let found = [token.to_string(), file_candidate]
                    .into_iter()
                    .any(|p| {
                        let full = Path::new(workspace).join(&p);
                        full.is_file() && std::fs::metadata(&full).map(|m| m.len() > 0).unwrap_or(false)
                    });
                if !found {
                    errors.push(format!("evidence[{}] 引用的证据文件不存在或为空：{}", i, refs));
                }
            }
        }
    }
    if errors.is_empty() { Ok(diag) } else { Err(errors) }
}

fn strip_line_suffix(token: &str) -> String {
    // "diagnosis/evidence/a.log:12" / "...:12-20" -> path without the line suffix.
    if let Some(idx) = token.rfind(':') {
        let tail = &token[idx + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return token[..idx].to_string();
        }
    }
    token.to_string()
}

/// Read the machine-readable conclusion for the gate (no validation; the stage already
/// validated before it passed). Returns the raw JSON object or an error string.
pub fn load_report(workspace: &str) -> Result<Value, String> {
    let raw = std::fs::read_to_string(Path::new(workspace).join(DIAGNOSIS_JSON))
        .map_err(|e| format!("读取 diagnosis.json 失败：{}", e))?;
    serde_json::from_str::<Value>(&raw).map_err(|e| format!("解析 diagnosis.json 失败：{}", e))
}

/// Excerpt for the fix Builder / tester prompts. Reads the human report first, falling
/// back to a JSON summary if needed.
pub fn diagnosis_excerpt(workspace: &str) -> String {
    let md = std::fs::read_to_string(Path::new(workspace).join(DIAGNOSIS_MD)).unwrap_or_default();
    let text = if md.trim().is_empty() {
        match load_report(workspace) {
            Ok(d) => {
                let status = d.get("status").and_then(|v| v.as_str()).unwrap_or("");
                let summary = d.get("summary").and_then(|v| v.as_str()).unwrap_or("");
                let root = d.get("rootCause").and_then(|v| v.as_str()).unwrap_or("");
                let proposal = d.get("fix").and_then(|v| v.get("proposal")).and_then(|v| v.as_str()).unwrap_or("");
                format!("status: {}\nsummary: {}\nrootCause: {}\nfix: {}", status, summary, root, proposal)
            }
            Err(_) => String::new(),
        }
    } else { md };
    let out: String = text.chars().take(7000).collect();
    if text.chars().count() > 7000 { format!("{}\n…（报告过长已截断，完整见工作区 diagnosis.md）", out) } else { out }
}

/// Run one read-only git command inside a repo. Missing git/repo returns an empty string;
/// the snapshot still records the repo directory presence so changes cannot silently pass.
fn git_out(dir: &Path, args: &[&str]) -> String {
    Command::new("git")
        .arg("-C").arg(dir)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Bytecode / test / build caches are not source changes. The read-only guard still
/// rejects any tracked modification or new source/config/script file, but a diagnostic
/// `python3 repro.py` (which writes `__pycache__` unless -B is used) should not cost a
/// whole retry. Filter only these well-known cache paths from the porcelain status.
fn is_cache_path(path: &str) -> bool {
    let p = path.trim().trim_matches('"');
    p.split('/').any(|seg| matches!(seg, "__pycache__" | ".pytest_cache" | ".mypy_cache" | ".ruff_cache" | ".cache" | ".DS_Store" | "node_modules"))
        || p.ends_with(".pyc") || p.ends_with(".pyo")
}

fn filter_cache_status(status: String) -> String {
    status.lines().filter(|line| {
        // Porcelain v1: two status columns + space + path; renames use "old -> new".
        let body = if line.len() > 3 { &line[3..] } else { line };
        let paths: Vec<&str> = body.split(" -> ").collect();
        !paths.iter().any(|p| is_cache_path(p))
    }).collect::<Vec<_>>().join("\n")
}

/// Snapshot every checked-out repository under `<workspace>/repos/*`: HEAD, full status
/// (including staged/untracked), refs (branches/tags). Used before and after the diagnosis
/// Builder / Reviewer runs; any difference fails the attempt (do not silently reset).
pub fn repos_state(workspace: &str) -> Value {
    let mut map = serde_json::Map::new();
    let repos_dir = Path::new(workspace).join("repos");
    let mut entries: Vec<_> = std::fs::read_dir(&repos_dir).map(|rd| rd.flatten().collect()).unwrap_or_default();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if !p.is_dir() || !p.join(".git").exists() { continue; }
        let name = e.file_name().to_string_lossy().to_string();
        let head = git_out(&p, &["rev-parse", "HEAD"]);
        let status = filter_cache_status(git_out(&p, &["status", "--porcelain=v1", "-uall"]));
        let refs = git_out(&p, &["for-each-ref", "--format=%(refname) %(objectname)"]);
        let diff = git_out(&p, &["diff", "--stat"]);
        map.insert(name, json!({"head": head, "status": status, "refs": refs, "diff": diff}));
    }
    Value::Object(map)
}

/// Names of repositories whose snapshot differs between `before` and `after`.
pub fn repos_changed(before: &Value, after: &Value) -> Vec<String> {
    let mut changed: Vec<String> = vec![];
    let (Some(b), Some(a)) = (before.as_object(), after.as_object()) else {
        return if before == after { vec![] } else { vec!["<repos>".into()] };
    };
    for (name, bv) in b {
        if a.get(name) != Some(bv) { changed.push(name.clone()); }
    }
    for name in a.keys() {
        if !b.contains_key(name) { changed.push(name.clone()); }
    }
    changed.sort();
    changed.dedup();
    changed
}

pub fn read_only_violation(before: &Value, after: &Value) -> Option<String> {
    let changed = repos_changed(before, after);
    if changed.is_empty() { None } else {
        Some(format!("检测到 repos 发生改动：{}（定位阶段只读，不得修改代码/提交/建分支；请把临时复现文件放进 diagnosis/scratch/ 并在下次重试前恢复仓库原状）", changed.join("、")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts_for(status: &str) -> Vec<String> { options_for_status(status).into_iter().map(|s| s.to_string()).collect() }

    #[test]
    fn gate_options_depend_on_diagnosis_status() {
        assert_eq!(options_for_status("located"), vec![OPT_FIX, OPT_NO_FIX, OPT_CONTINUE]);
        assert_eq!(options_for_status("suspected"), vec![OPT_FIX_SUSPECTED, OPT_NO_FIX_SUSPECTED, OPT_CONTINUE]);
        assert_eq!(options_for_status("not_located"), vec![OPT_NO_FIX_NOT_LOCATED, OPT_CONTINUE]);
        assert_eq!(options_for_status("need_info"), vec![OPT_CONTINUE]);
        assert!(!options_for_status("not_located").iter().any(|o| o.contains("修复")));
    }

    #[test]
    fn parse_choice_accepts_numbers_and_natural_language() {
        let located = opts_for("located");
        assert_eq!(parse_choice("1", &located), FixChoice::Fix);
        assert_eq!(parse_choice("2", &located), FixChoice::NoFix);
        assert_eq!(parse_choice("3", &located), FixChoice::Continue);
        assert_eq!(parse_choice("需要跟进修复", &located), FixChoice::Fix);
        assert_eq!(parse_choice("先不用修了，直接结案", &located), FixChoice::NoFix);
        assert_eq!(parse_choice("不用修，继续查一下", &located), FixChoice::Continue);
        assert_eq!(parse_choice("再排查一下，信息不够", &located), FixChoice::Continue);
        assert_eq!(parse_choice("嗯？", &located), FixChoice::Unknown);
        assert_eq!(parse_choice("好的", &located), FixChoice::Unknown);
        let suspected = opts_for("suspected");
        assert_eq!(parse_choice("1", &suspected), FixChoice::Fix);
        assert_eq!(parse_choice("按疑似根因尝试修复", &suspected), FixChoice::Fix);
        let not_located = opts_for("not_located");
        assert_eq!(parse_choice("1", &not_located), FixChoice::NoFix);
        assert_eq!(parse_choice("2", &not_located), FixChoice::Continue);
        assert_eq!(parse_choice("需要跟进修复", &not_located), FixChoice::Fix);
    }

    #[test]
    fn validate_workspace_requires_status_summary_and_evidence() {
        let dir = std::env::temp_dir().join(format!("puck-diag-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("diagnosis/evidence")).unwrap();
        std::fs::write(dir.join("diagnosis.md"), "# 定位报告\n\n## 结论\n这里是一份足够长的定位报告正文，用于测试校验。\n").unwrap();
        let base = json!({
            "version": 1, "status": "located", "summary": "根因是 X", "rootCause": "X 未初始化",
            "confidence": "high", "category": "code_defect", "impact": "影响 Y",
            "evidence": [{"kind": "code", "ref": "repos/a/a.go:12", "note": "该处未初始化"}],
            "excluded": [], "repro": {"possible": true, "steps": ["run"]},
            "fix": {"needed": true, "proposal": "初始化 X", "scope": [], "risks": [], "regression": []},
            "openQuestions": []
        });
        std::fs::write(dir.join("diagnosis.json"), base.to_string()).unwrap();
        assert!(validate_workspace(dir.to_str().unwrap()).is_ok());
        // Missing evidence for located must fail.
        let mut bad = base.clone();
        bad["evidence"] = json!([]);
        std::fs::write(dir.join("diagnosis.json"), bad.to_string()).unwrap();
        assert!(validate_workspace(dir.to_str().unwrap()).is_err());
        // Evidence file refs must exist and be non-empty.
        let mut bad_file = base.clone();
        bad_file["evidence"] = json!([{"kind": "log", "ref": "diagnosis/evidence/missing.log"}]);
        std::fs::write(dir.join("diagnosis.json"), bad_file.to_string()).unwrap();
        assert!(validate_workspace(dir.to_str().unwrap()).is_err());
        std::fs::write(dir.join("diagnosis/evidence/missing.log"), "real log\n").unwrap();
        std::fs::write(dir.join("diagnosis.json"), bad_file.to_string()).unwrap();
        assert!(validate_workspace(dir.to_str().unwrap()).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repos_snapshot_detects_worktree_changes_and_read_only_violation() {
        let dir = std::env::temp_dir().join(format!("puck-diag-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repos/demo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| { let _ = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap(); };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "init"]);
        let before = repos_state(dir.to_str().unwrap());
        assert!(read_only_violation(&before, &repos_state(dir.to_str().unwrap())).is_none());
        // Bytecode/test caches from read-only repro commands don't count as repo changes.
        std::fs::create_dir_all(repo.join("__pycache__")).unwrap();
        std::fs::write(repo.join("__pycache__/a.pyc"), "cache").unwrap();
        assert!(read_only_violation(&before, &repos_state(dir.to_str().unwrap())).is_none());
        // But a new source file in the repo is a real change and still fails the guard.
        std::fs::write(repo.join("new_source.py"), "print('changed')\n").unwrap();
        assert!(read_only_violation(&before, &repos_state(dir.to_str().unwrap())).is_some());
        let _ = std::fs::remove_file(repo.join("new_source.py"));
        std::fs::write(repo.join("a.txt"), "two\n").unwrap();
        let after = repos_state(dir.to_str().unwrap());
        assert!(read_only_violation(&before, &after).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
