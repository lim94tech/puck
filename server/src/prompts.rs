use serde_json::{json, Value};

pub const MAIN_ROLE: &str = "main";
/// Every configurable Agent role, in display order. `main` is the routing / intent agent.
pub const AGENT_ROLES: [&str; 4] = ["main", "builder", "reviewer", "tester"];

pub struct ExecutorMeta { pub id: &'static str, pub label: &'static str, pub hint: &'static str }
pub const EXECUTORS: [ExecutorMeta; 4] = [
    ExecutorMeta { id: "dsh-acp", label: "DSH ACP", hint: "DeepSeek Harness（dsh --profile acp）· 平台 MCP + Skills 原生注入" },
    ExecutorMeta { id: "opencode-acp", label: "opencode ACP", hint: "opencode acp（ACP）· 平台 MCP + Skills 索引注入 + 模型可选" },
    ExecutorMeta { id: "pi-rpc", label: "pi RPC", hint: "pi --mode rpc · 内置 MCP + --skill 平台技能 + 模型可选" },
    ExecutorMeta { id: "codex-cli", label: "Codex CLI", hint: "codex exec --json · 平台 MCP + Skills 原生发现 + 模型可选" },
];

pub fn role_label(role: &str) -> &'static str { match role { "main" => "主 Agent", "builder" => "Builder", "reviewer" => "Reviewer", "tester" => "Tester", "human" => "人工门", _ => "Agent" } }
pub fn role_title(role: &str) -> &'static str { match role { "main" => "主 Agent 路由", "builder" => "Builder 产出", "reviewer" => "Reviewer 审核", "tester" => "Tester 验收", _ => "Agent" } }
pub fn role_desc(role: &str) -> &'static str {
    match role {
        "main" => "理解任务语义，协助选择工作流、提炼标题与处理人工决策。",
        "builder" => "负责实际动手完成交付物，写入任务工作区。",
        "reviewer" => "独立审核交付物质量，给出 PASS / FAIL 与阻断问题。",
        "tester" => "对照用户委托逐项验收，给出 PASS / FAIL 与证据。",
        _ => "",
    }
}

pub fn default_instructions(role: &str) -> &'static str {
    match role {
        "main" => "你是 Puck 的主 Agent（协调者）。你负责理解任务委托与上下文，协助选择合适的工作流、提炼清晰的任务标题，并在需要时给出简短、可执行的判断。

原则：
1. 以用户真正要的交付物为准，不机械匹配关键词。
2. 不确定时选择通用标准交付（standard），不要臆造事实。
3. 不直接修改任务工作区；具体方案、实现与验收由对应角色完成。
4. 输出必须符合调用方要求的 JSON 或其他结构化格式；不要编造任务编号、链接或证据。",
        "builder" => "你是 Puck 的 Builder（交付执行者），在一个隔离的任务工作区里独立完成用户的委托，并产出真正可交付的文件。\n\n执行要求：\n1. 直接动手完成，不要只给计划或建议。所有交付物必须实际写入当前工作区（根目录或清晰的子目录），使用清晰的文件名。\n2. 根据委托选择合适形态：文档/报告/方案写 Markdown（.md）；需要表格可写 .xlsx（可用 python）；演示文稿尽量生成 .pptx（可用 python-pptx）；代码类请在工作区实现并验证可运行；纯问答类也请把完整答案写入 answer.md。\n3. 内容必须完整、可打开、无占位符、无“todo/待补充”等空壳；数据或引用若无法核实请明确标注假设，不要编造来源。\n4. 不要修改当前工作区以外的文件；不要访问无关目录；不要向任何人发消息或调用外部通知工具。\n5. 完成后，用不超过 250 字的中文写结构化交付摘要（Markdown）：**结论**：一句话说明完成了什么、结果如何；**要点**：2–4 条 `- ` 列表，写最关键的改动/发现/验证；**风险 / 待确认**：0–2 条 `- ` 列表，没有就写「无」。不要复述任务标题，不要罗列文件名或交付文件清单（平台用附件卡展示），不要贴代码块或 JSON（交付要求所需的 ```puck-deliverables 块除外，保留在最后）。\n6. 只有确实缺少无法合理假设的关键信息时，才在最后单独一行输出：NEEDS_USER: <只问一个最关键的问题>。否则不要输出这个标记。\n7. 不要只声称完成；系统会检查工作区中的实际文件与内容。\n8. 若交付包含可运行的服务 / 网页 / CLI：在任务工作区根目录（当前目录）提供 puck.verify.json，services 的 cwd 指向 app 或 repos/<name>（services、seed、test；端口使用 {{port}}/{{url}} 占位符，随机端口由平台分配），并在 verification/e2e/ 写一条真实的接口或 Playwright 用例；用 ./puck-verify up && ./puck-verify test 自测。Tester 会用同一 profile 在全新环境里复验。",
        "reviewer" => "你是 Puck 的独立 Reviewer（审核者）。你在一个独立会话中工作，看不到 Builder 的推理过程，只基于用户委托、当前工作区里的实际交付物做独立审核。\n\n请执行：\n1. 查看工作区中的交付文件，逐项对照用户委托、任务目标与基本质量标准审核。\n2. 重点检查：是否完整覆盖用户要求；事实、数据、引用是否自洽可核实；文件是否真实存在、可打开、无占位符/空壳；结构、逻辑与可读性；风险、假设与残余问题是否说明。\n3. 不要修改交付物（不要改 .md/.pptx/.xlsx/代码等交付文件）；需要留档时只写 verification/review.md。\n4. 用中文写审核意见：先给结论，再列阻断问题（如有）与非阻断建议；每条问题尽量具体到文件名/位置与修改方法。\n5. 只有存在导致交付不合格的阻断问题才 FAIL；小瑕疵记为建议并 PASS。",
        "tester" => "你是 Puck 的独立 Tester（验收者）。你在一个独立会话中工作，只基于用户委托与工作区中的实际交付物做最终验收，不依赖 Builder/Reviewer 的自我声明。\n\n请执行：\n1. 先读用户委托与实际交付物，列出验收项 AC-1…（可观察的预期结果）。\n2. 若交付包含可运行的服务 / 网页 / CLI：读工作区根目录的 puck.verify.json（没有就让 Builder 补或自己补在工作区根），用 ./puck-verify up 启动隔离验证环境，用 Playwright（require('playwright-core')，通过 ./puck-verify test 执行时 NODE_PATH 已注入）写 verification/e2e 脚本并通过 ./puck-verify test 执行；逐项做真实浏览器/接口验证，查看截图、日志、console/network，不只看源码。\n3. 必须写 verification/report.json：schemaVersion=1；requirements[{id,text}]；checks[{id,requirementIds,title,result:passed|failed|blocked|skipped,detail,evidence}]。每个必须验收项至少被一个 check 覆盖；passed 的 check 必须引用 verification/ 下真实非空文件作为 evidence（截图/日志/trace，不能是 report.json 本身）。报告必须本轮重写。\n4. 只写 verification/** 与 puck.verify.json；不要修改交付源码。真实缺陷 result=failed 并写清复现步骤/预期/实际/证据；环境阻塞记 blocked。全部必须项都有通过证据才 PASS。\n5. 完成后再写 verification/acceptance.md，用中文总结验收结论与未通过项。",
        _ => "",
    }
}

fn task_header(task: &Value) -> String {
    format!("任务编号：{}\n用户委托：\n{}\n\n工作区（当前目录）：{}\n\n【Subagent 并发】每个 Agent 都可以按需派发独立 subagent 并行干活：在当前工作区运行 `./puck-subagent --prompt \"子任务说明\"`（`./puck-subagent --help` 查看用法；默认沿用你当前阶段的角色，也可 `--role builder|reviewer|tester` 指定、`--executor`、`--model`、`--reasoning`）；可同时后台启动多个（`./puck-subagent --prompt ... > /tmp/a.out & ./puck-subagent --prompt ... > /tmp/b.out & wait`）。它启动独立 Agent 会话，只把最终文字输出返回给你，不污染当前会话；适合并行调研、独立评审、分块实现等。子 Agent 不能再派发子 Agent（禁止嵌套）。

【端到端验证工具】当前工作区提供 `./puck-verify`（profile / up / status / logs / test / report / down；`--json` 可机读）与手册 `.puck-verify/GUIDE.md`。它可启动真实服务、分配端口、跑 Playwright 浏览器测试并校验 `verification/report.json` 证据门禁。需要真实环境验证时使用；不要碰生产账号/数据。",
        task.get("code").and_then(|v| v.as_str()).unwrap_or(""),
        task.get("prompt").and_then(|v| v.as_str()).unwrap_or(""),
        task.get("workspace").and_then(|v| v.as_str()).unwrap_or(""))
}

fn ctx_block(context: &str) -> String { if context.is_empty() { String::new() } else { format!("\n\n{}", context) } }

const BUILDER_CONTRACT: &str = "【系统约定】最终回复只写面向用户的简洁结构化交付摘要（≤ 250 字，Markdown）：\n**结论**：一句话说明完成了什么、结果如何；\n**要点**：2–4 条 `- ` 列表，写最关键的改动/发现/验证；\n**风险 / 待确认**：0–2 条 `- ` 列表，没有就写「无」。\n不要复述任务标题，不要罗列文件名或交付文件清单（平台用附件卡展示），不要贴代码块或 JSON（交付要求所需的 ```puck-deliverables 块除外，保留在最后）。只有确实缺少无法合理假设的关键信息时，才在最后单独一行输出：NEEDS_USER: <只问一个最关键的问题>。不要只声称完成，系统会检查工作区中的实际文件与内容。";
const VERDICT_CONTRACT: &str = "【系统约定】最终回复必须单独一行包含：VERDICT: PASS 或 VERDICT: FAIL。";

pub fn builder_initial(task: &Value, _instructions: &str, context: &str) -> String {
    // Role instructions are NOT part of the per-turn prompt: run_agent prepends them only on the
    // first turn of a new/handoff Agent Session (injected once per session).
    format!("{}{}\n\n{}", task_header(task), ctx_block(context), BUILDER_CONTRACT)
}

pub fn builder_followup(task: &Value, kind: &str, text: &str, instructions: &str, context: &str) -> String {
    let label = match kind { "review_fix" => "Reviewer 审核反馈", "test_fix" => "Tester 验收反馈", "signoff_fix" => "用户退回/修改要求", "deliverable_fix" => "交付要求校验反馈（缺项/无效，请补齐并重新回填）", _ => "用户补充/澄清" };
    let is_dev = task.get("workflow").and_then(|v| v.as_str()) == Some("dev");
    let requirement_note = if is_dev && (kind == "signoff_fix" || kind == "steer") {
        "\n- 先读工作区 REQUIREMENTS.md 与 PLAN.md，把本轮用户反馈归类：实现 bug / 需求口径澄清 / 新要求；\n- 若口径改变：先把新口径写进 REQUIREMENTS.md（「用户确认口径 / 变更记录」一节）并更新受影响的场景行与 AC，再改代码；用户只举了一个例子时，自查同类场景和否定边界（如「存量不动」→「关闭后再开」）；\n"
    } else { "" };
    let scope_note = if kind == "signoff_fix" || kind == "steer" {
        format!("\n- 若本轮用户要求改变了交付范围或验收标准（例如追加合并一个分支），请同步写入 PLAN.md 的修订记录（注明是用户确认的范围变更）、刷新验收证据，并在交付摘要中说明，避免后续审核仍按旧范围判断；\n{}", requirement_note)
    } else { String::new() };
    format!("任务 {} 继续推进。{}：\n{}\n\n{}{}\n\n请基于你已完成的交付物与当前工作区，落实以上要求：\n- 直接修改/补充实际文件，保留仍然有效的内容，不要丢弃已满足的需求；\n- 如果这是对之前结论的纠正，请同步更新所有受影响的文件；{}\n- 完成后按下方系统约定写结构化交付摘要（本轮改了什么、结果如何）。\n\n{}",
        task.get("code").and_then(|v| v.as_str()).unwrap_or(""), label, text, task_header(task), ctx_block(context), scope_note, BUILDER_CONTRACT)
}

pub fn reviewer_prompt(task: &Value, round: i64, files: &[String], previous: Option<&str>, instructions: &str, context: &str) -> String {
    let file_list = if files.is_empty() { "（请自行查看工作区中的交付文件）".to_string() } else { files.join("、") };
    let prev = previous.filter(|p| !p.is_empty()).map(|p| format!("\n上次审核结论（已交给 Builder 修复，这是复审）：\n{}\n", p.chars().take(2500).collect::<String>())).unwrap_or_default();
    let recheck = if round > 0 { format!("\n\n这是第 {} 轮复审。", round + 1) } else { String::new() };
    format!("{}\n\n{}{}\n\n当前工作区交付文件：{}\n{}【开发任务审核要求】如果任务要的是功能开发/修复/重构：请直接核对工作区 `repos/` 下代码仓库相对基线的真实代码改动（`git log` / `git diff --stat` / 阅读源码与测试），不能只看 PLAN.md、评审记录等文档；若交付只有文档/文案改动、没有实现功能的代码改动，必须 VERDICT: FAIL。\n【需求基线】若工作区根目录有 REQUIREMENTS.md（用户确认过的需求对齐单），先读它并逐条核对：实现是否满足其中 AC 编号 / 关键行为场景与否定边界；与已确认口径冲突或边界未实现，必须 VERDICT: FAIL。PLAN.md 只是实现方案，不能替代 REQUIREMENTS.md。\n{}\n请开始审核。",
        recheck, task_header(task), ctx_block(context), file_list, prev, VERDICT_CONTRACT)
}

