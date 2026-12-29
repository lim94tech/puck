//! AI task titles: creation-time summarisation + progress/iteration-driven refinement.
//!
//! - Workbench new tasks: `generate_task_title` asks the Main Agent model for a title.
//! - While a task runs: after each stage passes (and before legacy delivery), the title is
//!   re-evaluated against recent user inputs / summaries / deliverables. The AI may keep the
//!   current title when it is still accurate; only meaningful changes are applied.
//!
//! Raw prompt excerpts are rejected (`title_matches_raw`) and the deterministic
//! `title_from_prompt` heuristic remains the fallback when the model is unavailable.

use crate::db::*;
use crate::state::AppState;
use serde_json::{json, Value};

/// Hard cap for AI titles. The prompt asks for a crisp ≤40-char phrase, while 56 leaves room
/// for real identifiers (e.g. `CR demo-repo 的 feature/sample-work 分支`) intact.
pub const AI_TITLE_MAX: usize = 56;

#[derive(Debug, Clone)]
pub struct TitleDecision {
    pub title: String,
    pub changed: bool,
    pub reason: String,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn chars_len(s: &str) -> usize { s.chars().count() }

fn trunc(s: &str, max: usize) -> String {
    let t = s.trim();
    if chars_len(t) <= max { return t.to_string(); }
    let mut out: String = t.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes { h ^= *b as u64; h = h.wrapping_mul(0x100000001b3); }
    h
}

/// Normalise for "is this just the user's raw words?" checks (ignore spaces / punctuation / case).
pub fn norm_for_compare(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// True when a candidate title is essentially a verbatim excerpt of the user's prompt.
pub fn title_matches_raw(title: &str, prompt: &str) -> bool {
    let nt = norm_for_compare(title);
    let np = norm_for_compare(prompt);
    if nt.is_empty() || np.is_empty() { return false; }
    if nt == np { return true; }
    let first_line = prompt.lines().map(|x| x.trim()).find(|x| !x.is_empty()).unwrap_or(prompt);
    if nt == norm_for_compare(first_line) { return true; }
    // Strip common leading politeness/fillers before comparing (normalized form has no
    // punctuation/spaces): "给我完整整理一下…" vs "完整整理一下…".
    fn drop_fillers(mut x: &str) -> &str {
        const FILLERS: [&str; 18] = [
            "请", "麻烦", "帮忙", "帮我", "给我", "你帮我", "能否", "可以", "我想让你", "我想要", "我想",
            "创建一个", "做一份", "做一下", "来一份", "来一个", "写一份", "写一个",
        ];
        loop {
            let before = x;
            for f in FILLERS { if let Some(rest) = x.strip_prefix(f) { x = rest; } }
            if x == before { return x; }
        }
    }
    let ntp = drop_fillers(&nt);
    let npp = drop_fillers(&np);
    if !ntp.is_empty() && ntp == npp { return true; }
    if npp.starts_with(ntp) && chars_len(ntp) * 4 >= chars_len(npp) * 3 { return true; }
    // A long contiguous chunk copied from the prompt (even if not a prefix).
    if chars_len(&ntp) >= 12 && np.contains(&ntp) && chars_len(&ntp) * 3 >= chars_len(&np) { return true; }
    // A long prefix of one first-level clause is a raw excerpt: the raw first clause is
    // rejected, while a genuinely rephrased title is accepted.
    for clause in prompt.split(|c: char| matches!(c, '，' | ',' | '。' | '；' | ';' | '！' | '!' | '？' | '?' | '\n')) {
        let norm_clause = norm_for_compare(clause);
        let nc = drop_fillers(&norm_clause);
        if nc.is_empty() { continue; }
        let ntc = drop_fillers(&nt);
        if ntc == nc { return true; }
        if nc.starts_with(ntc) && chars_len(ntc) * 4 >= chars_len(nc) * 3 { return true; }
    }
    false
}

/// Clean an AI-produced title: unwrap Markdown / quotes / labels / trailing punctuation and cap
/// its length. Returns None for unusable output (empty, URL-only, too short after cleaning).
pub fn clean_title(raw: &str) -> Option<String> {
    let mut t = raw.trim().to_string();
    if t.is_empty() { return None; }
    // ```json ... ``` fence (models sometimes wrap the JSON instead of returning it raw).
    if let Ok(re) = regex::Regex::new(r"(?s)^```[a-zA-Z0-9_-]*\s*(.*?)\s*```$") {
        if let Some(c) = re.captures(&t) { t = c.get(1).map(|m| m.as_str().trim().to_string()).unwrap_or(t); }
    }
    let trim_wrap = |mut x: String| -> String {
        loop {
            let before = x.clone();
            x = x.trim().to_string();
            x = x.trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』' | '`' | '*' | '_' | '#' | ' ' | '。' | '.' | '；' | ';' | '！' | '!' | '，' | ',')).to_string();
            if x == before { return x; }
        }
    };
    t = trim_wrap(t);
    if let Ok(re) = regex::Regex::new(r"(?i)^(?:任务标题|任务名称|标题|title)\s*[:：]\s*") {
        t = re.replace(&t, "").trim().to_string();
    }
    // [label](url) → label (never keep links in a title).
    if let Ok(re) = regex::Regex::new(r"!?\[([^\]]+)\]\([^)]*\)") { t = re.replace_all(&t, "$1").to_string(); }
    t = trim_wrap(t);
    t = t.replace("**", "").replace("__", "").replace('`', "");
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut t = t.trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』' | '*' | '_' | '#' | ' ')).trim().to_string();
    if let Ok(re) = regex::Regex::new(r"^(?:[-*•]|\d+[.)、])\s+") { t = re.replace(&t, "").to_string(); }
    t = t.trim_end_matches(|c: char| matches!(c, '。' | '.' | '；' | ';' | '！' | '!')).trim().to_string();
    if t.is_empty() || chars_len(&t) < 2 { return None; }
    if regex::Regex::new(r"^https?://\S+$").unwrap().is_match(&t) { return None; }
    let t = crate::routing::space_cjk_ascii(t.trim());
    Some(crate::routing::truncate_title_smart(&t, AI_TITLE_MAX))
}

/// Parse the model's JSON response. Tolerates code fences / surrounding prose.
pub fn parse_title_response(raw: &str) -> Result<TitleDecision, String> {
    let t = raw.trim();
    let start = t.find('{').ok_or_else(|| format!("标题输出不是 JSON：{}", trunc(t, 120)))?;
    let end = t.rfind('}').ok_or_else(|| format!("标题输出不是 JSON：{}", trunc(t, 120)))?;
    if end <= start { return Err("标题输出 JSON 为空".into()); }
    let v: Value = serde_json::from_str(&t[start..=end]).map_err(|e| format!("标题 JSON 解析失败：{}", e))?;
    let title_raw = v.get("title").and_then(|x| x.as_str()).unwrap_or("").trim();
    if title_raw.is_empty() { return Err("标题 JSON 缺少 title".into()); }
    let title = clean_title(title_raw).ok_or_else(|| "标题内容不可用".to_string())?;
    let changed = v.get("changed").and_then(|x| x.as_bool()).unwrap_or(true);
    let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("").trim();
    Ok(TitleDecision { title, changed, reason: trunc(reason, 200) })
}

/// Build the model prompt for a new task's title.
pub fn build_create_title_prompt(prompt: &str, hint: Option<&str>) -> String {
    let hint = hint.map(|x| x.trim()).filter(|x| !x.is_empty()).unwrap_or("");
    format!(r#"你是 Puck 的任务标题编辑。请把用户的原始任务委托提炼成一条简洁、具体、易检索的中文任务标题（用于任务列表与详情页）。

写作要求：
- 不超过 40 字符（建议 12–24 个汉字），单行；不加引号、不加 Markdown、不加句号或链接；不要「任务标题：」前缀。
- 提炼【对象/主题 + 动作或目标 + 交付形态或关键限定】，让人一眼看出任务在做什么、交付什么。
- 保留项目名、模块名、技术术语、分支名等专有标识（如 ACME、JWT、pilot、feature_xxx）原样。
- 不要在标题里加入任务编号（如 PUCK-19、PUCK-3、T-2001）；中英文/数字相邻处保留正常空格。
- 不要照抄用户原话、口头语、礼貌用语或整段需求；不要编造未出现的信息。
- 若「标题倾向」存在，将其作为参考融合提炼，不要原样复制。
- 只输出一个 JSON 对象：{{"title":"...","reason":"一句话说明"}}

示例（仅示意风格）：
「帮我做一份 Q4 客户成功复盘 PPT，重点突出续约与流失分析」→「Q4 客户成功复盘 PPT（续约与流失分析）」
「CR一下 demo-repo 的 feature/sample-work 这个分支」→「CR demo-repo 的 feature/sample-work 分支」
「给我完整整理一下 ACME 的鉴权方案文档，放到某目录下，参考资料有…」→「ACME 鉴权方案评审稿整理」

【用户委托】
{}

【标题倾向（可选）】
{}"#, trunc(prompt, 2200), if hint.is_empty() { "（无）" } else { hint })
}

/// Ask the Main Agent's configured model for a new-task title (no routing side effects).
pub async fn generate_task_title(state: &AppState, gid: &str, prompt: &str, hint: Option<&str>) -> Result<String, String> {
    let p = build_create_title_prompt(prompt, hint);
    let raw = ask_main_model(state, gid, p, "title").await?;
    let d = parse_title_response(&raw)?;
    if title_matches_raw(&d.title, prompt) {
        return Err(format!("AI 标题仍是用户原话：{}", d.title));
    }
    Ok(d.title)
}

async fn ask_main_model(state: &AppState, gid: &str, prompt: String, prefix: &str) -> Result<String, String> {
    let (executor, model, reasoning) = {
        let conn = state.db.lock().unwrap();
        let rc = crate::resources::get_role_config(&conn, gid, crate::prompts::MAIN_ROLE);
        let ex = { let e = s(&rc, "executor"); if e.is_empty() { "dsh-acp".into() } else { e } };
        let model = rc.get("model").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        let reasoning = rc.get("reasoning").and_then(|v| v.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        (ex, model, reasoning)
    };
    let cwd = state.cfg.data_dir.join("main-agent");
    let _ = std::fs::create_dir_all(&cwd);
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let req = crate::runtime::ExecRequest {
        run_id: new_id(prefix), task_code: "TITLE".into(), role: crate::prompts::MAIN_ROLE.into(),
        executor: executor.clone(), cwd: cwd.to_string_lossy().to_string(), prompt,
        session_id: None, model, reasoning, mcp_servers: vec![],
        dsh_agents_home: "".into(), dsh_bin: state.cfg.dsh_bin.clone(), dsh_args: state.cfg.dsh_args.clone(),
        pi_session_dir: state.cfg.data_dir.join("pi-sessions").to_string_lossy().to_string(), timeout_ms: 35_000,
    };
    let resp = crate::runtime::execute(&req, &state.cfg.runtime_url, None, cancel_rx).await
        .map_err(|e| format!("{}: {}", executor, trunc(&e, 160)))?;
    Ok(resp.result.text.trim().to_string())
}

fn wf_label(id: &str) -> &'static str {
    match id {
        "answer" => "快速问答 / 调研",
        "review" => "评审 / 巡检",
        "doc" => "文档 / 方案 / 操作",
        "dev" => "开发",
        "ops_write" => "运维操作",
        "standard" => "标准交付",
        _ => "任务",
    }
}

/// Build the progress-driven refinement prompt. `ctx` is the human-readable context block.
pub fn build_refine_title_prompt(ctx: &str) -> String {
    format!(r#"你是 Puck 的任务标题编辑。任务正在执行或迭代，请根据【当前标题】【原始委托】【最近用户反馈】【当前进展】判断是否需要更新任务标题，让它准确反映任务当前的目标、对象与交付重点。

判定规则：
1. 只有任务目标、范围、交付物或关键限定发生实质变化时才改；只是同义改写、措辞润色，或当前标题已经准确 → changed=false，title 原样返回当前标题。
2. 如果当前标题只是用户原话的截取、过于口语/笼统，而进展或用户反馈已经明确了对象、主题、交付形态或关键限定 → 应提炼为更具体的标题（changed=true）。
3. 新标题要求：不超过 40 字符（建议 12–24 个汉字），单行，不带引号、Markdown、句号、链接或「任务：」前缀；保留 ACME、JWT、pilot、分支名等专有标识；不要编造未出现的信息；不能照抄用户原话/原始委托。
   - 不要在标题里加入任务编号（如 PUCK-19、PUCK-3、T-2001）；中英文/数字相邻处保留正常空格。
4. 若用户新反馈只是小幅格式、措辞或局部修补，原题仍准确 → 不改。
5. 当前标题若已经清晰准确，优先保持稳定，避免每次迭代都换说法。
只输出一个 JSON 对象：{{"title":"...","changed":true|false,"reason":"一句话说明"}}

{}
"#, ctx)
}

struct TitleSnapshot {
    task: Value,
    gid: String,
    prompt: String,
    title: String,
    title_sig: String,
    sig: String,
    inputs: Vec<Value>,
    artifacts: Vec<Value>,
    stage_line: String,
    workflow: String,
    latest_run: Option<Value>,
}

fn build_refine_context(snap: &TitleSnapshot) -> String {
    let mut p = String::new();
    p.push_str(&format!("【当前标题】{}\n", snap.title));
    p.push_str(&format!("【原始委托】{}\n", trunc(&snap.prompt, 1800)));
    p.push_str("【最近用户反馈 / 补充】（从旧到新）\n");
    if snap.inputs.is_empty() {
        p.push_str("- （暂无用户补充；任务按原始委托推进）\n");
    } else {
        for i in &snap.inputs {
            let kind = match s(i, "kind").as_str() {
                "signoff_fix" => "退回修改",
                "steer" => "插话补充",
                "answer" => "回答提问",
                "retry" => "重试",
                _ => "补充",
            };
            p.push_str(&format!("- [{}] {}\n", kind, trunc(&s(i, "text"), 320)));
        }
    }
    p.push_str(&format!("【当前工作流 / 阶段】{} / {}\n", wf_label(&snap.workflow), snap.stage_line));
    if snap.artifacts.is_empty() {
        p.push_str("【当前交付物】（暂无）\n");
    } else {
        let names: Vec<String> = snap.artifacts.iter().map(|a| s(a, "name")).filter(|x| !x.is_empty()).collect();
        p.push_str(&format!("【当前交付物】{}\n", names.join("、")));
    }
    p.push_str("【最新阶段摘要】\n");
    let mut any = false;
    for (k, label) in [("builder_summary", "Builder"), ("review_summary", "Reviewer"), ("test_summary", "Tester"), ("plan_summary", "方案")] {
        let v = s(&snap.task, k);
        if !v.trim().is_empty() { any = true; p.push_str(&format!("- {}：{}\n", label, trunc(&v, 520))); }
    }
    if !any { p.push_str("- （暂无摘要）\n"); }
    if let Some(r) = &snap.latest_run {
        p.push_str(&format!("【最近一次运行】{} · {}\n", s(r, "role"), s(r, "status")));
    }
    p
}

fn snapshot(state: &AppState, task_id: &str) -> Option<TitleSnapshot> {
    let conn = state.db.lock().unwrap();
    let task = get_task(&conn, task_id)?;
    let gid = { let g = s(&task, "group_id"); if g.is_empty() { crate::resources::active_group_id(&conn, &state.cfg) } else { g } };
    let mut inputs = q(&conn, "SELECT id, kind, text, status FROM task_inputs WHERE task_id=? ORDER BY created_at DESC, rowid DESC LIMIT 8", &[&task_id]);
    inputs.reverse();
    let artifacts = q(&conn, "SELECT name, path, kind, size FROM artifacts WHERE task_id=? AND category='deliverable' ORDER BY path LIMIT 20", &[&task_id]);
    let latest_run = q1(&conn, "SELECT id, role, status, ended_at FROM runs WHERE task_id=? AND status IN ('succeeded','failed') ORDER BY ended_at DESC, started_at DESC LIMIT 1", &[&task_id]);
    let stages = q(&conn, "SELECT title, status, role FROM task_stages WHERE task_id=? ORDER BY seq", &[&task_id]);
    let current = stages.iter().find(|x| s(x, "status") == "running")
        .or_else(|| stages.iter().find(|x| s(x, "status") == "blocked"))
        .or_else(|| stages.iter().rev().find(|x| s(x, "status") == "passed"))
        .or_else(|| stages.last());
    let stage_line = current.map(|x| format!("{}（{}）", s(x, "title"), s(x, "status"))).unwrap_or_else(|| s(&task, "status"));
    let workflow = { let w = s(&task, "workflow"); if w.is_empty() { "standard".into() } else { w } };
    let mut base = String::new();
    if let Some(r) = &latest_run { base.push_str(&s(r, "id")); base.push_str(&s(r, "status")); }
    base.push('|');
    for i in &inputs { base.push_str(&s(i, "id")); base.push(':'); base.push_str(&s(i, "text")); base.push('|'); }
    for a in &artifacts { base.push_str(&s(a, "path")); base.push(':'); base.push_str(&a.get("size").map(|v| v.to_string()).unwrap_or_default()); base.push('|'); }
    for k in ["builder_summary", "review_summary", "test_summary", "plan_summary", "prompt"] {
        let v = s(&task, k); base.push_str(&v); base.push('|');
    }
    let sig = format!("{:016x}", fnv1a(base.as_bytes()));
    Some(TitleSnapshot {
        task: task.clone(), gid, prompt: s(&task, "prompt"), title: s(&task, "title"),
        title_sig: s(&task, "title_sig"), sig, inputs, artifacts, stage_line, workflow, latest_run,
    })
}

/// Re-evaluate a task's title from its current progress. Stores `title_sig` to avoid calling the
/// model twice for the same context (e.g. final stage pass + finish_delivered). Returns the
/// applied change, or None if skipped / unchanged / the model failed.
pub async fn refresh_task_title(state: &AppState, task_id: &str, trigger: &str, force: bool) -> Option<Value> {
    let snap = match snapshot(state, task_id) { Some(x) => x, None => return None };
    // Scheduled tasks keep the title rendered from their schedule's title template (e.g.
    // "AI 行业资讯日报 · 2026-12-30"); never rewrite it from progress.
    if s(&snap.task, "title_source") == "schedule" || !s(&snap.task, "schedule_id").is_empty() { return None; }
    let status = s(&snap.task, "status");
    if status == "cancelled" && !force { return None; }
    if !force && snap.title_sig == snap.sig { return None; }
    let ctx = build_refine_context(&snap);
    let prompt = build_refine_title_prompt(&ctx);
    let raw = match ask_main_model(state, &snap.gid, prompt, "titlerefine").await {
        Ok(x) => x,
        Err(e) => { eprintln!("[title] refine failed for task {}: {}", task_id, trunc(&e, 160)); return None; }
    };
    let d = match parse_title_response(&raw) {
        Ok(x) => x,
        Err(e) => { eprintln!("[title] refine parse failed for task {}: {}", task_id, trunc(&e, 160)); return None; }
    };
    let changed = {
        let conn = state.db.lock().unwrap();
        let cur = get_task(&conn, task_id)?;
        let cur_title = s(&cur, "title");
        let result = |conn: &rusqlite::Connection, old: &str, new: &str, d: &TitleDecision| -> Option<Value> {
            let now = now_ms();
            let _ = conn.execute("UPDATE tasks SET title=?, title_source='ai:progress', title_updated_at=?, title_note=?, title_sig=?, updated_at=? WHERE id=?",
                rusqlite::params![new, now, d.reason, snap.sig, now, task_id]);
            add_event(conn, task_id, "title_refined", &format!("AI 动态调整任务标题：「{}」→「{}」{}", old, new, if d.reason.is_empty() { String::new() } else { format!("（{}）", trunc(&d.reason, 90)) }), Some(json!({"oldTitle": old, "title": new, "reason": d.reason, "trigger": trigger})));
            Some(json!({"oldTitle": old, "title": new, "reason": d.reason, "trigger": trigger}))
        };
        if !d.changed || norm_for_compare(&d.title) == norm_for_compare(&cur_title) {
            let _ = conn.execute("UPDATE tasks SET title_sig=? WHERE id=?", rusqlite::params![snap.sig, task_id]);
            return None;
        }
        if title_matches_raw(&d.title, &snap.prompt) {
            // The model echoed the raw prompt: never accept it; remember this context so we don't
            // spin on it, but leave the current (AI/heuristic) title intact.
            let _ = conn.execute("UPDATE tasks SET title_sig=? WHERE id=?", rusqlite::params![snap.sig, task_id]);
            return None;
        }
        result(&conn, &cur_title, &d.title, &d)
    };
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_title_strips_markdown_quotes_labels_and_trailing_period() {
        assert_eq!(clean_title("**「ACME 鉴权方案评审稿」**。").unwrap(), "ACME 鉴权方案评审稿");
        assert_eq!(clean_title("任务标题：Q4 客户成功复盘 PPT（续约与流失分析）").unwrap(), "Q4 客户成功复盘 PPT（续约与流失分析）");
        assert_eq!(clean_title("\"CR demo-repo 的 feature/sample-work 分支\"").unwrap(), "CR demo-repo 的 feature/sample-work 分支");
        assert_eq!(clean_title("[ACME 方案评审稿](https://example.com/x)").unwrap(), "ACME 方案评审稿");
        assert_eq!(clean_title("mesh JWT 版本吊销方案（按caller粒度）").unwrap(), "mesh JWT 版本吊销方案（按 caller 粒度）");
    }

    #[test]
    fn clean_title_rejects_empty_and_url_only() {
        assert!(clean_title("  ").is_none());
        assert!(clean_title("https://example.com/docs/1").is_none());
    }

    #[test]
    fn raw_prompt_echo_is_rejected_but_summaries_pass() {
        let prompt = "完整整理一下 ACME 的鉴权方案 方案文档，放到指定目录下，参考资料：1. 方案设计 2. 方案草稿";
        assert!(title_matches_raw("完整整理一下 ACME 的鉴权方案 方案文档", prompt));
        assert!(title_matches_raw("完整整理一下 ACME 的鉴权方案 方案文档，放到指定目录下", prompt));
        assert!(title_matches_raw("完整整理一下 ACME 的鉴权方案 方案文档", "给我完整整理一下ACME的鉴权方案方案文档，放到指定目录下 参考资料：1. 初期的方案设计"));
        assert!(title_matches_raw("请帮我做一份 Q4 客户成功复盘 PPT，重点突出续约与流失分析", "请帮我做一份 Q4 客户成功复盘 PPT，重点突出续约与流失分析"));
        assert!(!title_matches_raw("ACME 鉴权方案评审稿整理", prompt));
        assert!(!title_matches_raw("Q4 客户成功复盘 PPT（续约与流失分析）", "请帮我做一份 Q4 客户成功复盘 PPT，重点突出续约与流失分析"));
    }

    #[test]
    fn title_response_parses_json_and_tolerates_prose_and_fences() {
        let d = parse_title_response("好的：\n```json\n{\"title\":\"ACME 鉴权方案评审稿整理\",\"changed\":true,\"reason\":\"进展明确了评审稿\"}\n```").unwrap();
        assert_eq!(d.title, "ACME 鉴权方案评审稿整理");
        assert!(d.changed);
        assert_eq!(d.reason, "进展明确了评审稿");
        let d2 = parse_title_response("{\"title\":\"ACME JWT 主动吊销方案对比\",\"changed\":false,\"reason\":\"当前已准确\"}").unwrap();
        assert!(!d2.changed);
    }

    #[test]
    fn long_title_is_safely_truncated_not_mid_identifier() {
        let t = clean_title("ACME 鉴权方案评审稿：JWT 主动吊销、按 Caller 与按 Callee 对比及防伪造、降级、审计、监控和告警体系").unwrap();
        assert!(t.chars().count() <= AI_TITLE_MAX + 1, "len={} title={}", t.chars().count(), t);
        assert!(t.ends_with('…'), "{}", t);
    }

    #[test]
    fn create_prompt_includes_hint_and_refine_prompt_is_json_contract() {
        let p = build_create_title_prompt("帮我把方案整理成文档", Some("鉴权方案"));
        assert!(p.contains("帮我把方案整理成文档") && p.contains("鉴权方案") && p.contains("\"title"));
        let r = build_refine_title_prompt("【当前标题】旧标题\n【原始委托】原始委托");
        assert!(r.contains("旧标题") && r.contains("changed=false") && r.contains("\"title"));
    }

    #[test]
    fn wf_label_covers_ops_write_and_known_workflows() {
        assert_eq!(wf_label("ops_write"), "运维操作");
        assert_eq!(wf_label("standard"), "标准交付");
        assert_eq!(wf_label("dev"), "开发");
        assert_eq!(wf_label("review"), "评审 / 巡检");
        assert_eq!(wf_label("doc"), "文档 / 方案 / 操作");
        assert_eq!(wf_label("answer"), "快速问答 / 调研");
        assert_eq!(wf_label("unknown"), "任务");
    }
}