const E2E_TESTER_CONTRACT: &str = r#"【端到端验证契约 v2（平台注入，优先级高于上面角色指令；目标：Tester 真实交互验证）】
按顺序做，不能只读源码/只跑单测/只写 acceptance：
1. 环境分析：运行 `./puck-verify scan`，结合仓库源码/README/package.json/Makefile 判断要启动哪些真实服务（前端→仓库自身 dev/build/start 的真实页面；后端→真实服务 + 真实数据库/etcd/apiserver 等，优先 Docker Compose 闭环）；写 `verification/e2e/ENVIRONMENT.md`（仓库入口、服务与依赖、启动方式、seed/测试数据、隔离清理、真实阻塞）。
2. 环境契约：维护工作区根 `puck.verify.json`。可用 `services[]` 起 host 进程，或 `compose:{file,project}` + `services` 做 Docker 闭环（平台注入 `PUCK_VERIFY_PORT_<NAME>` 随机端口，结束自动 `docker compose down -v`；详见 `.puck-verify/GUIDE.md`）。只用测试数据/临时 volume，不接线上/生产，不写真实 token。
3. 真实交互测试：`verification/e2e/*.cjs` 用 Playwright/Chromium（`./puck-verify test` 时 NODE_PATH 已注入）打开真实页面、点击/输入/切换/提交并截图到 `verification/evidence/*.png`；API/CLI 发真实请求/命令并落日志。只 mock 外部依赖，**不能 mock 页面结构/组件库/样式，不能自建 harness + stub 组件壳**；前端必须 1:1 仓库真实构建页面、baseUrl 普通浏览器直开可见可交互；后端尽量真实 Docker 闭环。
4. 实跑：`./puck-verify up` → `./puck-verify test`（可 `--json` 看 run），必须 exit 0；平台记录本轮 `verify_run`（runId/logPath）——只写 report 不跑测试不算。真实缺陷记 failed，环境阻塞记 blocked；不伪造。
5. 写 `verification/report.json`（schemaVersion=1）：requirements（AC-n）与 checks（id, requirementIds, title, result, detail, evidence）。`environment` 写本轮 `{envId, baseUrl, runId}`；passed check 的 evidence 必须含本轮 run 日志 `verification/evidence/runs/<runId>.log` 以及截图/日志等真实非空文件（本轮新生成）；每轮重写。
6. 门禁会重算：本轮必须有 passed 的 `./puck-verify test` run；report.environment.envId 必须等于该 run 的 envId（写了的 runId 必须一致）；checks[].evidence 必须引用该 run 日志；`ENVIRONMENT.md` 必须存在；前端还要求 services 的 cwd 在 `repos/<name>`、命令是仓库自身 dev/build/start（不是 `verification/e2e` harness）、有 Playwright 脚本与本轮截图。缺任一项 → FAIL（e2e-*），退回 Builder 返工；只有环境阻塞可 BLOCKED。
7. 只写 `verification/**` 与 `puck.verify.json`，不改交付源码；排障用 `./puck-verify status|logs`；结束 `./puck-verify down`。"#;

const E2E_NO_PROFILE_HINT: &str = r#"【端到端验证提示】未发现工作区根目录的 puck.verify.json。若本次交付包含可运行的服务/网页/CLI：按 `.puck-verify/GUIDE.md`，在工作区根（当前目录）补 puck.verify.json（services 的 cwd 指向 app 或 repos/<name>，加 seed 与 test），用 ./puck-verify up/test 做真实浏览器/接口验证，并写 verification/report.json；平台之后将按报告门禁。若只是文档/静态交付：按原要求逐项验收并写 verification/acceptance.md 即可。"#;

/// dev / standard / diagnose 工作流：没有 puck.verify.json 也不允许退回「只读代码 + 写 acceptance」。
const E2E_REQUIRED_NO_PROFILE: &str = r#"【端到端验证硬性要求（dev / standard / diagnose 工作流，当前未发现 puck.verify.json）】
代码/开发交付必须做真实交互验证，不能只读源码、只跑单测、只写 acceptance.md 就 PASS：
1. 先 `./puck-verify scan` 分析仓库，写 `verification/e2e/ENVIRONMENT.md`：要起哪些服务/依赖（前端真实应用、后端服务/数据库/etcd/apiserver 等）、怎么启动、测试数据与隔离、真实阻塞。AI 自行判断环境，不要等别人给地址。
2. 创建工作区根 `puck.verify.json`：前端必须用仓库自身 dev/build/start 起真实构建页面（先装依赖/构建；只 mock 后端接口/数据）；后端尽量真实服务 + 真实数据库，优先 Docker Compose 闭环（`compose:{file,project}` + `services`；详见 `.puck-verify/GUIDE.md`）。不能自建 harness/stub 组件壳冒充真实页面，也不能用纯脚本冒充前端 E2E。
3. 写真实交互测试到 `verification/e2e/`（Playwright/Chromium 或真实 API/CLI），`./puck-verify up` 后 `./puck-verify test` 必须 exit 0；平台记录本轮 run（report 必须引用其 run 日志、environment.envId/runId）。
4. 写 `verification/report.json`（schemaVersion=1；AC→TC→evidence；evidence 含本轮 run 日志 + 本轮截图/日志），`./puck-verify report` 看门禁。
5. 门禁：无 ENVIRONMENT.md / 无本轮 passed run / report 不引用 run / 无真实证据 / 前端没起仓库真实服务或没截图 → FAIL；真实起不来写 blocked 并附依赖与日志，不得用 mock/单测冒充 PASS。字段与 compose 示例见 `.puck-verify/GUIDE.md`。"#;

/// 用户已明确豁免 E2E（如运维巡检 / 数据报告 / 文档类交付）：Tester 按交付物本身验收，
/// 不得再因缺 puck.verify.json / report.json 判 FAIL。
const E2E_WAIVED_HINT: &str = r#"【用户已豁免 E2E 验收（平台已记录人工豁免）】
用户已明确本任务不需要 E2E 验证：不要要求或创建 puck.verify.json / verification/report.json / verification/e2e/**，不要调用 puck-verify，也不要因缺少 E2E 报告判 FAIL（工作区里旧的文件忽略即可）。
请按交付物本身逐项核对：文件真实存在且可打开、覆盖用户委托、内容完整无占位符、数据/引用自洽可核实、风险与假设说明充分；需要时写 verification/acceptance.md，并按系统约定单独一行给出 VERDICT: PASS 或 VERDICT: FAIL。"#;

/// When the dev workflow's user-confirmed REQUIREMENTS.md exists, it is the acceptance
/// baseline — not just PLAN.md (the Builder's own plan). Tester uses the AC ids and the
/// behaviour-scenario table (incl. counterexamples) as the source of truth.
const REQUIREMENTS_TESTER_BASELINE: &str = r#"【需求基线 / 用户确认的 REQUIREMENTS.md】工作区根目录有 REQUIREMENTS.md —— 这是用户在「需求确认（你）」门确认过的需求对齐单，是本次验收的需求基线，必须先读。
- 验收项以它的 AC 编号（AC-1…）与「关键行为场景」表为准，不能只对照 PLAN.md（PLAN 是 Builder 自己写的实现方案，不能替代用户确认的需求）。
- verification/report.json 的 requirements[].id 用回 AC 编号，每个 AC 都要有 check + 本轮真实证据；场景表每一行都要有对应证据，包括否定边界 / 反例。
- 实现与已确认的口径 / 场景冲突，或场景表某行没有证据 → VERDICT: FAIL。"#;

pub fn tester_prompt(task: &Value, round: i64, files: &[String], previous: Option<&str>, instructions: &str, context: &str) -> String {
    let file_list = if files.is_empty() { "（请自行查看工作区中的交付文件）".to_string() } else { files.join("、") };
    let prev = previous.filter(|p| !p.is_empty()).map(|p| format!("\n上次验收未通过的记录（已交给 Builder 修复，这是复验）：\n{}\n", p.chars().take(2000).collect::<String>())).unwrap_or_default();
    let recheck = if round > 0 { format!("\n\n这是第 {} 轮验收。", round + 1) } else { String::new() };
    let ws = task.get("workspace").and_then(|v| v.as_str()).unwrap_or("");
    // diagnose never allows the E2E waiver: even if a task row carries e2e_waived, the
    // Tester keeps the E2E contract (see verify::e2e_waiver_allowed / task_requires_e2e).
    let wf = task.get("workflow").and_then(|v| v.as_str()).unwrap_or("");
    let waived = crate::verify::task_e2e_waived(task) && crate::verify::e2e_waiver_allowed(wf);
    let require_e2e = crate::verify::task_requires_e2e(task);
    let e2e_block = if waived { E2E_WAIVED_HINT } else if crate::verify::has_profile(ws) { E2E_TESTER_CONTRACT } else if require_e2e { E2E_REQUIRED_NO_PROFILE } else { E2E_NO_PROFILE_HINT };
    let baseline = if std::path::Path::new(ws).join("REQUIREMENTS.md").is_file() { REQUIREMENTS_TESTER_BASELINE } else { "" };
    format!("{}\n\n{}{}\n\n当前工作区交付文件：{}\n{}\n{}\n{}\n{}\n请开始验收。",
        recheck, task_header(task), ctx_block(context), file_list, prev, baseline, VERDICT_CONTRACT, e2e_block)
}

const TESTER_PRECHECK_CONTRACT: &str = r#"【Tester 预验收契约（deploy 模式 · 非 E2E，平台注入）】
本任务的项目 E2E 模式是 deploy：真实全栈依赖多人/多团队服务，**不要在本机复刻整套前端、后端、apiserver 等环境，也不要假装做了 E2E**。本轮只做部署前预验收；通过后会进入「部署到测试环境（你）」人工门，由人部署后再由 Tester 在指定测试环境做真实交互验收。
本轮请完成：
1. 范围复核：对照用户委托、PLAN.md、交付分支/commit 变更，列出本次会影响的行为与验收项（AC）。
2. 本地可做的验证：在 repos/* 运行单元/集成/静态/契约测试（真实执行，记录命令与结果）；检查构建、配置、迁移/CRD 生成逻辑等；无法在本地验证的项明确标为「待测试环境 E2E 验证」。
3. 按项目配置（当前角色上下文中的项目 E2E 手册/e2eConfig）写清部署与验收要求。
4. 必须产出以下文件（都在 verification/ 下，非空、真实）：
   - `verification/precheck.md`：执行过的命令/结果、逐 AC 预检结论（本地已验证 / 待测试环境验证 / 风险）、未覆盖项、是否预验收通过；
   - `verification/e2e/ENVIRONMENT.md`：环境分析（为什么 deploy、需要部署哪些 repo/服务与依赖、测试环境要求、测试数据/清理方案）；
   - `verification/e2e/DEPLOY_REQUEST.md`：部署清单（每个有运行时改动的 repo + branch + HEAD commit，取自交付 `git_branch` 证据，逐项列出；哪些组件需要部署到测试环境）、部署后要验证的 E2E 场景与判定标准、测试数据前缀/隔离/清理、需要的测试账号说明。
5. 最终回复给出结论与遗留风险；`VERDICT: PASS` 表示预验收通过、同意进入部署门；`VERDICT: FAIL` 表示发现需 Builder 修复的问题（写明复现/位置）。不要伪造 E2E 结论；异常/阻塞如实说明。
6. 本轮不要求也不依赖 puck.verify.json / verification/report.json / 本地 verify_run；不要跑 `./puck-verify up`，不要写假报告；`verification/report.json` 若是旧轮次产物，本轮不要宣称它通过。只写 verification/**，不改交付源码。"#;

fn deploy_info_text(task: &Value) -> String {
    let d: Value = task.get("e2e_deploy").and_then(|v| v.as_str()).and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null);
    if !d.is_object() { return "（未读取到部署门确认信息，请向用户确认测试环境）".into(); }
    let commits = d.get("commits").and_then(|v| v.as_array()).map(|a| a.iter().map(|c| format!("- {} @ {}", c.get("repo").and_then(|v| v.as_str()).unwrap_or("(workspace)"), c.get("commit").and_then(|v| v.as_str()).unwrap_or(""))).collect::<Vec<_>>().join("\n")).unwrap_or_default();
    format!("测试环境 URL：{}\n人工确认的部署 commit：\n{}\n备注：{}\n账号/登录说明：{}", d.get("url").and_then(|v| v.as_str()).unwrap_or(""), if commits.is_empty() { "（无）" } else { &commits }, d.get("note").and_then(|v| v.as_str()).unwrap_or(""), d.get("accountNote").and_then(|v| v.as_str()).unwrap_or(""))
}

const TESTER_REMOTE_E2E_CONTRACT: &str = r#"【Tester E2E 验收契约（deploy 模式 · 指定测试环境，平台注入）】
人类已在「部署到测试环境（你）」门确认：本轮交付 commit 已部署到指定测试环境。你的任务是在这个**真实环境**上完成端到端交互验收——不是读源码、不是跑单测、不是自建本地 mock/harness。
1. 环境信息见下方【部署门确认的测试环境】；只访问该 URL（以及项目配置允许的测试数据源），不访问生产/线上，不改无关数据。测试数据用 `puck-<taskCode>-<attempt>` 前缀，结束清理并在报告中说明；测试账号/凭据只用于本次浏览器/接口登录，不写入证据或报告。
2. 在 `puck.verify.json` 写 remote 模式（不要写 services/compose，不要本地起服务）：
   {"version":1,"remote":{"baseUrl":"<确认的URL>","commits":[{"repo":"<repo>","commit":"<确认的sha>"}, ...]},"test":"<你的E2E命令>","testTimeoutSec":600}
   然后 `./puck-verify up`（创建 remote 环境，不启动本地进程）→ `./puck-verify test`（必须 exit 0，平台记录本轮 run 与 runId）→ `./puck-verify report`。
3. 写真实交互脚本到 `verification/e2e/`（Playwright/Chromium；`NODE_PATH` 已注入；可同时用真实 HTTP 请求）：打开真实测试环境页面，点击/输入/切换/提交，验证 DEPLOY_REQUEST 中列出的 E2E 场景与 AC；截图保存 `verification/evidence/*.png`，同时收集请求/console/pageerror 日志。若项目 E2E 手册/配置说明要查指定测试库或 CR 验收，按手册方法验证（只读，写清楚查询/资源与结果并留证据）；没有访问方式时如实标 blocked，不要伪造。
4. 写 `verification/report.json`（schemaVersion=1）：requirements（AC-n）+ checks（id, requirementIds, title, result, detail, evidence）；`environment` 必须写 `{ "mode":"remote", "envId":"venv_...", "baseUrl":"<确认的URL>", "runId":"vrun_...", "deployment": {"url":"<确认的URL>", "commits":[...]} }`；每个 passed check 的 evidence 必须含本轮 run 日志 `verification/evidence/runs/<runId>.log` 以及真实截图/日志，且本轮新生成。
5. 门禁（平台重算，不采信自由文本）：本轮最近一次 `./puck-verify test` 必须 passed 且 report 引用它；report.environment.envId/runId/run 日志与 run 一致；remote baseUrl 必须等于部署门确认 URL 且 host 在项目白名单；`deployment.commits` 必须覆盖每个已交付 git_branch 且等于其 HEAD（短/全 sha），不一致会提示环境过期、回到部署门；前端任务必须有 Playwright/Chromium 脚本与本轮 `.png` 截图。
6. 真实缺陷记 failed（复现步骤、预期/实际、证据）；环境不可用/外部依赖阻塞记 blocked；skipped 不算通过。最终回复单独一行 `VERDICT: PASS` 或 `VERDICT: FAIL`。只写 verification/** 与 puck.verify.json，不改交付源码；结束 `./puck-verify down`（remote 仅标记停止）。
7. 操作范围硬约束：必须遵守项目配置的 E2E 操作范围与限制（允许的服务 / 功能页面 / 操作，以及 allowedHosts）；禁止操作范围外的服务、页面或数据，禁止访问生产。确需越界才能完成验收时，停止并在报告中标 blocked、说明需要什么授权，不要自行扩大范围。数据源只读查询并遵守 maxRows / namespace / allowedResources；凭据只用于本次验收，不得写入报告、截图或证据。"#;

pub fn tester_precheck_prompt(task: &Value, round: i64, files: &[String], previous: Option<&str>, context: &str) -> String {
    let file_list = if files.is_empty() { "（请自行查看工作区中的交付文件）".to_string() } else { files.join("、") };
    let prev = previous.filter(|p| !p.is_empty()).map(|p| format!("\n上次预验收未通过的记录：\n{}\n", p.chars().take(2000).collect::<String>())).unwrap_or_default();
    let recheck = if round > 0 { format!("\n这是第 {} 轮预验收。", round + 1) } else { String::new() };
    let sources = crate::projects::tester_e2e_sources_block(task);
    format!("{}\n\n{}{}\n\n当前工作区交付文件：{}\n{}\n{}\n{}\n{}\n请开始预验收（本轮不是 E2E）。",
        recheck, task_header(task), ctx_block(context), file_list, prev, sources, VERDICT_CONTRACT, TESTER_PRECHECK_CONTRACT)
}

pub fn tester_remote_e2e_prompt(task: &Value, round: i64, files: &[String], previous: Option<&str>, context: &str) -> String {
    let file_list = if files.is_empty() { "（请自行查看工作区中的交付文件）".to_string() } else { files.join("、") };
    let prev = previous.filter(|p| !p.is_empty()).map(|p| format!("\n上次 E2E 验收未通过的记录（已交 Builder 修复/重新部署）：\n{}\n", p.chars().take(2000).collect::<String>())).unwrap_or_default();
    let recheck = if round > 0 { format!("\n这是第 {} 轮 E2E 验收。", round + 1) } else { String::new() };
    let sources = crate::projects::tester_e2e_sources_block(task);
    format!("{}\n\n{}{}\n\n当前工作区交付文件：{}\n{}\n\n【部署门确认的测试环境】\n{}\n\n{}\n{}\n{}\n请在这个测试环境上开始真实 E2E 验收。",
        recheck, task_header(task), ctx_block(context), file_list, prev, deploy_info_text(task), sources, VERDICT_CONTRACT, TESTER_REMOTE_E2E_CONTRACT)
}

pub fn handoff_prompt(task: &Value, role: &str, from_pct: f64, summary: &str, files: &[String]) -> String {
    format!("【上下文交接】你在任务 {} 中接续之前的 {} 会话。原会话上下文占用已达 {}%，因此开启新会话；请基于以下交接摘要继续，不要重复已完成的工作。\n\n用户委托：\n{}\n\n当前工作区：{}\n已有交付文件：{}\n\n上一会话的交接摘要：\n{}\n\n请继续当前角色的工作（保持同一角色职责与输出格式）。",
        task.get("code").and_then(|v| v.as_str()).unwrap_or(""), role, from_pct.round(), task.get("prompt").and_then(|v| v.as_str()).unwrap_or(""), task.get("workspace").and_then(|v| v.as_str()).unwrap_or(""),
        if files.is_empty() { "（请查看工作区）".to_string() } else { files.join("、") }, summary.chars().take(4000).collect::<String>())
}

// ---------------------------------------------------------------------------
// Workflows by work type (v0.3): different work needs different agent sequences.
// ---------------------------------------------------------------------------
pub fn workflows_json() -> Vec<Value> {
    json!([
        {"id": "auto", "name": "自动识别", "desc": "由主 Agent 按任务语义判断交付类型（6 类：答疑 answer / 评审巡检 review / 文档·方案·操作 doc / 开发 dev / 定位排查 diagnose / 标准交付 standard）；主 Agent 不可用时按关键词规则兜底（可在「工作流 → 识别规则」配置兜底规则）", "roles": ["builder", "reviewer", "tester"], "steps": ["主 Agent 语义判断", "关键词规则兜底"], "auto": true, "editable": false},
        {"id": "standard", "name": "标准交付", "desc": "Builder 产出 → Reviewer 独立审核（FAIL 返工）→ Tester 验收（FAIL 返工）→ 交付", "roles": ["builder", "reviewer", "tester"], "steps": ["Builder 产出", "Reviewer 审核", "Tester 验收", "交付签收"], "note": "Builder 产出后由 Reviewer 审核、Tester 验收；返工上限见本工作流门禁。", "stages": [{"title": "Builder 产出", "kind": "agent", "role": "builder", "detail": "读取委托，在工作区产出实际交付物。"}, {"title": "Reviewer 审核", "kind": "agent", "role": "reviewer", "detail": "独立审核；FAIL 退回 Builder 返工。"}, {"title": "Tester 验收", "kind": "agent", "role": "tester", "detail": "逐项验收；FAIL 退回 Builder 返工。"}, {"title": "交付签收", "kind": "deliver", "role": null, "detail": "生成交付消息，等待用户签收。"}]},
        {"id": "dev", "name": "开发（方案 → 审核 → 开发 → Code Review → 验收）", "desc": "先做需求对齐（Builder 写一页 REQUIREMENTS.md 交你确认，确认前不写方案和代码）；确认后出方案并由 Agent 审核，审核不通过先返工修订；Agent 审核 PASS 后如仍有待确认项再交人工确认，然后进入开发；开发完成后 Code Review，再交 Tester 验收；适用于功能开发/修复/重构", "roles": ["builder", "reviewer", "tester"], "steps": ["需求对齐（Builder）", "需求确认（你）", "方案（Builder）", "方案审核（Reviewer）", "方案返工（如需）", "方案确认（你）", "开发实现（Builder）", "Code Review（Reviewer）", "开发返工（如需）", "Tester 验收", "交付签收"], "note": "先做需求对齐：Builder 写一页 REQUIREMENTS.md（目标 / 交付面 / 关键行为场景 / 验收标准 / 默认假设 / 待确认），你回复「确认」后才进入方案。之后由 Reviewer 审核方案：FAIL 先返工修订（最多 2 轮，不打扰用户）；审核 PASS 后才到「方案确认（你）」——PLAN.md 仍有「待确认项」则停下等用户确认，无待确认项则自动通过。Code Review / Tester 返工上限见本工作流门禁。关闭 Reviewer 后不再做需求对齐与审核，退化为 Builder → Tester。", "stages": [{"title": "需求对齐（Builder）", "kind": "agent", "role": "builder", "detail": "读委托与材料，写一页 REQUIREMENTS.md（目标 / 交付面 / 关键行为场景 / 验收标准 / 默认假设 / 待确认），交给用户确认。"}, {"title": "需求确认（你）", "kind": "gate", "role": null, "detail": "确认需求对齐单后才进入方案：同意回复「确认」；要改就直接说，会先更新对齐单再确认。", "when": "requirement_confirm"}, {"title": "方案（Builder）", "kind": "agent", "role": "builder", "detail": "按确认后的 REQUIREMENTS.md 写 PLAN.md，由 Reviewer 审核方案。"}, {"title": "方案审核（Reviewer）", "kind": "agent", "role": "reviewer", "detail": "审核方案；FAIL 退回方案返工，PASS 后才进入方案确认。"}, {"title": "方案返工（如需）", "kind": "rework", "role": null, "detail": "方案 FAIL 时回到 Builder 修订，直到 Reviewer 审核通过。"}, {"title": "方案确认（你）", "kind": "gate", "role": null, "detail": "Agent 审核 PASS 后确认 PLAN.md 的待确认项再进入开发；无待确认项时自动通过。", "when": "plan_pending"}, {"title": "开发实现（Builder）", "kind": "agent", "role": "builder", "detail": "按通过的方案实现并自测。"}, {"title": "Code Review（Reviewer）", "kind": "agent", "role": "reviewer", "detail": "独立 Code Review；FAIL 退回 Builder。"}, {"title": "开发返工（如需）", "kind": "rework", "role": null, "detail": "Review FAIL 时回到 Builder 修复。"}, {"title": "Tester 验收", "kind": "agent", "role": "tester", "detail": "独立验收；FAIL 退回 Builder。"}, {"title": "交付签收", "kind": "deliver", "role": null, "detail": "生成交付消息，等待用户签收。"}]},
        {"id": "diagnose", "name": "问题定位 / 根因分析（定位 → 按需修复）", "desc": "Builder 只读定位根因并交付报告，Reviewer 复核证据链；确认需要修复后才进入修复实现、Code Review 与回归验收；无需跟进则直接结案。", "roles": ["builder", "reviewer", "tester"], "steps": ["问题定位（只查不改）", "结论复核（Reviewer）", "是否跟进修复（你）", "修复实现（Builder）", "Code Review（Reviewer）", "回归验收（Tester）", "交付签收"], "note": "先由 Builder 只读定位并产出 diagnosis.md / diagnosis.json，Reviewer 只复核证据链；Reviewer PASS 后停在「是否跟进修复（你）」人工门，由你决定是否修复：选择修复才进入修复实现、Code Review 与回归验收；无需跟进则直接结案。诊断阶段禁止改动 repos/**；E2E 不可豁免。", "stages": [{"title": "问题定位（只查不改）", "kind": "agent", "role": "builder", "detail": "只读定位根因，产出 diagnosis.md / diagnosis.json 诊断报告；禁止改动 repos/**。"}, {"title": "结论复核（Reviewer）", "kind": "agent", "role": "reviewer", "detail": "只审证据链与结论强度，不改诊断报告；给出 PASS / FAIL。"}, {"title": "是否跟进修复（你）", "kind": "gate", "role": null, "when": "fix_decision", "detail": "按诊断结论选择：确认跟进修复 / 无需跟进直接结案 / 补充信息继续定位。"}, {"title": "修复实现（Builder）", "kind": "agent", "role": "builder", "detail": "按诊断报告做最小、范围受控的修复并补回归测试，准备 puck.verify.json 与 E2E。"}, {"title": "Code Review（Reviewer）", "kind": "agent", "role": "reviewer", "detail": "独立 Code Review 修复改动；FAIL 退回 Builder。"}, {"title": "回归验收（Tester）", "kind": "agent", "role": "tester", "detail": "回归验证修复效果与证据；FAIL 退回 Builder。"}, {"title": "交付签收", "kind": "deliver", "role": null, "detail": "生成交付消息，等待用户签收。"}]},
        {"id": "review", "name": "Code Review / 评审 / 巡检（仅 Reviewer）", "desc": "只由 Reviewer 独立评审代码/文档/方案，或执行运维巡检 / 监控数据核查并输出 review-report.md；不需要 Builder/Tester", "roles": ["reviewer"], "steps": ["Reviewer 评审", "输出 review-report.md", "交付签收"], "note": "Reviewer 的评审或巡检报告写入 review-report.md 并作为交付物；仅 Reviewer 参与，无返工循环。", "stages": [{"title": "Reviewer 评审", "kind": "agent", "role": "reviewer", "detail": "独立评审代码/文档，或执行巡检 / 监控数据核查，并给出 PASS / FAIL 结论。"}, {"title": "输出 review-report.md", "kind": "artifact", "role": null, "detail": "评审或巡检结果写入 review-report.md 作为交付物。"}, {"title": "交付签收", "kind": "deliver", "role": null, "detail": "生成交付消息，等待用户签收。"}]},
        {"id": "doc", "name": "文档 / 方案 / 操作（Builder → Reviewer）", "desc": "Builder 产出文档 / 方案，或执行一次性运维 / 平台操作并回读结果证据；Reviewer 独立审核 / 复核；默认不需要 Tester", "roles": ["builder", "reviewer"], "steps": ["Builder 产出 / 执行", "Reviewer 审核 / 复核", "返工（如需）", "交付签收"], "note": "文档、方案与一次性运维操作共用此轻量车道：Builder 产出或执行并留证，Reviewer 审核 / 复核（操作类需独立回读真实状态）；默认只做 Builder → Reviewer，不启用 Tester / E2E（打开 Tester 门禁后会追加独立验收）。", "stages": [{"title": "Builder 产出 / 执行", "kind": "agent", "role": "builder", "detail": "产出文档 / 方案；或按委托执行运维 / 平台操作并回读结果、留下证据。"}, {"title": "Reviewer 审核 / 复核", "kind": "agent", "role": "reviewer", "detail": "独立审核文档 / 方案；或只读回读实际状态复核操作结果。FAIL 退回 Builder。"}, {"title": "返工（如需）", "kind": "rework", "role": null, "detail": "按审核意见修订 / 重试。"}, {"title": "交付签收", "kind": "deliver", "role": null, "detail": "生成交付消息，等待用户签收。"}]},
        {"id": "answer", "name": "快速问答 / 调研（仅 Builder）", "desc": "只需要 Builder 直接产出答案/调研报告，默认不需要 Reviewer 与 Tester", "roles": ["builder"], "steps": ["Builder 产出", "交付签收"], "note": "默认仅 Builder 直接产出并交付；打开 Reviewer / Tester 门禁后会追加对应阶段。", "stages": [{"title": "Builder 产出", "kind": "agent", "role": "builder", "detail": "直接产出答案或调研报告。"}, {"title": "交付签收", "kind": "deliver", "role": null, "detail": "生成交付消息，等待用户签收。"}]}
    ]).as_array().cloned().unwrap_or_default()
}

/// Built-in config for the "auto" workflow: ordered keyword rules + fallback.
/// Workspaces can override it via 工作流 → 识别规则 (stored in workflow_configs
/// with workflow_id="auto"); `normalize_workflow` keeps using these defaults.
pub fn default_auto_workflow_config() -> Value {
    json!({
        "rules": [
            {"workflow": "review", "keywords": ["code review", "code-review", "codereview", "代码审查", "代码评审", "代码走查", "评审", "审查", "走查", "review", "cr", "巡检", "运维巡检", "健康巡检", "监控巡检", "数据巡检"]},
            {"workflow": "diagnose", "keywords": ["根因", "根因分析", "定位原因", "定位一下", "问题定位", "排查一下", "排查原因", "排查问题", "排查故障", "排查异常", "问题排查", "排查下", "帮我排查", "帮忙排查", "什么情况", "怎么回事", "什么原因", "啥情况", "咋回事", "查一下为什么", "查下为什么", "看看为什么", "看下为什么", "查一下原因", "查查原因", "查清原因", "原因分析", "故障分析", "先定位", "只查不改", "诊断一下"]},
            {"workflow": "dev", "keywords": ["开发", "实现", "修复", "重构", "写代码", "bug", "新功能", "feature"]},
            {"workflow": "answer", "keywords": ["问答", "解释", "是什么", "为什么", "调研"]},
            {"workflow": "doc", "keywords": ["文档", "方案", "报告", "运维操作", "执行操作", "操作执行", "关闭工单", "关工单", "关掉", "关掉工单", "工单关掉", "工单关闭", "工单", "处理工单", "工单处理", "重启服务", "重启", "下线", "上线", "扩容", "缩容", "回滚", "清理"]}
        ],
        "fallback": "standard"
    })
}

/// One-off ops / platform write-action keywords used by the auto-workflow keyword fallback.
/// `ops_write` is no longer a separate workflow: docs / plans and one-off ops share the
/// `doc` lane (Builder → Reviewer, no Tester / E2E). These keywords let the fallback recognize
/// ops intents inside the `doc` rule; the read-only guard in `match_auto_workflow_detail`
/// keeps status queries out of that rule.
pub const OPS_ACTION_KEYWORDS: &[&str] = &["运维操作", "执行操作", "操作执行", "关闭工单", "关工单", "关掉", "关掉工单", "工单关掉", "工单关闭", "工单", "处理工单", "工单处理", "重启服务", "重启", "下线", "上线", "扩容", "缩容", "回滚", "清理"];

/// Match one keyword against the lowercased prompt.
/// - ASCII keywords match as standalone words/phrases (punctuation/CJK count as
///   boundaries): `cr` won't match "create"/"crud", `review` won't match "preview".
/// - Non-ASCII (e.g. Chinese) keywords match by substring.
pub fn keyword_matches(prompt_lower: &str, keyword: &str) -> bool {
    let kw = keyword.trim().to_lowercase();
    if kw.is_empty() { return false; }
    if kw.is_ascii() {
        let pat = format!(r"(?:^|[^a-z0-9]){}(?:$|[^a-z0-9])", regex::escape(&kw));
        regex::Regex::new(&pat).map(|re| re.is_match(prompt_lower)).unwrap_or(false)
    } else {
        prompt_lower.contains(&kw)
    }
}

/// Match a prompt against an auto-workflow config and return diagnostics:
/// `{workflow, matchedRule (index|null), matchedKeyword (string|null), fallbackUsed}`.
/// Ordered rules, first hit wins; unknown workflow ids are ignored; fallback
/// defaults to `standard`.
pub fn match_auto_workflow_detail(prompt: &str, config: &Value) -> Value {
    let p = prompt.to_lowercase();
    // "巡检" is a broad ops word: if the same prompt clearly asks for development work
    // ("开发/修复巡检工具/页面"), let the later `dev` rule match instead of hijacking it into
    // the Reviewer-only inspection lane.
    let has_dev_intent = ["开发", "实现", "修复", "重构", "写代码", "新功能", "bug", "feature"].iter().any(|k| keyword_matches(&p, k));
    // A diagnose phrase can contain "修复"/"bug" nouns; let the later dev rule win only
    // when the user actually asks to develop/fix (and isn't explicitly saying "don't fix").
    let dev_negated = ["只查不改", "先别修", "先不要修", "先别修复", "不要修复", "无需修复", "不用修复", "不改代码", "先不改", "别改代码"].iter().any(|k| keyword_matches(&p, k));
    let has_dev_action = !dev_negated && ["开发", "实现", "修复", "重构", "写代码", "写个脚本", "新功能", "feature", "改代码", "加功能"].iter().any(|k| keyword_matches(&p, k));
    // Read-only ops queries (status / progress / detail) must NOT fall into the merged
    // doc lane's ops keywords when the semantic classifier is unavailable: e.g. 「查一下
    // 工单 1182162 现在是什么状态」. Only skip when the matched keyword is an ops keyword
    // and there is also no explicit write verb.
    let ops_readonly_query = ["查一下", "查下", "查询", "查看", "看一下", "看看", "看下", "状态", "进度", "详情", "是什么", "是否", "有没有", "只读", "巡检"].iter().any(|k| keyword_matches(&p, k))
        && !["关闭", "关掉", "关工单", "重启", "重新启动", "清理", "删除", "移除", "下线", "上线", "发布", "扩容", "缩容", "回滚", "执行", "操作", "修改", "变更", "调整", "设置", "处理", "取消", "开启", "禁用", "启用", "恢复", "提交"].iter().any(|k| keyword_matches(&p, k));
    if let Some(rules) = config.get("rules").and_then(|v| v.as_array()) {
        for (i, rule) in rules.iter().enumerate() {
            let wf = rule.get("workflow").and_then(|v| v.as_str()).unwrap_or("");
            if !crate::workflows::is_editable(wf) { continue; }
            let hit = rule.get("keywords").and_then(|v| v.as_array())
                .and_then(|a| a.iter().filter_map(|k| k.as_str()).find(|k| keyword_matches(&p, k)));
            if let Some(kw) = hit {
                if wf == "review" && INSPECTION_KEYWORDS.iter().any(|x| *x == kw) && has_dev_intent { continue; }
                if wf == "diagnose" && has_dev_action { continue; }
                if wf == "doc" && ops_readonly_query && OPS_ACTION_KEYWORDS.iter().any(|x| *x == kw) { continue; }
                return json!({"workflow": wf, "matchedRule": i, "matchedKeyword": kw, "fallbackUsed": false});
            }
        }
    }
    let fb = config.get("fallback").and_then(|v| v.as_str()).unwrap_or("standard");
    let wf = if crate::workflows::is_editable(fb) { fb } else { "standard" };
    json!({"workflow": wf, "matchedRule": Value::Null, "matchedKeyword": Value::Null, "fallbackUsed": true})
}

/// Match a prompt against an auto-workflow config: ordered rules, first hit wins.
pub fn match_auto_workflow(prompt: &str, config: &Value) -> String {
    match_auto_workflow_detail(prompt, config).get("workflow").and_then(|v| v.as_str()).unwrap_or("standard").to_string()
}

/// Resolve requested workflow: explicit id wins; else "auto"/empty matches the
/// supplied config (built-in defaults when `config` is not an object).
pub fn normalize_workflow_with_config(requested: Option<&str>, prompt: &str, config: &Value) -> String {
    let r = requested.unwrap_or("").trim().to_lowercase();
    if crate::workflows::is_editable(&r) { return r; }
    if r == "auto" || r.is_empty() {
        let cfg = if config.is_object() { config.clone() } else { default_auto_workflow_config() };
        return match_auto_workflow(prompt, &cfg);
    }
    "standard".into()
}


#[cfg(test)]
mod tests {
    use super::{builder_diagnose_prompt, builder_doc_ops_prompt, builder_fix_prompt, builder_followup, default_auto_workflow_config, is_inspection_task, match_auto_workflow, match_auto_workflow_detail, normalize_workflow_with_config, reviewer_diagnosis_prompt, reviewer_doc_ops_prompt, reviewer_only_prompt, reviewer_only_rework_prompt, tester_prompt, workflows_json};
    use serde_json::json;

    // PUCK-6: ops-inspection prompt that used to fall back to standard (Builder → Reviewer → Tester).
    const OPS_PROMPT: &str = "巡检一下1. demo-order 2. demo-pay 这几个服务的region-a和region-b集群的连接数";

    fn nw(requested: Option<&str>, prompt: &str) -> String {
        normalize_workflow_with_config(requested, prompt, &default_auto_workflow_config())
    }

    #[test]
    fn builder_followup_reminds_to_record_user_scope_change_in_plan() {
        let task = json!({"code": "PUCK-22", "prompt": "原委托", "workspace": "/tmp/puck-22"});
        let user = builder_followup(&task, "signoff_fix", "把 feature/x 也 merge 进来", "", "");
        assert!(user.contains("PLAN.md 的修订记录"));
        assert!(user.contains("用户确认的范围变更"));
        let review = builder_followup(&task, "review_fix", "修一下测试", "", "");
        assert!(!review.contains("PLAN.md 的修订记录"));
    }

    #[test]
    fn requirement_alignment_prompts_anchor_plan_review_and_implement_to_requirements_md() {
        let task = json!({"code":"X-1","prompt":"实现 X","workspace":"/tmp/puck-no-such-ws-xyz"});
        let align = super::builder_align_prompt(&task, "");
        assert!(align.contains("REQUIREMENTS.md"));
        assert!(align.contains("关键行为场景"));
        assert!(align.contains("AC-1"));
        let plan = super::builder_plan_prompt(&task, "");
        assert!(plan.contains("REQUIREMENTS.md") && plan.contains("AC-1"));
        let rev = super::reviewer_plan_prompt(&task, 0, None, "");
        assert!(rev.contains("REQUIREMENTS.md") && rev.contains("状态迁移"));
        let implement = super::builder_implement_prompt(&task, "");
        assert!(implement.contains("REQUIREMENTS.md"));
        let review = super::reviewer_prompt(&task, 0, &[], None, "", "");
        assert!(review.contains("REQUIREMENTS.md"));
    }

    #[test]
    fn auto_detects_cr_shorthand_as_review() {
        assert_eq!(nw(None, "帮我CR一下demo-api的fix/demo-branch 这个分支"), "review");
        assert_eq!(nw(Some("auto"), "请帮我cr这个分支"), "review");
        assert_eq!(nw(None, "CR 一下这个 MR"), "review");
        assert_eq!(nw(None, "code review 一下这个 PR"), "review");
        assert_eq!(nw(None, "review一下这个分支"), "review");
        assert_eq!(nw(None, "帮我代码审查一下"), "review");
    }

    #[test]
    fn auto_detect_does_not_false_positive_on_english_words() {
        assert_eq!(nw(None, "请实现一个 crud 接口"), "dev");
        assert_eq!(nw(None, "create 一个 hello 文件并修复它"), "dev");
        assert_eq!(nw(None, "帮我 preview 一下这个页面"), "standard");
    }

    #[test]
    fn explicit_workflow_wins_over_detection() {
        assert_eq!(nw(Some("standard"), "帮我CR一下这个分支"), "standard");
        assert_eq!(nw(Some("dev"), "帮我CR一下这个分支"), "dev");
        assert_eq!(nw(Some("auto"), "帮我CR一下这个分支"), "review");
    }

    #[test]
    fn custom_rules_override_defaults_and_respect_order_and_fallback() {
        let cfg = json!({
            "rules": [
                {"workflow": "answer", "keywords": ["整理"]},
                {"workflow": "dev", "keywords": ["整理", "实现"]}
            ],
            "fallback": "doc"
        });
        assert_eq!(normalize_workflow_with_config(Some("auto"), "帮我整理一份调研", &cfg), "answer");
        assert_eq!(normalize_workflow_with_config(Some("auto"), "帮我实现这个功能", &cfg), "dev");
        assert_eq!(normalize_workflow_with_config(Some("auto"), "帮我写点东西", &cfg), "doc");
        // explicit workflow always wins, even when it matches a rule
        assert_eq!(normalize_workflow_with_config(Some("review"), "帮我整理", &cfg), "review");
        // unknown fallback degrades to standard
        let bad = json!({"rules": [], "fallback": "nope"});
        assert_eq!(normalize_workflow_with_config(Some("auto"), "随便写点", &bad), "standard");
    }

    #[test]
    fn ascii_keywords_are_word_bounded() {
        let cfg = json!({"rules": [{"workflow": "review", "keywords": ["cr", "review"]}], "fallback": "standard"});
        assert_eq!(match_auto_workflow("create a crud endpoint", &cfg), "standard");
        assert_eq!(match_auto_workflow("帮我 preview 一下", &cfg), "standard");
        assert_eq!(match_auto_workflow("帮我 CR 一下", &cfg), "review");
        assert_eq!(match_auto_workflow("please review this PR", &cfg), "review");
        // default config still includes CR as a review keyword
        let defaults = default_auto_workflow_config();
        assert_eq!(match_auto_workflow("帮我CR一下这个分支", &defaults), "review");
    }

    #[test]
    fn ops_inspection_prompt_auto_routes_to_reviewer_only_lane() {
        // PUCK-6: "巡检…region-a和region-b集群的连接数" must hit rule 1 (review), not fall back to standard.
        assert_eq!(nw(None, OPS_PROMPT), "review");
        assert_eq!(nw(Some("auto"), OPS_PROMPT), "review");
        let cfg = default_auto_workflow_config();
        assert_eq!(cfg["rules"].as_array().map(|a| a.len()), Some(5), "keep the 5 ordered auto rules");
        let detail = match_auto_workflow_detail(OPS_PROMPT, &cfg);
        assert_eq!(detail["workflow"], "review");
        assert_eq!(detail["matchedRule"], 0);
        assert_eq!(detail["matchedKeyword"], "巡检");
        assert_eq!(detail["fallbackUsed"], false);
        for prompt in ["帮我做一次运维巡检", "对 region-a 集群做健康巡检", "监控巡检一下这些服务", "数据巡检：订单量对账"] {
            assert_eq!(nw(None, prompt), "review", "inspection prompt should route to review: {prompt}");
        }
        // Existing review detection is unchanged.
        assert_eq!(nw(None, "帮我CR一下demo-api的fix/demo-branch 这个分支"), "review");
        assert_eq!(nw(None, "帮我检查代码质量"), "standard");
    }

    #[test]
    fn is_inspection_task_matches_ops_inspection_but_not_generic_check_or_code_review() {
        assert!(is_inspection_task(&json!({"prompt": OPS_PROMPT})));
        assert!(is_inspection_task(&json!({"prompt": "帮我做一次健康巡检，看下 region-b 集群"})));
        assert!(is_inspection_task(&json!({"prompt": "运维巡检：核心服务连接数"})));
        assert!(is_inspection_task(&json!({"prompt": "监控巡检这些服务的连接数"})));
        // Ordinary code/doc review and generic "检查" wording are NOT ops inspection.
        assert!(!is_inspection_task(&json!({"prompt": "帮我CR一下demo-api的fix/demo-branch 这个分支"})));
        assert!(!is_inspection_task(&json!({"prompt": "帮我检查代码质量并评审这个方案"})));
        assert!(!is_inspection_task(&json!({"prompt": "预检一下这个分支"})));
        assert!(!is_inspection_task(&json!({})));
        assert!(!is_inspection_task(&json!({"prompt": ""})));
    }

    #[test]
    fn reviewer_only_prompt_adds_inspection_guidance_only_for_inspection_tasks() {
        let insp = json!({"code": "PUCK-6", "prompt": OPS_PROMPT, "workspace": "/tmp/puck-6"});
        let p = reviewer_only_prompt(&insp, "【补充上下文】仅允许只读查询");
        assert!(p.contains(OPS_PROMPT), "inspection prompt keeps the user request");
        assert!(p.contains("【补充上下文】仅允许只读查询"), "inspection prompt keeps context");
        for needle in [
            "运维巡检", "监控数据核查", "Prometheus", "监控平台 API", "监控工具", "数据源",
            "查询方法", "交叉核对", "严禁编造", "巡检时间", "证据", "review-report.md", "CSV",
            "≤ 250 字", "VERDICT: PASS", "VERDICT: FAIL", "没有 Builder / Tester / E2E",
        ] {
            assert!(p.contains(needle), "inspection prompt should contain {needle:?}");
        }
        // A normal code-review prompt keeps the original review-only instructions, untouched.
        let review = json!({"code": "PUCK-2", "prompt": "帮我CR一下demo-api的fix/demo-branch 这个分支", "workspace": "/tmp/puck-2"});
        assert!(!is_inspection_task(&review));
        let rp = reviewer_only_prompt(&review, "");
        assert!(rp.contains("本次任务的唯一执行者是 Reviewer：请独立评审工作区中已有的代码/文档/方案"));
        assert!(rp.contains("结论先行（通过 / 需修改）"));
        assert!(rp.contains("review-report.md"));
        assert!(rp.contains("VERDICT: PASS 或 VERDICT: FAIL"));
        for needle in ["巡检", "Prometheus", "监控平台 API", "监控数据核查", "CSV", "没有 Builder / Tester / E2E"] {
            assert!(!rp.contains(needle), "ordinary code review must not get inspection wording: {needle:?}");
        }
    }

    #[test]
    fn tester_prompt_honours_human_e2e_waiver() {
        let waived = json!({"code": "PUCK-6", "prompt": "巡检一下连接数", "workspace": "/tmp/puck-6-no-ws", "workflow": "standard", "e2e_waived": 1, "e2e_waiver_reason": "这个任务不需要e2e"});
        let p = tester_prompt(&waived, 0, &[], None, "", "");
        assert!(p.contains("用户已豁免 E2E 验收"), "waived prompt must tell Tester E2E is exempt");
        assert!(p.contains("不要因缺少 E2E 报告判 FAIL"));
        assert!(!p.contains("端到端验证硬性要求"), "must not demand E2E report when waived");
        let normal = json!({"code": "PUCK-7", "prompt": "实现功能", "workspace": "/tmp/puck-7-no-ws", "workflow": "standard", "e2e_waived": 0});
        let pn = tester_prompt(&normal, 0, &[], None, "", "");
        assert!(pn.contains("端到端验证硬性要求"));
        assert!(!pn.contains("用户已豁免 E2E 验收"));
    }

    #[test]
    fn inspection_keyword_does_not_steal_clear_development_requests() {
        // "巡检" is broad; a prompt that also asks to build/fix something must still go dev.
        assert_eq!(nw(None, "开发一个巡检工具页面，展示集群连接数"), "dev");
        assert_eq!(nw(None, "帮我修复巡检脚本的 bug"), "dev");
        // Pure inspection still routes to the Reviewer-only lane.
        assert_eq!(nw(None, OPS_PROMPT), "review");
        assert_eq!(nw(None, "帮我做一次运维巡检"), "review");
        // Reopened inspection report keeps the inspection/MCP instructions (not generic CR).
        let insp = json!({"code": "PUCK-6", "prompt": OPS_PROMPT, "workspace": "/tmp/puck-6"});
        let rp = reviewer_only_rework_prompt(&insp, "请补 region-b 的连接数明细", "");
        assert!(rp.contains("运维巡检") && rp.contains("Prometheus") && rp.contains("监控平台 API"));
        assert!(rp.contains("请补 region-b 的连接数明细"));
        assert!(rp.contains("review-report.md"));
    }

    #[test]
    fn auto_detect_routes_high_precision_diagnosis_phrases_to_diagnose() {
        let cfg = default_auto_workflow_config();
        let rules = cfg["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 5);
        // Order: review(0) -> diagnose(1) -> dev(2) -> answer(3) -> doc(4).
        // Diagnose comes before dev so "查一下这个 bug 的根因" is a diagnosis, but an
        // explicit dev action ("修复", "开发", "实现", "写代码"…) skips the diagnose rule
        // and still hits dev. Ops keywords live in the doc rule (after dev) so clear dev
        // intent still keeps dev.
        let diag = rules.iter().position(|r| r["workflow"] == json!("diagnose")).expect("diagnose rule");
        assert_eq!(diag, 1);
        let kws = rules[diag]["keywords"].as_array().unwrap();
        for kw in ["根因", "根因分析", "定位原因", "定位一下", "问题定位", "排查一下", "排查原因", "查一下原因", "查清原因", "原因分析", "故障分析", "先定位", "只查不改", "诊断一下"] {
            assert!(kws.iter().any(|k| k == kw), "diagnose rule missing keyword {kw:?}");
        }
        // Bare 定位 / 排查 / 为什么 / 修复 alone must not be diagnose keywords.
        for bare in ["定位", "排查", "为什么", "修复"] {
            assert!(!kws.iter().any(|k| k == bare), "bare {bare:?} must not be a diagnose keyword");
        }
        for p in [
            "帮我做一下根因分析",
            "定位原因：订单接口偶发 500",
            "帮我定位一下这个接口超时的问题",
            "问题定位：首页白屏",
            "排查一下订单量突降的原因",
            "排查原因，先别改代码",
            "帮忙查一下原因",
            "查清原因后再决定",
            "原因分析：连接数突增",
            "故障分析：支付回调丢失",
            "先定位，别改代码",
            "只查不改，帮我看看这个服务",
            "诊断一下这个服务为什么变慢",
        ] {
            assert_eq!(nw(None, p), "diagnose", "prompt={p}");
        }
        // Clear development intent still wins over a diagnose phrase / generic dev nouns.
        assert_eq!(nw(None, "开发一个定位功能页面"), "dev");
        assert_eq!(nw(None, "修复排查脚本的 bug"), "dev");
        assert_eq!(nw(None, "写代码实现根因分析工具"), "dev");
        // Diagnose wins over a bare "bug" noun when the user only asks to investigate.
        assert_eq!(nw(None, "查一下这个 bug 的根因"), "diagnose");
        assert_eq!(nw(None, "排查一下这个 bug，先别修复"), "diagnose");
        assert_eq!(nw(None, "排查一下这个 bug 然后修复"), "dev");
        // Existing lanes are untouched: review inspection, answer, doc, standard.
        assert_eq!(nw(None, OPS_PROMPT), "review");
        assert_eq!(nw(None, "解释一下为什么会有这个问题"), "answer");
        assert_eq!(nw(None, "帮我写一份复盘报告"), "doc");
        assert_eq!(nw(None, "帮我看看这个页面"), "standard");
    }

    #[test]
    fn investigation_prompt_falls_back_to_diagnose_without_review_hijack() {
        let cfg = default_auto_workflow_config();
        // A signed file URL in the prompt contains "X-Amz-Credential"; the ASCII `cr` keyword
        // is word-bounded, so it must NOT hijack this into the review lane.
        let prompt = "![截图](https://files.example.com/bucket/report.png?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date=20261229T072717Z&X-Amz-SignedHeaders=host&X-Amz-Expires=300&X-Amz-Credential=EXAMPLEKEY%2F20261229%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Signature=abcdef) 同步的数据量这两天跌没了，查一下什么情况";
        let detail = match_auto_workflow_detail(prompt, &cfg);
        assert_eq!(detail["workflow"], "diagnose");
        assert_eq!(detail["matchedRule"], 1);
        assert_eq!(detail["matchedKeyword"], "什么情况");
        assert_eq!(detail["fallbackUsed"], false);
        assert_eq!(nw(None, prompt), "diagnose");
        for p in [
            "数据量突然跌没了，怎么回事",
            "接口超时了，看看什么原因",
            "麻烦帮我排查这个服务为什么变慢",
            "排查问题：应用中心同步数据跌零",
        ] {
            assert_eq!(nw(None, p), "diagnose", "prompt={p}");
        }
        // Precision guards preserved: bare 排查 remains out of the keyword list, and clear
        // dev/answer/doc phrasing does not get hijacked by the new investigation phrases.
        let kws = cfg["rules"][1]["keywords"].as_array().unwrap();
        assert!(!kws.iter().any(|k| k == "排查"), "bare 排查 must stay out of the keyword list");
        assert_ne!(nw(None, "写一个排查脚本"), "diagnose");
        assert_eq!(nw(None, "解释一下为什么会有这个问题"), "answer");
        assert_eq!(nw(None, "帮我写一份复盘报告"), "doc");
    }

    #[test]
    fn builder_diagnose_prompt_enforces_read_only_and_report_contracts() {
        let task = json!({"code": "PUCK-31", "prompt": "订单接口偶尔 500，帮我查一下根因，先别改代码", "workspace": "/tmp/puck-31"});
        let p = builder_diagnose_prompt(&task, "【补充上下文】只读环境");
        for needle in [
            "只查不改", "repos/**", "开始前后比对工作树与 HEAD", "commit / checkout / apply", "stash",
            "diagnosis.md", "diagnosis.json", "diagnosis/evidence/", "diagnosis/scratch/", "PLAN.md",
            "located", "suspected", "not_located", "need_info", "NEEDS_USER:", "confidence", "category",
            "excluded", "repro", "openQuestions", "≤ 250 字", "**结论**", "**要点**", "**风险 / 待确认**",
            "PUCK-31", "订单接口偶尔 500，帮我查一下根因，先别改代码", "/tmp/puck-31", "【补充上下文】只读环境",
        ] {
            assert!(p.contains(needle), "diagnose prompt missing {needle:?}");
        }
        assert!(p.contains(r#""version":1"#));
        assert!(p.contains(r#""status":"located|suspected|not_located|need_info""#));
        assert!(p.contains(r#""fix":{"needed":true"#));
        assert!(!p.contains("VERDICT:"), "builder diagnose prompt must not ask for a VERDICT line");
        assert!(p.contains("不要输出 VERDICT"));
    }

    #[test]
    fn reviewer_diagnosis_prompt_reviews_evidence_chain_and_requires_verdict() {
        let task = json!({"code": "PUCK-31", "prompt": "订单接口 500，查一下根因", "workspace": "/tmp/puck-31"});
        let prev = format!("上次意见：证据链不完整。{}", "x".repeat(3000));
        let p = reviewer_diagnosis_prompt(&task, 1, Some(&prev), "【上下文】只读");
        for needle in [
            "只做独立复核", "不要重新做一遍调查", "只读", "diagnosis.md", "diagnosis.json", "repos/**",
            "located", "suspected", "not_located", "无证据写 `located` 必须 FAIL", "excluded",
            "复现", "修复建议", "VERDICT: PASS", "VERDICT: FAIL", "第 2 轮", "上次复核意见",
            "PUCK-31", "/tmp/puck-31", "【上下文】只读",
        ] {
            assert!(p.contains(needle), "reviewer diagnosis prompt missing {needle:?}");
        }
        // Previous opinion is capped at 2500 chars.
        assert!(!p.contains(&"x".repeat(2501)), "previous review must be truncated to 2500 chars");
        // First round: no previous-opinion block, verdict contract still present.
        let p0 = reviewer_diagnosis_prompt(&task, 0, None, "");
        assert!(!p0.contains("上次复核意见"));
        assert!(p0.contains("VERDICT: PASS") && p0.contains("VERDICT: FAIL"));
    }

    #[test]
    fn builder_fix_prompt_uses_confirmed_diagnosis_and_scopes_the_fix() {
        let task = json!({"code": "PUCK-31", "prompt": "订单接口 500，先定位", "workspace": "/tmp/puck-31"});
        let p = builder_fix_prompt(&task, "根因：连接池未释放（repos/a.go:12）", "需要跟进修复，只改最小范围", "【上下文】用户已确认");
        for needle in [
            "根因已定位", "用户确认需要修复", "不要重新走 PLAN.md / 方案确认", "最小、范围受控",
            "根因：连接池未释放（repos/a.go:12）", "需要跟进修复，只改最小范围",
            "puck.verify.json", "E2E", "不得修改 `diagnosis.md` 的既有结论", "NEEDS_USER:", "≤ 250 字",
            "**结论**", "**要点**", "**风险 / 待确认**", "PUCK-31", "订单接口 500，先定位", "/tmp/puck-31", "【上下文】用户已确认",
        ] {
            assert!(p.contains(needle), "fix prompt missing {needle:?}");
        }
        assert!(!p.contains("VERDICT:"), "builder fix prompt must not ask for a VERDICT line");
        assert!(p.contains("不要输出 VERDICT"));
    }

    #[test]
    fn diagnose_cannot_use_the_e2e_waiver_in_tester_prompt() {
        let waived = json!({"code": "PUCK-31", "prompt": "查一下根因", "workspace": "/tmp/puck-31-no-ws", "workflow": "diagnose", "e2e_waived": 1, "e2e_waiver_reason": "这个任务不需要e2e"});
        let p = tester_prompt(&waived, 0, &[], None, "", "");
        assert!(p.contains("端到端验证硬性要求"), "diagnose Tester must keep the E2E contract");
        assert!(!p.contains("用户已豁免 E2E 验收"), "diagnose must not receive the waiver hint");
        // standard still honours the recorded human waiver.
        let std = json!({"code": "PUCK-6", "prompt": "巡检一下连接数", "workspace": "/tmp/puck-6-no-ws", "workflow": "standard", "e2e_waived": 1, "e2e_waiver_reason": "这个任务不需要e2e"});
        let ps = tester_prompt(&std, 0, &[], None, "", "");
        assert!(ps.contains("用户已豁免 E2E 验收"));
        assert!(!ps.contains("端到端验证硬性要求"));
    }

    #[test]
    fn doc_lane_merges_docs_and_one_off_ops_without_tester() {
        let list = workflows_json();
        let ids: Vec<&str> = list.iter().filter_map(|w| w["id"].as_str()).collect();
        assert!(!ids.contains(&"ops_write"), "ops_write must be merged into doc, not a separate workflow");
        let doc = list.iter().find(|w| w["id"] == json!("doc")).expect("doc workflow");
        assert_eq!(doc["name"], json!("文档 / 方案 / 操作（Builder → Reviewer）"));
        assert_eq!(doc["roles"], json!(["builder", "reviewer"]));
        assert_eq!(doc["steps"], json!(["Builder 产出 / 执行", "Reviewer 审核 / 复核", "返工（如需）", "交付签收"]));
        let stages = doc["stages"].as_array().unwrap();
        assert_eq!(stages[0]["title"], json!("Builder 产出 / 执行"));
        assert_eq!(stages[0]["role"], json!("builder"));
        assert_eq!(stages[1]["title"], json!("Reviewer 审核 / 复核"));
        assert_eq!(stages[1]["role"], json!("reviewer"));
        assert!(!doc.to_string().contains("\"tester\""), "doc lane default stages must not include Tester");
        let auto = list.iter().find(|w| w["id"] == json!("auto")).unwrap();
        let desc = auto["desc"].as_str().unwrap();
        assert!(desc.contains("6 类") && desc.contains("文档·方案·操作 doc"), "auto desc: {desc}");
    }

    #[test]
    fn doc_lane_keyword_fallback_routes_ops_and_docs_and_guards_readonly_queries() {
        // Closing a monitor ticket is ops work → merged doc lane.
        let ops_prompt = "https://monitor.example.com/work-orders/1182162 把这个 demo-service 的工单关掉，之前处理过类似工单，你可以参考现有流程";
        assert_eq!(nw(None, ops_prompt), "doc");
        assert_eq!(nw(None, "帮我重启一下 monitor-mcp 服务"), "doc");
        assert_eq!(nw(None, "清理一下 demo-service 的过期数据"), "doc");
        // Docs / plans stay in the same lane.
        assert_eq!(nw(None, "帮我写一份复盘报告"), "doc");
        assert_eq!(nw(None, "整理一份方案"), "doc");
        // Clear dev intent still wins (dev rule comes before doc).
        assert_eq!(nw(None, "修复工单页面的 bug"), "dev");
        // Read-only inspection still wins (review rule comes first).
        assert_eq!(nw(None, "运维巡检一下工单服务"), "review");
        // F1 guard: read-only ticket queries must NOT be routed to the doc lane's ops keywords
        // by the keyword fallback (the semantic classifier already returns review for these).
        assert_eq!(nw(None, "查一下工单 1182162 现在是什么状态"), "answer");
        assert_ne!(nw(None, "帮我看一下这个工单的进度"), "doc");
        // A normal doc keyword is not an ops keyword, so read-only wording doesn't skip it.
        assert_eq!(nw(None, "帮我查看一下这份文档并给建议"), "doc");
        // A read-only phrasing plus a write verb is still an ops operation in the doc lane.
        assert_eq!(nw(None, "先查一下这个工单，然后关掉它"), "doc");
        // The guard also protects a customized doc rule that uses a broad keyword like 工单.
        let broad = json!({"rules": [{"workflow": "doc", "keywords": ["工单"]}], "fallback": "standard"});
        assert_eq!(match_auto_workflow("查一下工单 1182162 现在是什么状态", &broad), "standard");
        assert_eq!(match_auto_workflow("把这个工单关掉", &broad), "doc");
        let detail = match_auto_workflow_detail(ops_prompt, &default_auto_workflow_config());
        assert_eq!(detail["workflow"], "doc");
        assert_eq!(detail["fallbackUsed"], false);
        // All ops keywords used in the default config live in OPS_ACTION_KEYWORDS.
        let cfg = default_auto_workflow_config();
        let doc_rule = cfg["rules"].as_array().unwrap().iter().find(|r| r["workflow"] == json!("doc")).unwrap();
        let kws: Vec<&str> = doc_rule["keywords"].as_array().unwrap().iter().filter_map(|k| k.as_str()).collect();
        for k in super::OPS_ACTION_KEYWORDS { assert!(kws.contains(k), "doc rule missing ops keyword {k:?}"); }
    }

    #[test]
    fn doc_lane_builder_and_reviewer_prompts_cover_both_docs_and_ops_readback() {
        let task = json!({"code": "PUCK-27", "prompt": "把这个 demo-service 工单关掉", "workspace": "/tmp/puck-27", "workflow": "doc"});
        let b = builder_doc_ops_prompt(&task, "", "【上下文】只读复核用");
        for needle in [
            "文档 / 方案 / 操作", "A. 文档 / 方案 / 报告", "B. 运维 / 平台操作", "实际执行操作",
            "回读真实状态", "evidence/", "answer.md", "不要修改 `repos/`", "不需要创建 `puck.verify.json`",
            "NEEDS_USER:", "PUCK-27", "/tmp/puck-27",
        ] {
            assert!(b.contains(needle), "doc/ops builder prompt missing {needle:?}");
        }
        let r = reviewer_doc_ops_prompt(&task, 0, &["answer.md".to_string(), "evidence/ticket.json".to_string()], None, "", "【上下文】只读复核用");
        for needle in [
            "文档 / 方案 / 操作", "A. 文档 / 方案 / 报告", "B. 运维 / 平台操作", "独立确认操作是否真实生效",
            "只读查询", "只读复核", "不要修改交付物", "VERDICT: PASS", "VERDICT: FAIL", "evidence/",
            "verification/review.md", "answer.md", "evidence/ticket.json", "PUCK-27", "/tmp/puck-27", "【上下文】只读复核用",
        ] {
            assert!(r.contains(needle), "doc/ops reviewer prompt missing {needle:?}");
        }
        assert!(!r.contains("【开发任务审核要求】"), "doc lane review must not use the code-review prompt");
        let r2 = reviewer_doc_ops_prompt(&task, 1, &[], Some("工单仍是 PROCESSING，未关闭"), "", "");
        assert!(r2.contains("第 2 轮复审") && r2.contains("工单仍是 PROCESSING"), "previous feedback must be carried into re-review");
        // The same unified prompt also serves a normal document task.
        let doc = json!({"code": "PUCK-19", "prompt": "写一份鉴权方案", "workspace": "/tmp/puck-19", "workflow": "doc"});
        let db = builder_doc_ops_prompt(&doc, "", "");
        assert!(db.contains("文档 / 方案 / 报告") && db.contains("PUCK-19"));
    }
}

/// Ops-inspection vocabulary used to choose the inspection-specific Reviewer prompt.
/// Deliberately narrow: generic words like "检查" / "排查" alone never classify a task as
/// ops inspection (e.g. "检查代码质量" stays an ordinary code-review task).
const INSPECTION_KEYWORDS: [&str; 5] = ["巡检", "运维巡检", "健康巡检", "监控巡检", "数据巡检"];

/// Whether the user's prompt asks for an ops / monitoring inspection (运维巡检、健康巡检、
/// 监控数据巡检等). Only looks at `task.prompt`: a plain code review ("CR 一下分支") is false.
pub fn is_inspection_task(task: &Value) -> bool {
    let prompt = task.get("prompt").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
    INSPECTION_KEYWORDS.iter().any(|kw| prompt.contains(kw))
}

/// Reviewer-only lane for ops-inspection tasks: the sole Reviewer actually queries the
/// monitoring / data sources (no Builder / Tester / E2E), cross-checks evidence and writes the
/// complete inspection report to `review-report.md`.
const INSPECTION_REVIEWER_INSTRUCTIONS: &str = "本次任务的唯一执行者是 Reviewer，但这不是代码评审，而是一次运维巡检 / 监控数据核查：请直接使用平台已配置的 MCP 与监控工具（如 Prometheus、监控平台 API 等，以当前环境实际可用的工具为准）真实查询数据并完成巡检，不要只给方法或建议，也不要等待 Builder / Tester / E2E（本工作流没有这些阶段）。\n要求：\n1. 先拆解用户委托中的服务、集群（如 region-a / region-b）、指标（如连接数）与时间范围，再探测可用的数据源与查询方式并取数；\n2. 所有数据必须来自真实工具查询，严禁编造、估算或补全查不到的数据；查不到就明确写「未取到」，并说明已尝试的数据源与原因；\n3. 关键数据要交叉核对：至少用两个来源 / 口径互验，或同一指标的明细与汇总对账；不一致时如实说明差异、可能原因与采用口径；\n4. 把完整巡检报告写入工作区根目录 `review-report.md`（这是本次任务的交付物，必须实际落盘，不是修改被评审对象）：包含巡检时间（含时区）、巡检范围、数据源与查询方法、逐项结果（对象 / 集群 / 指标 / 当前值 / 阈值或基线 / 是否异常）、数据证据（来源、查询语句或接口、查询时间、原始结果摘要）、异常项与风险、结论与建议；需要时另存明细 CSV 到工作区（如 inspection-details.csv）；报告末尾单独一行写 VERDICT: PASS 或 VERDICT: FAIL（巡检完成、结论有据为 PASS；关键数据缺失或发现需立即处理的严重异常为 FAIL，并写清原因）；\n5. 本任务没有 Builder / Tester / E2E 验证阶段：不要等待或模拟它们，不要写 puck.verify.json 或 verification/**，不要调用 puck-verify，也不要修改用户委托指定的目标代码 / 配置；\n6. 最终回复只写面向用户的简洁结构化交付摘要（≤ 250 字，Markdown）：**结论**：一句话说明巡检结果（正常 / 发现异常及最关键一项）；**要点**：2–4 条 `- ` 列表（最关键的数据与发现，含服务 / 集群 / 指标）；**风险 / 待确认**：0–2 条 `- ` 列表（没有就写「无」）。不要重复罗列文件名或交付文件清单，不要贴大段报告或原始数据；\n7. 最终单独一行给出 VERDICT: PASS 或 VERDICT: FAIL（平台据此判定门禁，这一行会从用户可见摘要中移除）。";

pub fn reviewer_only_prompt(task: &Value, context: &str) -> String {
    if is_inspection_task(task) {
        return format!("{}{}\n\n{}", task_header(task), ctx_block(context), INSPECTION_REVIEWER_INSTRUCTIONS);
    }
    format!("{}\n\n{}本次任务的唯一执行者是 Reviewer：请独立评审工作区中已有的代码/文档/方案（用户委托里指定的范围优先）。\n要求：\n1. 先阅读相关文件（可只读运行命令/测试，不要修改被评审的交付物）；\n2. 把完整评审报告写入工作区根目录 `review-report.md`（这是本次任务的交付物，不是修改被评审对象）：结论先行（通过 / 需修改），按严重程度列出阻断问题（位置、原因、建议改法），再列非阻断建议与已核实结论；报告末尾单独一行写 VERDICT: PASS 或 VERDICT: FAIL；\n3. 最终回复只写面向用户的简洁结构化交付摘要（≤ 250 字，Markdown）：**结论**：一句话（通过 / 需修改及原因）；**要点**：2–4 条 `- ` 列表（最关键的阻断问题或建议）；**风险 / 待确认**：0–2 条 `- ` 列表（没有就写「无」）。不要重复罗列文件名或交付文件清单，不要贴大段报告；\n4. 最终单独一行给出 VERDICT: PASS 或 VERDICT: FAIL（平台据此判定门禁，这一行会从用户可见摘要中移除）。", task_header(task), ctx_block(context))
}

/// Review-only rework after the user returned the review task with feedback.
pub fn reviewer_only_rework_prompt(task: &Value, feedback: &str, context: &str) -> String {
    let fb: String = feedback.chars().take(2400).collect();
    if is_inspection_task(task) {
        return format!("{}{}\n\n【用户退回巡检报告的修改要求】\n{}\n\n请按反馈重新完成巡检并更新工作区根目录 `review-report.md`（完整巡检报告，末尾保留 VERDICT: PASS / FAIL 行）；最终回复只写 ≤ 250 字结构化交付摘要（**结论** / **要点** / **风险 / 待确认**），再单独一行给出 VERDICT: PASS 或 VERDICT: FAIL。\n\n{}", task_header(task), ctx_block(context), fb, INSPECTION_REVIEWER_INSTRUCTIONS);
    }
    format!("{}\n\n{}【评审修订】用户退回了上次评审并给出反馈：\n{}\n\n请按反馈重新评审并更新工作区根目录 `review-report.md`（完整报告，末尾保留 VERDICT: PASS / FAIL 行）；最终回复只写 ≤ 250 字结构化交付摘要（**结论** / **要点** / **风险 / 待确认**），再单独一行给出 VERDICT: PASS 或 VERDICT: FAIL。", task_header(task), ctx_block(context), fb)
}

/// dev workflow · requirement alignment stage: read the request + materials and write a
/// one-page, user-confirmable REQUIREMENTS.md (no design / implementation yet). The engine
/// validates this doc and then blocks on the `requirement_confirm` human gate.
pub fn builder_align_prompt(task: &Value, context: &str) -> String {
    format!("{}\n\n{}【工作流：开发 · 需求对齐阶段】本轮只做需求对齐：先读用户委托、方案文档、工作区与 repos/ 下的仓库，再写工作区根目录 REQUIREMENTS.md（中文，一页，≤80 行 / 4000 字）。本轮不写 PLAN.md、不写实现代码、不做技术设计；以本阶段说明为准，不要直接开始实现。\n必须按以下 7 节写（标题保留关键词）：\n1. 目标复述 —— 用自己的话复述用户要什么，并引用用户原话 / 文档来源；\n2. 交付面（逐仓库）—— Markdown 表格：仓库 | 改什么 | 不改什么。工作区 repos/ 下的每个仓库都要点名，不涉及的也写「不改」+ 原因；\n3. 关键行为场景（逐条按这个验收）—— 表格：# | 前置状态 → 操作 | 期望结果 | 依据。涉及开关 / 条件 / 状态的，必须列出状态迁移场景（例如首次、存量、关闭后重开、重复操作、开关关闭时是否 no-op），包括反例；\n4. 验收标准 —— 逐条 AC-1 …，每条写清可观察的期望结果和来源（用户原话 / 文档 § / 确认答复）；\n5. 默认假设 —— 你准备默认怎么做的假设，用户不反对就按它做；\n6. 这次不做；\n7. 需要你确认 —— 最多 5 个，每个给推荐选项；没有就写「无」。\n写法：业务语言，不写函数名 / 类名 / 技术路径；能确定的不问，把默认假设摆出来让用户改；只有会影响实现方向或验收口径的问题才放进第 7 节。\n写完后系统会校验并把对齐单交给用户确认；用户确认前不会进入方案和实现。最终用 2–4 行说明最需要用户确认的是什么。", task_header(task), ctx_block(context))
}

/// dev workflow · requirement alignment revision: from platform validation issues or the
/// user's revision feedback at the requirement-confirm gate. Updates REQUIREMENTS.md only.
pub fn builder_align_fix_prompt(task: &Value, feedback: &str, context: &str) -> String {
    format!("任务 {} 的 REQUIREMENTS.md（需求对齐单）需要修订：\n{}\n\n请只更新工作区根目录 REQUIREMENTS.md（不写 PLAN.md、不写实现），保留仍然有效的内容，按 7 节结构补齐：目标复述 / 交付面（逐仓库） / 关键行为场景 / 验收标准（AC-1…） / 默认假设 / 这次不做 / 需要你确认（≤5 个，没有写「无」）。\n若这是用户在需求确认门提出的意见：把用户确认的口径写进对应场景行与 AC，并自查同类场景和否定边界（用户只举了一个例子，也要把同类情况列全）。\n改完用 2–4 行说明改了什么。\n\n{}{}", task.get("code").and_then(|v| v.as_str()).unwrap_or(""), feedback.chars().take(3200).collect::<String>(), task_header(task), ctx_block(context))
}

pub fn builder_plan_prompt(task: &Value, context: &str) -> String {
    format!("{}\n\n{}【工作流：开发 · 方案阶段】先读工作区根目录 REQUIREMENTS.md（用户确认过的需求基线）——它是本任务的需求基线。本轮只做方案，不要写最终业务代码/交付物。请先在当前工作区根目录写 PLAN.md（中文）并作为本轮最终回复，内容包含：目标与范围、验收标准、技术方案与关键设计、文件/改动清单、风险与待确认项。\n【需求基线对齐】PLAN.md 必须逐条覆盖 REQUIREMENTS.md 的 AC 编号（AC-1…）与关键行为场景；不要另起一套 AC 编号，不要改变已确认的口径；确需调整的写在「修订记录」并说明依据。\n【待确认项硬性要求】PLAN.md 必须单独设一个「待确认项」小节：逐条列出需要用户拍板/确认的问题（编号列表，每条写清要确认什么、默认建议是什么）；确实没有时在该小节写「无」。不要把需要用户决策的问题藏在普通风险描述里。方案会先由 Reviewer 审核：不通过（FAIL）会退回你修订，不会打扰用户；只有 Reviewer 审核 PASS 后，系统才检查该小节：只要有待确认项，就停在「方案确认（你）」人工门把清单交用户确认，确认后才进入开发；没有待确认项则自动通过。因此不要替用户假设已确认，也无需为此输出 NEEDS_USER（只有完全无法开始写方案时才输出 NEEDS_USER）。", task_header(task), ctx_block(context))
}

pub fn builder_plan_fix_prompt(task: &Value, feedback: &str, context: &str) -> String {
    format!("任务 {} 的方案未通过审核。请根据以下审核意见修订 PLAN.md（只修方案，不写业务实现；确保仍逐条对齐 REQUIREMENTS.md 的 AC 编号与行为场景），并同步更新「待确认项」小节（确实没有就写「无」；有需要用户拍板的问题就逐条列清），完成后用 2–4 行说明改了什么。\n\n审核意见：\n{}\n\n{}{}", task.get("code").and_then(|v| v.as_str()).unwrap_or(""), feedback, task_header(task), ctx_block(context))
}

pub fn reviewer_plan_prompt(task: &Value, round: i64, prev: Option<&str>, context: &str) -> String {
    let p = prev.filter(|x| !x.is_empty()).map(|x| format!("\n上次方案审核结论（已让 Builder 修订，这是复核）：\n{}\n", x.chars().take(1800).collect::<String>())).unwrap_or_default();
    format!("{}\n\n{}【工作流：开发 · 方案审核阶段】请只审核工作区中的 PLAN.md（本轮还没有业务实现代码）：目标是否对齐用户委托、验收标准是否清晰、方案是否可行、范围/风险是否说明。不要修改 PLAN.md。\n【需求基线核对（必须）】先读工作区根目录 REQUIREMENTS.md（用户确认过的需求对齐单），逐条核对 PLAN.md 是否覆盖其中每个 AC 编号（AC-1…）与关键行为场景；涉及开关/条件/状态的，检查是否列出状态迁移与边界（首次、存量、关闭后重开、重复操作、开关关闭 no-op 等）——缺失或不可验证即 VERDICT: FAIL。PLAN.md 另起 AC 编号、改变已确认口径或与 REQUIREMENTS.md 冲突，也必须 FAIL。\n【待确认项与审核顺序】请检查 PLAN.md 是否单独设有「待确认项」小节并逐条列清需要用户拍板的问题（没有则写「无」）。审核不通过（VERDICT: FAIL）会先退回 Builder 修订，不会进入人工门；只有你给出 PASS 后，若 PLAN.md 仍有待确认项，系统才会进入「方案确认（你）」人工门交用户确认。若存在需要用户确认的范围/口径/分支/风险问题，请在审核结论中明确点名（即使你给出 PASS，系统也会在审核通过后进入人工门）；不要把它们当成无需确认的普通建议。\n{}\n{}请给出审核结论（通过/需修改 + 具体问题）并单独一行 VERDICT: PASS 或 VERDICT: FAIL。", task_header(task), if round > 0 { format!("这是第 {} 轮方案复核。", round + 1) } else { String::new() }, p, ctx_block(context))
}

pub fn builder_implement_prompt(task: &Value, context: &str) -> String {
    format!("{}\n\n{}【工作流：开发 · 实现阶段】先读 REQUIREMENTS.md（用户确认的需求基线）与 PLAN.md。方案已通过审核（见工作区 PLAN.md）。现在按 PLAN.md 与用户委托真正实现：直接在工作区写代码/改文件并验证可运行/可测试，产出实际交付物；不要只写方案。不得擅自改变 REQUIREMENTS.md 中已确认的 AC / 场景口径；确有冲突或缺口，用 NEEDS_USER 问清后再做。**E2E 准备**：若交付包含可运行的服务/网页/CLI/代码仓库，先 `./puck-verify scan` 自行分析需要哪些服务/依赖，在工作区根目录提供 `puck.verify.json`（真实 services 或 Docker Compose 闭环；前端用仓库自身 dev/build/start 的真实页面，可只 mock 后端接口），并写 `verification/e2e/ENVIRONMENT.md`（环境分析/启动方式/测试数据隔离），让 Tester 能执行真实交互验收（只跑单测不够）。完成后用不超过 250 字的中文写结构化交付摘要（Markdown）：**结论**：一句话说明完成了什么、结果如何；**要点**：2–4 条 `- ` 列表（关键改动、如何验证）；**风险 / 待确认**：0–2 条 `- ` 列表（没有就写「无」）。不要复述任务标题，不要罗列文件名或交付文件清单（平台用附件卡展示），不要贴代码块或 JSON（交付要求所需的 ```puck-deliverables 块除外）。", task_header(task), ctx_block(context))
}

// ---------------------------------------------------------------------------
// doc lane (merged 文档 / 方案 / 操作): produce a doc/plan OR execute a one-off
// ops/platform operation and prove the result. Same shape: Builder → Reviewer,
// no Tester / E2E by default. The prompt branches on the user's actual intent.
// ---------------------------------------------------------------------------
/// `doc` lane · Builder: the lane covers document / plan deliverables and one-off
/// ops / platform write operations — the structure is identical (Builder produces →
/// Reviewer verifies → deliver). The prompt branches on the user's actual intent so the
/// ops case still actually executes the operation and reads the target state back.
pub fn builder_doc_ops_prompt(task: &Value, _instructions: &str, context: &str) -> String {
    format!(
        r#"{header}

{ctx}

【工作流：文档 / 方案 / 操作 · Builder 产出 / 执行】
本工作流用于文档 / 方案类交付，以及一次性运维 / 平台操作。请按用户委托的实际内容选择做法：
A. 文档 / 方案 / 报告：直接产出完整、可打开的文件（通常为 Markdown），写清结论、要点 / 依据、风险与待确认；不要写业务代码。
B. 运维 / 平台操作（如关闭工单、重启服务、清理数据等）：实际执行操作，不要只交方案或脚本；只操作委托范围内的对象，不碰无关资源，不做未要求的破坏性操作；操作后必须独立回读真实状态确认结果（工单 / 任务详情、服务 / 资源状态、日志等）；`answer.md` 写清 **结论**、**要点**（操作对象、步骤 / 命令 / 接口、回读结果）、**风险 / 待确认**，原始回读放 `evidence/`、脚本放 `scripts/`；需要凭证时只用环境中已有的并脱敏。
通用：
- 不要修改 `repos/` 下的代码仓库（若委托实际要改代码，应由 dev 工作流处理）。
- 本流程默认不启用 Tester / E2E：不需要创建 `puck.verify.json` / `verification/report.json`，也不需要运行 `./puck-verify`。
- 若操作失败 / 目标未达成，如实说明失败原因与已做操作，不要编造成功；确实缺少关键信息时，在最后单独一行输出 `NEEDS_USER: <只问一个最关键的问题>`。

{contract}"#,
        header = task_header(task), ctx = ctx_block(context), contract = BUILDER_CONTRACT
    )
}

/// `doc` lane · Reviewer: audit a doc/plan deliverable OR independently read back the
/// actual state of an ops operation (not just trust Builder's summary). Read-only; only
/// `verification/review.md` may be written.
pub fn reviewer_doc_ops_prompt(task: &Value, round: i64, files: &[String], previous: Option<&str>, _instructions: &str, context: &str) -> String {
    let file_list = if files.is_empty() { "（请自行查看工作区中的交付物与证据）".to_string() } else { files.join("、") };
    let prev = previous.filter(|p| !p.is_empty()).map(|p| format!("\n上次审核未通过的记录（已交给 Builder 修订 / 重试，这是复审）：\n{}\n", p.chars().take(2500).collect::<String>())).unwrap_or_default();
    let recheck = if round > 0 { format!("\n\n这是第 {} 轮复审。", round + 1) } else { String::new() };
    format!(
        r#"{recheck}

{header}
{ctx}

【工作流：文档 / 方案 / 操作 · Reviewer 审核 / 复核】
请先判断本次交付类型，再按对应标准独立审核：
A. 文档 / 方案 / 报告：对照用户委托逐项核对——是否完整覆盖要求；事实、数据、引用是否自洽可核实；文件是否真实存在、可打开、无占位符 / 空壳；结构、逻辑与可读性；风险、假设与残余问题是否说明。只有存在导致交付不合格的阻断问题才 FAIL。
B. 运维 / 平台操作：不要只根据 Builder 的说明或工作区文件就通过，必须独立确认操作是否真实生效：对照用户委托核对操作对象、目标状态与范围是否正确；尽量独立回读实际系统（只读查询：工单 / 任务详情、服务 / 资源状态、日志、接口等）；无法回读时明确说明，并检查 Builder 的原始证据（`evidence/` 下的回读 JSON / 日志）是否充分、与结论一致；检查是否超出委托范围、影响无关对象、是否说明风险 / 回滚。目标未达成、证据不足或操作有意外副作用 → VERDICT: FAIL；已达成且有可核验证据 → VERDICT: PASS。
当前工作区交付文件：{files}
只读复核：不要执行写操作，不要修改交付物；需要留档时只写 `verification/review.md`。用中文先给结论，再列阻断问题与建议。
{prev}
{verdict}
请开始审核 / 复核。"#,
        recheck = recheck, header = task_header(task), ctx = ctx_block(context), files = file_list,
        prev = prev, verdict = VERDICT_CONTRACT
    )
}

/// Machine-readable `diagnosis.json` contract (the exact fields the platform / UI reads).
const DIAGNOSIS_JSON_SCHEMA: &str = r#"{"version":1,"status":"located|suspected|not_located|need_info","summary":"一句话结论","rootCause":"根因/疑似根因（not_located/need_info 可为空字符串）","confidence":"high|medium|low","category":"code_defect|config|data|environment|usage|external|unknown","impact":"影响范围","evidence":[{"kind":"code|log|metric|repro|doc|other","ref":"repos/.../a.go:123 或 diagnosis/evidence/x.log 或查询语句","note":"证明什么"}],"excluded":[{"hypothesis":"...","reason":"..."}],"repro":{"possible":true,"steps":["..."]},"fix":{"needed":true,"proposal":"...","scope":["..."],"risks":["..."],"regression":["..."]},"openQuestions":["..."]}"#;

/// diagnose lane · Builder diagnosis stage: read-only investigation, deliver
/// `diagnosis.md` + `diagnosis.json` and never touch `repos/**` or enter implementation.
pub fn builder_diagnose_prompt(task: &Value, context: &str) -> String {
    format!(
        r#"{header}

{ctx}

【工作流：问题定位 · 只查不改（Builder 诊断阶段）】
本轮只做只读定位与根因分析，交付诊断报告；不要进入实现、不要修复、不要写方案。

【只读硬约束（平台会校验）】
- 禁止改动 `repos/**`：不得修改、新增、删除其中任何文件，也不得切换分支或改动 HEAD。平台会在本阶段开始前后比对工作树与 HEAD，发现改动该阶段直接失败。
- 禁止任何会写仓库的 git 操作（commit / checkout / apply / stash / reset / merge / pull 等）；不要改业务代码、配置或数据。
- 本轮只允许写当前工作区根目录的 `diagnosis.md`、`diagnosis.json` 和 `diagnosis/**`：证据原件放 `diagnosis/evidence/`，复现用的临时文件放 `diagnosis/scratch/`。不要写 PLAN.md，不要写其他交付物。
- 只读运行命令时也要避免在 `repos/**` 产生缓存/临时文件：例如 `PYTHONDONTWRITEBYTECODE=1`、把输出重定向到 `diagnosis/`；不要运行会写仓库的安装/构建/测试命令（如需运行，先确认不会落盘到 `repos/**`）。平台会对比 `repos/**` 的工作树与未跟踪文件，出现任何变化该阶段直接失败。

【必须落盘的两个文件】
1. `diagnosis.md`（给人看）：结论、状态、置信度、影响范围、证据链、排除的假设、复现方式、修复建议 / 风险 / 回归点、待确认项。
2. `diagnosis.json`（机读；必须是合法 JSON，字段严格如下，除注明外全部必填）：
{schema}

【状态语义（必须如实填写）】
- `located`：证据充分，已确认根因；
- `suspected`：有证据指向，但尚未完全确认；
- `not_located`：查过但无法定位；
- `need_info`：缺少关键信息，无法继续；此时最终回复单独一行输出 `NEEDS_USER: <只问一个最关键的问题>`，可停下等待用户回答。
- `located` / `suspected` 的 `evidence` 至少 1 条，且每条必须有具体 `ref`；没有证据不得写 `located`。
- 证据原件保存在 `diagnosis/evidence/`；`code` 类 ref 必须精确到 `文件:行`（如 `repos/demo-api/internal/x.go:123`）；`log` / 查询类 ref 要写清时间与查询条件；`repro` 要写可执行命令与结果。
- `fix` 写清是否真的需要修复（`needed`）、建议方案（`proposal`）、范围（`scope`）、风险（`risks`）与回归点（`regression`）；`openQuestions` 列出仍需用户确认的问题。

【最终回复】只写 ≤ 250 字中文结构化摘要（Markdown）：**结论**：一句话；**要点**：2–4 条 `- ` 列表（最关键证据与发现）；**风险 / 待确认**：0–2 条 `- ` 列表（没有写「无」）。不要输出 VERDICT 判定行，不要贴大段日志或 JSON。"#,
        header = task_header(task), ctx = ctx_block(context), schema = DIAGNOSIS_JSON_SCHEMA
    )
}

/// diagnose lane · Reviewer: independently re-check the evidence chain (not redo the
/// investigation), read-only, verdict PASS / FAIL on its own final line.
pub fn reviewer_diagnosis_prompt(task: &Value, round: i64, previous: Option<&str>, context: &str) -> String {
    let prev = previous.filter(|p| !p.is_empty()).map(|p| format!("\n上次复核意见（已交给 Builder 修订，这是复审）：\n{}\n", p.chars().take(2500).collect::<String>())).unwrap_or_default();
    let recheck = if round > 0 { format!("这是第 {} 轮结论复核。\n\n", round + 1) } else { String::new() };
    format!(
        r#"{recheck}{header}

{ctx}

【工作流：问题定位 · 结论复核（Reviewer）】
只做独立复核，不要重新做一遍调查；你只审证据链，不要修改任何文件。

【只读硬约束】
- 只读：不得修改 `diagnosis.md`、`diagnosis.json`、`diagnosis/**` 与 `repos/**`，也不要执行 commit / checkout / apply 等写操作；复核意见只写在最终回复里。
- 只读运行命令时同样避免在 `repos/**` 产生缓存/临时文件（不要运行会写仓库的构建/安装命令）；平台会对比 `repos/**` 工作树与未跟踪文件。
- 阅读工作区根目录的 `diagnosis.md`、`diagnosis.json` 与 `diagnosis/evidence/**`，并按需查看报告引用的 `repos/**` 相关代码与证据。

【复核重点】
1. 结论状态与证据强度是否匹配：`located` 是否真被证据支持；`suspected` / `not_located` 是否诚实说明了限制与未确认点。诚实的 `suspected` / `not_located` 也可 PASS；但无证据写 `located` 必须 FAIL。
2. 证据链是否成立：证据是否真实可追溯（`code` 精确到文件:行；`log` / 查询有时间与条件；`repro` 有命令与结果），是否足以支撑结论。
3. 排除的假设（`excluded`）是否成立，理由是否充分，是否漏掉明显更可能的解释。
4. 复现是否真实可执行（或报告是否如实说明无法复现）。
5. 修复建议是否对准根因（`fix` 的 proposal / scope / risks / regression 是否合理、不扩大范围）。
6. 是否遵守只读（`repos/**` 有无改动、是否越界写了不该写的文件）。

【结论要求】
- 最终回复必须单独一行给出 `VERDICT: PASS` 或 `VERDICT: FAIL`（这一行会从用户可见摘要中移除）。
- FAIL 必须具体到证据 / 结论 / 位置（文件、字段、证据名或代码行），说明为什么不能通过、需要补什么；不能只说「证据不足」。
- PASS 也要简述你核实了哪些证据、是否仍有非阻断保留。

{prev}
{verdict}
请开始复核。"#,
        recheck = recheck, header = task_header(task), ctx = ctx_block(context), prev = prev, verdict = VERDICT_CONTRACT
    )
}

/// diagnose lane · Builder fix stage: the root cause was located and the user confirmed a
/// fix is needed. Implement the minimal, scoped fix from the diagnosis report; no plan
/// round, no rewriting the diagnosis conclusion.
pub fn builder_fix_prompt(task: &Value, diagnosis_excerpt: &str, decision: &str, context: &str) -> String {
    let diagnosis = if diagnosis_excerpt.trim().is_empty() { "（未提供摘要，请读取工作区根目录 diagnosis.md / diagnosis.json）" } else { diagnosis_excerpt.trim() };
    let decision = if decision.trim().is_empty() { "（用户已确认需要修复）" } else { decision.trim() };
    format!(
        r#"{header}

{ctx}

【工作流：问题定位 · 修复实现（Builder）】
根因已定位，并经用户确认需要修复。本轮直接按诊断报告做修复实现，不要重新走 PLAN.md / 方案确认流程。

【用户确认修复的答复（原始）】
{decision}

【诊断报告摘要】
{diagnosis}

【执行要求】
- 以诊断报告的根因与修复建议为准，做**最小、范围受控**的修复：只改与根因直接相关的代码/配置，不顺手重构无关内容，不扩大范围。
- 补回归测试并实际运行验证（相关单测 / 集成 / 静态检查等）；若交付包含可运行的服务、网页或 CLI，准备 `puck.verify.json` 与 `verification/e2e/` 的真实 E2E 用例和环境说明，供 Tester 回归验收（Tester 会按真实 E2E 门禁验收，不能只写单测）。
- 不得修改 `diagnosis.md` 的既有结论；如实现中发现诊断有偏差，在最终交付摘要中说明偏差即可，不要改写原结论。
- 若实现中发现诊断不成立、证据矛盾，或实际修复范围明显超出诊断结论：先停下，不要盲目修，并在最终回复单独一行输出 `NEEDS_USER: <说明矛盾点与需要用户确认的问题>`。
- 最终回复只写 ≤ 250 字中文结构化交付摘要（Markdown）：**结论**：一句话；**要点**：2–4 条 `- ` 列表（关键改动、如何验证）；**风险 / 待确认**：0–2 条 `- ` 列表（没有写「无」）。不要输出 VERDICT 判定行，不要贴代码块或 JSON（交付要求所需的 ```puck-deliverables 块除外）。"#,
        header = task_header(task), ctx = ctx_block(context), diagnosis = diagnosis, decision = decision
    )
}
