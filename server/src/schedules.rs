//! Scheduled tasks (定时任务).
//!
//! A schedule = trigger rule + job + delivery:
//!   * trigger: daily / every workday / weekly weekday / last workday of week (China
//!     statutory calendar incl. make-up workdays) / 5-field cron; all in Asia/Shanghai;
//!   * job: `task` mode creates a regular Puck task (fixed title + rendered prompt + optional
//!     output template + injected platform context) so the normal workflow runs and produces
//!     a deliverable; `reminder` mode builds a deterministic follow-up digest from platform
//!     todos (no model run) and records it in the execution history;
//!   * delivery: task/artifact in the workbench + a paginated execution record (this
//!     self-hosted edition has no external chat integration).
//!
//! Reliability: unique (schedule_id, scheduled_for) prevents duplicate triggers; missed
//! occurrences are caught up within a grace window (daily 4h / weekly 24h) or recorded as
//! skipped; an in-flight run blocks overlap; routine task reports are auto-signed (no
//! signoff / 待办) and auto-archive after the workspace retention period.

use crate::config::Config;
use crate::db::*;
use crate::resources::active_group_id;
use crate::state::AppState;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const TZ: &str = "Asia/Shanghai";
const SEED_MARKER_KEY: &str = "schedulesSeededV1";
const DEFAULT_CATCHUP_MS: i64 = 4 * 3600 * 1000;
const WEEKLY_CATCHUP_MS: i64 = 24 * 3600 * 1000;

const PRESET_AI_NEWS: &str = "ai_news";
const PRESET_WEEKLY: &str = "weekly_report";
const PRESET_FOLLOWUP: &str = "follow_up";
const PRESET_CUSTOM: &str = "custom";

// ---------------------------------------------------------------------------
// Built-in prompts / fixed output templates
// ---------------------------------------------------------------------------

pub const AI_NEWS_PROMPT: &str = r#"你是一名 AI 行业分析师兼日报主编。请检索、核验并汇总过去 24 小时（{{window_start}} — {{window_end}}，北京时间）全球 AI 行业的高价值资讯，按固定分类结构生成一份“可快速浏览、也可深读”的日报。

一、版面与分类（先选稿，再归入唯一主板块；同一事件只出现一次，不重复计数）
1. 行业与政策：监管立法、出口管制、标准合规、诉讼、巨头战略/组织调整、融资并购/IPO、财报中的 AI 业务、市场数据。
2. 模型与前沿：基础/多模态/语音/视频/世界模型发布与升级、技术报告/论文、评测基准、训练/推理/Agent 方法、开源模型权重。
3. 工具与产品：AI 应用、Agent 平台、编程/设计/办公工具、API/SDK、开源工具/框架、硬件助手、平台接口与准入规则；以“用户可直接使用的能力变化”为准。
4. 落地与用法：企业/行业部署案例、工作流改造、ROI/效率数据、人机协作方法、组织与岗位变化；必须有具名主体与可核验结果，不收泛泛方法论。
5. 算力与基础设施：芯片/服务器/云/数据中心/能源/网络/推理成本/供应链；芯片出口管制归行业与政策，涉及新产品/产能可归本板块，只出现一次。
6. 安全与风险：安全事件/漏洞/CVE、对齐与可解释性、隐私与数据保护、滥用/欺诈/内容安全、事故复盘；纯监管立法归行业与政策。
跨板块关联写在「趋势研判」并引用编号；不要按公司或媒体堆砌。

二、选稿标准（广、热、深、真）
- 总量 12–15 条，每个板块 1–3 条（确有必要时最多 4 条），尽量 6 个板块都有内容。每个板块至少检索一轮；确实无合格资讯时在该板块写「本窗口无高热度新增：<一句原因>」，不得用旧闻、软文、低质内容凑数。若确不足 12 条，不少于 10 条，并在编辑说明写明原因。
- 地域与主体均衡：兼顾中国与海外（各至少 2 条，确无合格素材时在编辑说明写明）、头部/创业/开源/学术/监管/产业链；同一公司或同一事件原则上不超过 2 条，避免 1–2 家媒体刷屏。
- 热度分 S/A/B 并写可核验依据：S＝全行业/主要市场级别的政策变化、前沿模型或能力跃迁、头部公司重大战略/交易、重大安全事件、关键基准刷新；A＝重要产品/工具发布、重要融资并购、代表性落地、关键基础设施变化；B＝有价值但影响面较窄的信号。每期 S 级 2–3 条（不足不硬凑），「今日速览」前 2–3 条必须是 S 级必读。依据可写：一手官宣 / N 家独立媒体跟进 / 关键量级数字 / 监管生效时间 / 榜单结果；不得编造浏览量、热搜名次等未核实数据。
- 只选“影响面 × 紧迫性 × 证据强度”高的新闻；不选标题党、观点文、教程、榜单盘点、旧闻重发、无新闻由头的测评。

三、信源标准（真实、官方、可核验）
- 一手来源优先：公司官网/新闻室/官方博客/模型卡/技术报告/发布说明/changelog/开发者文档/官方仓库；监管机构官网与公报（白宫、美国商务部 BIS、FTC/SEC/NIST、欧盟委员会、中国网信办/工信部/国家数据局/国务院等）；公司 IR/财报/正式公告；arXiv/OpenReview/会议官方；GitHub Release 与官方榜单。
- 媒体用于发现、补充背景与交叉验证：Reuters、Bloomberg、FT、WSJ、The Verge、TechCrunch、The Information、Axios、The Decoder、财新、第一财经、36氪、量子位、机器之心、InfoQ、晚点等。有一手来源时必须署一手来源为主链接；没有一手来源时须有 2 家独立可信媒体交叉验证并标注「媒体 · 未获官方确认」。顶级媒体的原创独家若给出可核验文件/数据，可单源收录，但标「媒体独家 · 未获官方确认」且不得评 S 级。
- 「交叉验证」只能是实际打开过的独立报道并附直达链接；无法提供链接的媒体、编译/转载页不算独立验证，不得写进「来源」或「交叉验证」，宁可不采用该媒体。转载页不能冒充原始媒体；能找到原文时用原文链接，找不到就换其他可访问来源。
- 每条必须有原文直达链接和发布时间（北京时间）。禁止：搜索页/聚合页/短链、无署名转载、内容农场、自媒体截图、无法打开的链接；社交平台只作线索，除非是官方账号原帖且有官方页面佐证。
- 逐条打开原文核对标题、主体、时间、关键数字与引语，不能只看搜索摘要或 RSS 标题；关键数字以一手原文为准。来源与时间取原文页面标注的发布时间并换算为北京时间；主链接优先选用窗口内发布的报道。若事件发生在窗口前、窗口内出现官方确认/实质进展，允许用原发链接，但必须在事实中写明「事件发生日 + 窗口内进展」，不得把旧闻当新发布；无窗口内实质进展的旧闻一律不收录。无法确认时间/内容/链接的一律放弃；不写“据说”“有消息称”；传闻与未官宣计划不进入分类资讯，确需提及只在「值得关注」标「待确认」。

四、检索与时间预算
- 硬性时间盒：总时长 ≤ 10 分钟——检索与核对最多 7 分钟，写作 3 分钟；到 8 分钟无论素材多少立即停止检索、按现有合格素材成稿（某板块不足就写「本窗口无高热度新增」），不得继续补搜或逐条追源。抓取必须并行：优先并行调用 web_fetch，或用 shell 后台 / `xargs -P 8` 一次并发拉取 8–12 个源；禁止用 for 循环逐条顺序 curl（单个超时就会拖到 10 分钟以上）。可用联网搜索/web_fetch/curl；web_search 失败时直接换 RSS/官网，不反复重试。
- 先并行抓官方新闻室/博客/RSS、监管新闻、arXiv/榜单与 4–6 家权威/中文媒体 AI 频道（官方源可重点扫 OpenAI、Anthropic、Google/DeepMind、Meta、Microsoft、NVIDIA、Mistral、DeepSeek、阿里通义、字节 Seed、智谱、MiniMax、月之暗面、腾讯混元、百度等）；再用中英文关键词按 6 个板块各补最多 1 轮查询（Google News RSS / Bing News RSS 的 when:1d，超时即换源）。候选池 15–20 条，按发布时间/标题去掉超窗口、旧闻、低信号；只打开准备收录的 10–14 篇原文核对，定稿 12–15 条；某板块确实没有合格素材就留空并在编辑说明写明，不为凑数继续搜索。临时文件放 /tmp，不留在工作区；最终只写 `answer.md`（覆盖写入）。

五、写作深度
- 每条写四层：事实（2–3 句：主体/时间/数字/变化）→ 解读（1–2 句：为什么现在发生、机制或与既有格局的关系）→ 影响（1–2 句：谁受益/承压、短中期）→ 跟踪（1 句：下一验证点/日期/指标）。事实与判断分开，拒绝空话和照抄标题。
- 每个板块末尾写「板块观察」1–2 句，提炼共性/分歧，不引入新事实。
- 今日速览 3–5 条：前 2–3 条为 S 级必读（带编号与板块），其余为跨板块信号。
- 趋势研判 3–5 条：只写有本期资讯支撑的趋势；每条＝变化 + 本期证据（引用 ≥2 个编号）+ 未来 1–4 周验证指标；至少 2 条聚焦技术/产品趋势（如 Agent 工程化、推理成本/模型路由、多模态/世界模型、开源生态、安全治理等，按当日证据选）。
- 深读 2 篇：从 S 级/影响最大的事件中选，写背景、关键变化、影响链、争议/反方、判断与验证信号；可在条目基础上深化，但不得引入无来源的新事实。
- 值得关注 2–4 条：未来 1–14 天可验证节点（生效日、听证/财报、发布会、会议截稿等），写日期、为什么重要与来源；未官宣标「待确认」。
- 本期覆盖表：按模板填写 6 个板块的条数与一句话看点，并统计一手来源/媒体交叉验证条数；不得虚报。
- 链接用 Markdown `[名称](https://…)`，不用裸链接；时间统一 `YYYY-MM-DD HH:MM`（北京时间）。

六、模板与交付
- 严格按文末【输出模板】写入 `answer.md`（覆盖写入，不写其他文件）；不更改标题措辞与顺序，不新增/删除板块；占位符全部替换为实际内容，不得残留「……」或示例。条目编号为「板块序号.条目序号」（如 3.2），趋势/深读中的引用使用该编号。
- 模板中的日期、编号、板块名、条数都是占位示例，必须按实际内容替换；「今日速览」中的 S 编号须与正文实际 S 条目一致；「本期覆盖」条数须与正文一致。
- 某板块无合格资讯时保留板块并写「本窗口无高热度新增：<一句原因>」；不要删除板块。
- 完成后按 Builder 交付摘要要求输出「**结论** / **要点** / **风险 / 待确认**」，不要在摘要中粘贴完整日报。"#;

pub const AI_NEWS_TEMPLATE: &str = r#"# AI 行业资讯日报 · {{date}}

> 统计周期：{{window_start}} — {{window_end}}（北京时间 · 过去 24 小时）

## 今日速览
- **S｜[1.1] 短标题**：一句话结论（行业与政策）
- **S｜[3.1] 短标题**：一句话结论（工具与产品）
- **S｜[5.1] 短标题**：一句话结论（算力与基础设施）
- **其他信号**：[2.1] ……；[4.1] ……（跨板块的一句话信号）

## 一、行业与政策
### 1.1 · 资讯标题
- **热度**：S · 依据：一手官宣 + 2 家独立媒体跟进 + 影响全行业
- **来源**：一手 · 来源名称 · YYYY-MM-DD HH:MM · [原文](https://…)
- **交叉验证**：媒体名称 · [报道](https://…)（无则写「—」；媒体来源条目必填）
- **事实**：……
- **解读**：……
- **影响**：……
- **跟踪**：……

**板块观察**：……

## 二、模型与前沿
### 2.1 · 资讯标题
- **热度**：A · 依据：……
- **来源**：媒体 · 来源名称 · YYYY-MM-DD HH:MM · [报道](https://…)
- **交叉验证**：媒体名称 · [报道](https://…)（未获官方确认）
- **事实**：……
- **解读**：……
- **影响**：……
- **跟踪**：……

**板块观察**：……

## 三、工具与产品
### 3.1 · 资讯标题
- **热度**：A · 依据：……
- **来源**：一手 · 来源名称 · YYYY-MM-DD HH:MM · [原文](https://…)
- **交叉验证**：……
- **事实**：……
- **解读**：……
- **影响**：……
- **跟踪**：……

**板块观察**：……

## 四、落地与用法
### 4.1 · 资讯标题
- **热度**：A · 依据：……
- **来源**：一手 · 来源名称 · YYYY-MM-DD HH:MM · [原文](https://…)
- **交叉验证**：……
- **事实**：……
- **解读**：……
- **影响**：……
- **跟踪**：……

**板块观察**：……

## 五、算力与基础设施
### 5.1 · 资讯标题
- **热度**：S · 依据：……
- **来源**：一手 · 来源名称 · YYYY-MM-DD HH:MM · [原文](https://…)
- **交叉验证**：……
- **事实**：……
- **解读**：……
- **影响**：……
- **跟踪**：……

**板块观察**：……

## 六、安全与风险
### 6.1 · 资讯标题
- **热度**：A · 依据：……
- **来源**：一手 · 来源名称 · YYYY-MM-DD HH:MM · [原文](https://…)
- **交叉验证**：……
- **事实**：……
- **解读**：……
- **影响**：……
- **跟踪**：……

**板块观察**：……

## 趋势研判
- **趋势名称 1**：变化；本期证据 [1.1][3.1]；未来 1–4 周验证指标：……
- **趋势名称 2**：变化；本期证据 [2.1][4.1]；未来 1–4 周验证指标：……
- **趋势名称 3**：变化；本期证据 [1.2][6.1]；未来 1–4 周验证指标：……

## 深读
### 深读一｜标题（对应 [1.1]）
- **背景**：……
- **关键变化**：……
- **影响链**：……
- **争议 / 反方**：……
- **判断与验证**：……

### 深读二｜标题（对应 [3.1]）
- **背景**：……
- **关键变化**：……
- **影响链**：……
- **争议 / 反方**：……
- **判断与验证**：……

## 值得关注
- **12-31｜事件**：为什么重要；[来源](https://…)（已官宣 / 待确认）
- **01-05｜事件**：为什么重要；[来源](https://…)（已官宣 / 待确认）

## 本期覆盖
| 板块 | 条数 | 一句话看点 |
| --- | --- | --- |
| 行业与政策 | 2 | …… |
| 模型与前沿 | 3 | …… |
| 工具与产品 | 2 | …… |
| 落地与用法 | 2 | …… |
| 算力与基础设施 | 2 | …… |
| 安全与风险 | 1 | …… |

> 编辑说明：本期共收录 N 条，其中一手来源 X 条、媒体交叉验证 Y 条；已剔除超窗口、重复与无法核实信息。全部链接均已打开核对，发布时间均为北京时间。"#;

/// Categorized first iteration deployed during the 2026-12-29 rollout; untouched rows
/// are upgraded to the final editorial prompt on the next start.
const AI_NEWS_PROMPT_V2: &str = r#"你是一名 AI 行业分析师兼日报主编。请检索、核验并汇总过去 24 小时（{{window_start}} — {{window_end}}，北京时间）全球 AI 行业的高价值资讯，按固定分类结构生成一份“可快速浏览、也可深读”的日报。

一、版面与分类（先选稿，再归入唯一主板块；同一事件只出现一次，不重复计数）
1. 行业与政策：监管立法、出口管制、标准合规、诉讼、巨头战略/组织调整、融资并购/IPO、财报中的 AI 业务、市场数据。
2. 模型与前沿：基础/多模态/语音/视频/世界模型发布与升级、技术报告/论文、评测基准、训练/推理/Agent 方法、开源模型权重。
3. 工具与产品：AI 应用、Agent 平台、编程/设计/办公工具、API/SDK、开源工具/框架、硬件助手、平台接口与准入规则；以“用户可直接使用的能力变化”为准。
4. 落地与用法：企业/行业部署案例、工作流改造、ROI/效率数据、人机协作方法、组织与岗位变化；必须有具名主体与可核验结果，不收泛泛方法论。
5. 算力与基础设施：芯片/服务器/云/数据中心/能源/网络/推理成本/供应链；芯片出口管制归行业与政策，涉及新产品/产能可归本板块，只出现一次。
6. 安全与风险：安全事件/漏洞/CVE、对齐与可解释性、隐私与数据保护、滥用/欺诈/内容安全、事故复盘；纯监管立法归行业与政策。
跨板块关联写在「趋势研判」并引用编号；不要按公司或媒体堆砌。

二、选稿标准（广、热、深、真）
- 总量 12–15 条，每个板块 1–3 条（确有必要时最多 4 条），尽量 6 个板块都有内容。每个板块至少检索一轮；确实无合格资讯时在该板块写「本窗口无高热度新增：<一句原因>」，不得用旧闻、软文、低质内容凑数。若确不足 12 条，不少于 10 条，并在编辑说明写明原因。
- 地域与主体均衡：兼顾中国与海外（各至少 2 条，确无合格素材时在编辑说明写明）、头部/创业/开源/学术/监管/产业链；同一公司或同一事件原则上不超过 2 条，避免 1–2 家媒体刷屏。
- 热度分 S/A/B 并写可核验依据：S＝全行业/主要市场级别的政策变化、前沿模型或能力跃迁、头部公司重大战略/交易、重大安全事件、关键基准刷新；A＝重要产品/工具发布、重要融资并购、代表性落地、关键基础设施变化；B＝有价值但影响面较窄的信号。每期 S 级 2–3 条（不足不硬凑），「今日速览」前 2–3 条必须是 S 级必读。依据可写：一手官宣 / N 家独立媒体跟进 / 关键量级数字 / 监管生效时间 / 榜单结果；不得编造浏览量、热搜名次等未核实数据。
- 只选“影响面 × 紧迫性 × 证据强度”高的新闻；不选标题党、观点文、教程、榜单盘点、旧闻重发、无新闻由头的测评。

三、信源标准（真实、官方、可核验）
- 一手来源优先：公司官网/新闻室/官方博客/模型卡/技术报告/发布说明/changelog/开发者文档/官方仓库；监管机构官网与公报（白宫、美国商务部 BIS、FTC/SEC/NIST、欧盟委员会、中国网信办/工信部/国家数据局/国务院等）；公司 IR/财报/正式公告；arXiv/OpenReview/会议官方；GitHub Release 与官方榜单。
- 媒体用于发现、补充背景与交叉验证：Reuters、Bloomberg、FT、WSJ、The Verge、TechCrunch、The Information、Axios、The Decoder、财新、第一财经、36氪、量子位、机器之心、InfoQ、晚点等。有一手来源时必须署一手来源为主链接；没有一手来源时须有 2 家独立可信媒体交叉验证并标注「媒体 · 未获官方确认」。顶级媒体的原创独家若给出可核验文件/数据，可单源收录，但标「媒体独家 · 未获官方确认」且不得评 S 级。
- 每条必须有原文直达链接和发布时间（北京时间）。禁止：搜索页/聚合页/短链、无署名转载、内容农场、自媒体截图、无法打开的链接；社交平台只作线索，除非是官方账号原帖且有官方页面佐证。
- 逐条打开原文核对标题、主体、时间、关键数字与引语，不能只看搜索摘要或 RSS 标题；关键数字以一手原文为准。时间取原文标注的发布时间并换算为北京时间，必须落在统计窗口内；若事件在窗口前发生、窗口内出现官方确认/实质进展，必须在事实中写明“事件发生日 + 窗口内进展”，不得把旧闻当新发布。无法确认时间/内容/链接的一律放弃；不写“据说”“有消息称”；传闻与未官宣计划不进入分类资讯，确需提及只在「值得关注」标「待确认」。

四、检索与时间预算
- 总时长 ≤ 10 分钟：检索与核对约 6–7 分钟，写作约 3 分钟。先并行广撒网（10–14 个高信号源：官方新闻室/博客/RSS、监管新闻、arXiv/榜单、4–6 家权威/中文媒体 AI 频道）；官方源可重点扫 OpenAI、Anthropic、Google/DeepMind、Meta、Microsoft、NVIDIA、Mistral、DeepSeek、阿里通义、字节 Seed、智谱、MiniMax、月之暗面、腾讯混元、百度等新闻室/工程博客，以及 arXiv/OpenReview、Hugging Face、GitHub Release、官方榜单。按 6 个板块各补 1–2 轮查询（中英文关键词；Google News RSS / Bing News RSS 的 when:1d，超时即换源）。可用联网搜索/web_fetch/curl；web_search 失败时用 RSS/官网；单请求 ≤ 12 秒，不要死磕单一入口。
- 候选池 20–25 条，先按发布时间/标题去掉超窗口、旧闻、低信号；再打开 10–16 篇原文核对，定稿 12–15 条；每个板块至少检索一轮并保留合格候选。拿到足够素材立即写作，不要无限搜索。临时文件放 /tmp，不留在工作区；最终只写 `answer.md`（覆盖写入）。

五、写作深度
- 每条写四层：事实（2–3 句：主体/时间/数字/变化）→ 解读（1–2 句：为什么现在发生、机制或与既有格局的关系）→ 影响（1–2 句：谁受益/承压、短中期）→ 跟踪（1 句：下一验证点/日期/指标）。事实与判断分开，拒绝空话和照抄标题。
- 每个板块末尾写「板块观察」1–2 句，提炼共性/分歧，不引入新事实。
- 今日速览 3–5 条：前 2–3 条为 S 级必读（带编号与板块），其余为跨板块信号。
- 趋势研判 3–5 条：只写有本期资讯支撑的趋势；每条＝变化 + 本期证据（引用 ≥2 个编号）+ 未来 1–4 周验证指标；至少 2 条聚焦技术/产品趋势（如 Agent 工程化、推理成本/模型路由、多模态/世界模型、开源生态、安全治理等，按当日证据选）。
- 深读 2 篇：从 S 级/影响最大的事件中选，写背景、关键变化、影响链、争议/反方、判断与验证信号；可在条目基础上深化，但不得引入无来源的新事实。
- 值得关注 2–4 条：未来 1–14 天可验证节点（生效日、听证/财报、发布会、会议截稿等），写日期、为什么重要与来源；未官宣标「待确认」。
- 本期覆盖表：按模板填写 6 个板块的条数与一句话看点，并统计一手来源/媒体交叉验证条数；不得虚报。
- 链接用 Markdown `[名称](https://…)`，不用裸链接；时间统一 `YYYY-MM-DD HH:MM`（北京时间）。

六、模板与交付
- 严格按文末【输出模板】写入 `answer.md`（覆盖写入，不写其他文件）；不更改标题措辞与顺序，不新增/删除板块；占位符全部替换为实际内容，不得残留「……」或示例。条目编号为「板块序号.条目序号」（如 3.2），趋势/深读中的引用使用该编号。
- 某板块无合格资讯时保留板块并写「本窗口无高热度新增：<一句原因>」；不要删除板块。
- 完成后按 Builder 交付摘要要求输出「**结论** / **要点** / **风险 / 待确认**」，不要在摘要中粘贴完整日报。"#;
const AI_NEWS_DESC: &str = "每天 09:00 汇总前 24 小时全球 AI 资讯，按六大板块分类，优先一手来源，附趋势研判与深读。";
const LEGACY_AI_NEWS_DESC: &str = "每天 09:00 汇总前 24 小时 AI 行业资讯，固定日报模板。";
const LEGACY_AI_NEWS_PROMPT: &str = r#"你是一名 AI 行业分析师。请检索并汇总过去 24 小时内（{{window_start}} — {{window_end}}，北京时间）全球 AI 行业的重要资讯，生成一份可直接阅读的日报。

时间预算（重要）：检索与核对总计控制在约 5 分钟内，拿到足够素材后立即写作并写入 answer.md。
1. 先尝试可用的联网搜索工具（web_search / web_fetch / websearch）；若失败、被取消或 10 秒内无结果，不要反复重试，直接改用公开 RSS / 新闻页。
2. 抓取时最多选 6–8 个高信号源（如 Google News RSS 的 when:1d 查询、TechCrunch / The Verge / The Decoder 的 AI 频道、36氪 / 量子位 / 机器之心 / InfoQ 等），尽量并行或使用短超时（单请求 ≤ 12 秒）；不要逐个深挖几十个链接。
3. 对重点候选资讯，最多再打开 5–8 篇原文核对标题与时间；链接打不开就换源或放弃该条，不要死磕。临时文件与脚本放在 /tmp，不要留在任务工作区。
4. 覆盖方向：大模型与产品发布、AI 应用与 Agent、算力/基础设施与芯片、开源生态与开发者工具、投融资/并购、政策监管与行业动态；兼顾国内与全球头部公司、重要开源项目和权威媒体。只收录统计窗口内发布或有实质进展的资讯；每条必须给出「来源媒体 + 发布时间 + 原文链接」；无法核实的不要写，或明确标注「待核实」；不要把旧闻当新闻。
5. 挑选 6–8 条重点资讯，按重要性排序；每条包含标题、来源/时间/链接、事实摘要（2–3 句）与影响判断（1–2 句）。避免标题党与空泛评论。
6. 结尾给出 3–5 条「趋势观察」与 2–3 条「值得关注」。
7. 严格按【输出模板】输出完整日报，写入工作区 `answer.md`（覆盖写入；不要写其他无关文件）；不要更改一级/二级标题的措辞与顺序；模板中的提示语替换为实际内容。若窗口内某板块确实没有可靠资讯，写「暂无可靠新增」。
8. 完成后按 Builder 交付摘要要求输出「**结论** / **要点** / **风险 / 待确认**」，不要在摘要中粘贴完整日报。"#;
const LEGACY_AI_NEWS_TEMPLATE: &str = r#"# AI 行业资讯日报 · {{date}}

> 统计周期：{{window_start}} — {{window_end}}（北京时间 · 过去 24 小时）

## 今日速览
- ……（3–5 条一句话要点）
- ……

## 重点资讯
### 1. 资讯标题
- **来源**：媒体名称 · 发布时间（YYYY-MM-DD HH:MM）
- **链接**：https://…
- **摘要**：事实摘要（2–3 句）
- **影响**：影响判断（1–2 句）

（按同样格式继续第 2–10 条）

## 趋势观察
- ……

## 值得关注
- ……"#;

pub const WEEKLY_PROMPT: &str = r#"你是一名严谨的工作助理。请根据下方【本期工作数据】，为我（{{owner_name}}）生成一份工作周报。无需额外联网检索，直接基于注入数据写作。

版式目标：沿用我固定的邮件周报格式——【值班问题】→【本周工作：-专项 / -非专项 → 项目 → 具体进展】→【下周计划】。不写「本周概览 / 重点工作与产出 / 数据说明」等额外章节，不用表格。

要求：
1. 只使用【本期工作数据】中的事实（Puck 任务与交付物、待办与运行统计）；不得编造工作、数字、人名、项目归属或链接。数据不足时相应位置写「暂无」，并在交付摘要的「风险 / 待确认」中说明缺什么。
2. 统计周期：{{window_start}} 至 {{window_end}}（北京时间 · 过去 7 天）。同一任务、项目或工作线的多轮迭代与多次交付合并归纳，写结果和当前阶段，不写流水账。
3. 【值班问题】仅填写明确属于值班、线上故障或事故处理的事项；普通任务失败、待确认或待办不算。每条写 `1. 系统：现象或结果`，下级固定 `a. 影响：…`、`b. 根因：…`、`c. 恢复：…`；原因未明写「待定位」，不得把推测写成事实。没有则只写「暂无」，不要写「本周无」。
4. 【本周工作】固定分 `-专项`（重点项目 / 产品专项）与 `-非专项`（日常职责、平台 / 链路维护、支撑工作）；两类都保留。每个分类下按项目或工作线用 `1.` 编号，项目名加粗；项目下用缩进 `a.`、`b.` 写“事项 + 结果 / 当前阶段（+ 下一步或时间点）”。不确定是否属于专项时归入 `-非专项`；不要虚构本期没有数据的项目，既有工作线确无进展时写 `a. 暂无`；某分类完全无内容时写 `1. 暂无`。临时、支撑或个人事项放 `-非专项` 下的 `其他`。探索性事项用行内 `【探索】` 开头，子工作线可用行内标签，不单开章节。
5. 用简短、客观、结论式短句，省略主语“我”；常用写法如「……讨论完成，迭代中」「……开发完成，自测CR中」「……，下周上线」「……上线完成」。能对应到任务的，在 `a.` 末尾用括号注明来源，如 `（[PUCK-38](链接)）`；有链接时用 Markdown 链接，来源只作尾注，不要编造来源。
6. 【下周计划】只根据本期未完成事项、当前待办及明确的后续安排，提炼 3–6 条可交付事项或明确节点，扁平编号 `1.`、`2.`；不要照抄全部待办，也不要编造新目标。确实没有依据时写 `1. 暂无`。
7. 严格按【输出模板】输出完整周报，写入工作区 `answer.md`（覆盖写入；不要写其他无关文件）；不改章节顺序，不新增模板之外的章节或表格。模板中的 `……` 必须替换为实际内容，不得残留示例或占位符；按实际项目数量增减 `1.` / `a.` 条目。
8. 完成后按 Builder 交付摘要要求输出「**结论** / **要点** / **风险 / 待确认**」；不要在摘要中粘贴完整周报。

{{data}}"#;

pub const WEEKLY_TEMPLATE: &str = r#"**【值班问题】**

暂无

**【本周工作】**

-专项

1. **……（专项项目名）**

   a. ……（具体事项），……（结果或当前阶段），……（下一步或时间点）

   b. ……

2. **……（专项项目名）**

   a. 暂无

-非专项

1. **……（职责或平台名）**

   a. ……（具体事项），……（结果或当前阶段），……（下一步或时间点）

   b. ……

2. **……（非专项项目名）**

   a. 暂无

3. **其他**

   a. ……（临时、支撑或个人事项）

**【下周计划】**

1. ……（下周可交付事项）
2. ……（下周可交付事项）
3. ……（下周可交付事项）"#;

const WEEKLY_DESC: &str = "每周最后一个工作日 16:00 汇总过去 7 天工作，按【值班问题】【本周工作】【下周计划】输出固定周报模板。";
const LEGACY_WEEKLY_DESC: &str = "每周最后一个工作日 16:00 汇总过去 7 天工作，固定周报模板。";
const LEGACY_WEEKLY_PROMPT: &str = r#"你是一名严谨的工作助理。请根据下方【本期工作数据】，为我（{{owner_name}}）生成一份工作周报。无需额外联网检索，直接基于注入数据写作。

要求：
1. 只使用【本期工作数据】中提供的事实（Puck 平台任务与交付物、平台运行统计、当前待办）；不要编造未出现的工作、数字、人名或链接。数据缺失或不足时，明确写「暂无记录」，并在「数据说明」中注明。
2. 统计周期：{{window_start}} 至 {{window_end}}（北京时间 · 过去 7 天）。按「重点事项」合并归纳：同一任务的多轮迭代/多次交付合并为一条，不要写流水账。
3. 每条事项尽量注明来源编号（如 PUCK-38、PUCK-12）与链接；用简洁、客观、面向本人复盘的语气。
4. 严格按【输出模板】输出完整周报，写入工作区 `answer.md`（覆盖写入；不要写其他无关文件）；不要更改一级/二级标题的措辞与顺序；模板中的提示语替换为实际内容。
5. 完成后按 Builder 交付摘要要求输出「**结论** / **要点** / **风险 / 待确认**」。

{{data}}"#;
const LEGACY_WEEKLY_TEMPLATE: &str = r#"# 工作周报 · {{week_label}}

> 统计周期：{{window_start}} — {{window_end}}（北京时间 · 过去 7 天）

## 一、本周概览
- 一句话结论：……
- 关键数字：完成任务 X 个 · 待确认/待签收 Y 个 · 推进中 Z 个

## 二、重点工作与产出
| 序号 | 事项 | 进展与产出 | 状态 | 来源 |
| --- | --- | --- | --- | --- |
| 1 | …… | …… | 已完成 / 进行中 / 待确认 | PUCK-xx |

## 三、已完成事项
- **事项名称**（来源）：产出 / 结果 / 链接。

## 四、进行中与待跟进
- **事项名称**（来源）：当前进展 / 下一步 / 等待谁。

## 五、风险与阻塞
- 风险描述 → 影响 → 建议动作（没有则写「无」）。

## 六、下周计划
1. ……
2. ……

## 七、数据说明
- 数据范围：Puck 平台任务与交付物、平台运行统计（统计周期内），以及当前未完成事项。
- 如某项数据缺失或未接入，在此说明。"#;

const CUSTOM_DEFAULT_TITLE: &str = "{{schedule_name}} · {{date}}";
const AI_NEWS_DEFAULT_TITLE: &str = "AI 行业资讯日报 · {{date}}";
const WEEKLY_DEFAULT_TITLE: &str = "【工作周报】{{owner_name}}-{{date_compact}}";
const LEGACY_WEEKLY_TITLE: &str = "个人工作周报 · {{week_start}} ~ {{week_end}}";

pub fn templates() -> Vec<Value> {
    vec![
        json!({
            "id": PRESET_AI_NEWS, "preset": PRESET_AI_NEWS, "name": "AI 行业资讯日报", "icon": "Newspaper",
            "desc": AI_NEWS_DESC,
            "mode": "task", "ruleKind": "daily", "timeOfDay": "09:00", "weekday": null,
            "workflow": "answer", "titleTemplate": AI_NEWS_DEFAULT_TITLE,
            "prompt": AI_NEWS_PROMPT, "outputTemplate": AI_NEWS_TEMPLATE,
            "options": {"window": "last_24h", "autoSignoff": true, "scope": "all"},
            "tags": ["六大板块", "官方源优先", "每天"]
        }),
        json!({
            "id": PRESET_WEEKLY, "preset": PRESET_WEEKLY, "name": "个人工作周报", "icon": "ClipboardList",
            "desc": WEEKLY_DESC,
            "mode": "task", "ruleKind": "weekly_last_workday", "timeOfDay": "16:00", "weekday": null,
            "workflow": "answer", "titleTemplate": WEEKLY_DEFAULT_TITLE,
            "prompt": WEEKLY_PROMPT, "outputTemplate": WEEKLY_TEMPLATE,
            "options": {"window": "last_7d", "autoSignoff": true, "scope": "all"},
            "tags": ["工作汇总", "最后工作日", "固定模板"]
        }),
        json!({
            "id": PRESET_FOLLOWUP, "preset": PRESET_FOLLOWUP, "name": "待跟进提醒", "icon": "BellRing",
            "desc": "每个工作日 09:30 检查待签收、待确认、失败/卡住任务；没有事项时不打扰，结果记入执行记录。",
            "mode": "reminder", "ruleKind": "workdays", "timeOfDay": "09:30", "weekday": null,
            "workflow": "", "titleTemplate": "{{schedule_name}} · {{date}}",
            "prompt": "", "outputTemplate": "",
            "options": {"window": "none", "autoSignoff": false, "scope": "all", "staleHours": 3, "notifyWhenEmpty": false, "maxItems": 6},
            "tags": ["平台提醒", "工作日", "不调用模型"]
        }),
        json!({
            "id": PRESET_CUSTOM, "preset": PRESET_CUSTOM, "name": "自定义任务", "icon": "CalendarClock",
            "desc": "到点自动创建 Puck 任务执行你的指令；支持每天、工作日、每周、最后工作日与 Cron。",
            "mode": "task", "ruleKind": "daily", "timeOfDay": "09:00", "weekday": null,
            "workflow": "answer", "titleTemplate": CUSTOM_DEFAULT_TITLE,
            "prompt": "", "outputTemplate": "",
            "options": {"window": "none", "autoSignoff": true, "scope": "all"},
            "tags": ["自由指令", "Cron"]
        }),
    ]
}

fn template_value(preset: &str) -> Option<Value> {
    templates().into_iter().find(|t| t.get("id").and_then(|v| v.as_str()) == Some(preset))
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn sv(v: &Value, k: &str) -> String { v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
fn nv(v: &Value, k: &str) -> i64 { v.get(k).and_then(|x| x.as_i64()).unwrap_or(0) }
fn bv(v: &Value, k: &str) -> bool { v.get(k).and_then(|x| x.as_bool()).unwrap_or(false) }

fn trunc_chars(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n { return t.to_string(); }
    let mut out: String = t.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn link_text(s: &str) -> String {
    s.replace('[', "【").replace(']', "】").replace('\n', " ")
}

fn weekday_cn(wd: u8) -> &'static str {
    match wd { 1 => "周一", 2 => "周二", 3 => "周三", 4 => "周四", 5 => "周五", 6 => "周六", 7 => "周日", _ => "周?" }
}

fn parse_hhmm(raw: &str) -> Option<u16> {
    let t = raw.trim();
    let (h, m) = t.split_once(':')?;
    let h: u16 = h.trim().parse().ok()?;
    let m: u16 = m.trim().parse().ok()?;
    if h > 23 || m > 59 { return None; }
    Some(h * 60 + m)
}

fn fmt_hhmm(minute: u16) -> String { format!("{:02}:{:02}", minute / 60, minute % 60) }

fn today_days(now_ms: i64) -> i64 {
    now_ms.saturating_add(8 * 3600 * 1000).div_euclid(86_400_000)
}

fn date_of_days(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn weekday_of_days(days: i64) -> u8 { (((days + 3).rem_euclid(7)) + 1) as u8 }

fn format_run_time(ms: i64) -> String {
    let (date, wd) = shanghai_date_weekday(ms);
    let dt = shanghai_datetime(ms);
    let hm = dt.get(11..16).unwrap_or("");
    format!("{} {} {}", date, weekday_cn(wd), hm)
}

fn short_datetime(ms: i64) -> String {
    let dt = shanghai_datetime(ms);
    dt.get(5..16).unwrap_or(&dt).to_string()
}

fn age_text(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    if s < 3600 { format!("{} 分钟", (s / 60).max(1)) }
    else if s < 86_400 { format!("{} 小时", s / 3600) }
    else { format!("{} 天", s / 86_400) }
}

fn short_rfc3339(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 16 { format!("{} {}", &t[5..10], &t[11..16]) } else { t.to_string() }
}

fn task_link(cfg: &Config, group_key: &str, code: &str) -> String {
    let base = cfg.public_base_url.trim_end_matches('/');
    if group_key.is_empty() { format!("{}/#/tasks/{}", base, code) }
    else { format!("{}/#/tasks/{}?group={}", base, code, urlencoding::encode(group_key)) }
}

// ---------------------------------------------------------------------------
// Work calendar (China statutory holidays + make-up workdays)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct WorkCalendar { off: HashSet<String>, makeup: HashSet<String> }

impl WorkCalendar {
    fn load(conn: &rusqlite::Connection) -> Self {
        WorkCalendar { off: holiday_dates(conn), makeup: workday_overrides(conn) }
    }
    fn is_workday(&self, date: &str, weekday: u8) -> bool {
        if self.off.contains(date) { return false; }
        if self.makeup.contains(date) { return true; }
        (1..=5).contains(&weekday)
    }
    /// Last workday (Mon–Sun) of the ISO week starting at `monday_days`; None when the whole
    /// week is off (e.g. Spring Festival).
    fn last_workday_of_week(&self, monday_days: i64) -> Option<(String, i64)> {
        for d in (0..7).rev() {
            let days = monday_days + d;
            let date = date_of_days(days);
            if self.is_workday(&date, weekday_of_days(days)) { return Some((date, days)); }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Trigger rules + cron
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Rule {
    kind: String,
    time_of_day: String,
    weekday: Option<i64>,
    cron_expr: String,
}

impl Rule {
    fn label(&self) -> String {
        match self.kind.as_str() {
            "daily" => format!("每天 {}", self.time_of_day),
            "workdays" => format!("每个工作日 {}", self.time_of_day),
            "weekly" => {
                let wd = self.weekday.unwrap_or(1);
                format!("每{} {}", weekday_cn(wd as u8), self.time_of_day)
            }
            "weekly_last_workday" => format!("每周最后一个工作日 {}", self.time_of_day),
            "cron" => format!("Cron {}", self.cron_expr),
            _ => self.kind.clone(),
        }
    }
}

fn rule_from_row(row: &Value) -> Rule {
    Rule {
        kind: sv(row, "rule_kind"),
        time_of_day: sv(row, "time_of_day"),
        weekday: row.get("weekday").and_then(|v| v.as_i64()),
        cron_expr: sv(row, "cron_expr"),
    }
}

fn catch_up_ms(kind: &str) -> i64 {
    if let Ok(raw) = std::env::var("PUCK_SCHEDULE_CATCHUP_MS") {
        if let Ok(v) = raw.trim().parse::<i64>() { if v >= 0 { return v; } }
    }
    match kind { "weekly" | "weekly_last_workday" => WEEKLY_CATCHUP_MS, _ => DEFAULT_CATCHUP_MS }
}

#[derive(Clone, Debug)]
struct CronSpec {
    minutes: Vec<u8>,
    hours: Vec<u8>,
    doms: HashSet<u8>,
    months: HashSet<u8>,
    dows: HashSet<u8>,
    dom_any: bool,
    dow_any: bool,
}

fn cron_field(field: &str, min: u8, max: u8, label: &str) -> Result<(Vec<u8>, bool), String> {
    let raw = field.trim();
    if raw.is_empty() { return Err(format!("Cron 的{}字段为空", label)); }
    let any = raw == "*";
    let mut set: HashSet<u8> = HashSet::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() { return Err(format!("Cron 的{}字段有空的取值", label)); }
        let (range_part, step) = match part.split_once('/') {
            Some((a, b)) => {
                let n: u16 = b.trim().parse().map_err(|_| format!("Cron 的{}字段步长无效：{}", label, b))?;
                if n == 0 { return Err(format!("Cron 的{}字段步长不能为 0", label)); }
                (a.trim(), n)
            }
            None => (part, 1u16),
        };
        let (start, end): (u16, u16) = if range_part == "*" {
            (min as u16, max as u16)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let a: u16 = a.trim().parse().map_err(|_| format!("Cron 的{}字段取值无效：{}", label, range_part))?;
            let b: u16 = b.trim().parse().map_err(|_| format!("Cron 的{}字段取值无效：{}", label, range_part))?;
            (a, b)
        } else {
            let v: u16 = range_part.trim().parse().map_err(|_| format!("Cron 的{}字段取值无效：{}", label, range_part))?;
            (v, v)
        };
        if start < min as u16 || end > max as u16 || start > end {
            return Err(format!("Cron 的{}字段超出范围（{}–{}）：{}", label, min, max, part));
        }
        let mut v = start;
        while v <= end {
            if v <= u8::MAX as u16 { set.insert(v as u8); }
            if v + step > end { break; }
            v += step;
        }
    }
    let mut out: Vec<u8> = set.into_iter().collect();
    out.sort_unstable();
    if out.is_empty() { return Err(format!("Cron 的{}字段没有有效取值", label)); }
    Ok((out, any))
}

fn parse_cron(expr: &str) -> Result<CronSpec, String> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 { return Err("Cron 需要 5 个字段：分 时 日 月 周（例如 30 9 * * 1-5）".into()); }
    let (minutes, _) = cron_field(parts[0], 0, 59, "分钟")?;
    let (hours, _) = cron_field(parts[1], 0, 23, "小时")?;
    let (doms, dom_any) = cron_field(parts[2], 1, 31, "日期")?;
    let (months, _) = cron_field(parts[3], 1, 12, "月份")?;
    let (dows_raw, dow_any) = cron_field(parts[4], 0, 7, "星期")?;
    let mut dows: HashSet<u8> = HashSet::new();
    for d in dows_raw { dows.insert(if d == 7 { 0 } else { d }); }
    Ok(CronSpec {
        minutes, hours,
        doms: doms.into_iter().collect(),
        months: months.into_iter().collect(),
        dows,
        dom_any,
        dow_any,
    })
}

fn cron_next_after(spec: &CronSpec, now_ms: i64) -> Option<i64> {
    let start_days = today_days(now_ms);
    for offset in 0..=(366 * 5) {
        let days = start_days + offset;
        let (_, mo, dom) = civil_from_days(days);
        let wd = weekday_of_days(days);
        let cron_dow = if wd == 7 { 0 } else { wd };
        if !spec.months.contains(&(mo as u8)) { continue; }
        let dom_match = spec.doms.contains(&(dom as u8));
        let dow_match = spec.dows.contains(&cron_dow);
        let day_ok = if spec.dom_any && spec.dow_any { true }
            else if spec.dom_any { dow_match }
            else if spec.dow_any { dom_match }
            else { dom_match || dow_match };
        if !day_ok { continue; }
        let date = date_of_days(days);
        for &h in &spec.hours {
            for &m in &spec.minutes {
                let ts = shanghai_local_ms(&date, (h as u16) * 60 + m as u16)?;
                if ts > now_ms { return Some(ts); }
            }
        }
    }
    None
}

fn validate_cron(expr: &str, now_ms: i64) -> Result<(), String> {
    let spec = parse_cron(expr)?;
    if cron_next_after(&spec, now_ms).is_none() {
        return Err("Cron 表达式在未来 5 年内没有触发时间，请检查日期/月份组合".into());
    }
    Ok(())
}

/// Next occurrence strictly after `now_ms` for a rule, using the DB work calendar.
fn next_run_after(conn: &rusqlite::Connection, rule: &Rule, now_ms: i64) -> Option<i64> {
    next_run_after_with_cal(&WorkCalendar::load(conn), rule, now_ms)
}

fn next_run_after_with_cal(cal: &WorkCalendar, rule: &Rule, now_ms: i64) -> Option<i64> {
    let start_days = today_days(now_ms);
    match rule.kind.as_str() {
        "daily" => {
            let m = parse_hhmm(&rule.time_of_day)?;
            for d in 0..3 {
                let date = date_of_days(start_days + d);
                let ts = shanghai_local_ms(&date, m)?;
                if ts > now_ms { return Some(ts); }
            }
            None
        }
        "workdays" => {
            let m = parse_hhmm(&rule.time_of_day)?;
            for d in 0..=370 {
                let days = start_days + d;
                let date = date_of_days(days);
                if !cal.is_workday(&date, weekday_of_days(days)) { continue; }
                let ts = shanghai_local_ms(&date, m)?;
                if ts > now_ms { return Some(ts); }
            }
            None
        }
        "weekly" => {
            let m = parse_hhmm(&rule.time_of_day)?;
            let target = rule.weekday? as u8;
            for d in 0..=14 {
                let days = start_days + d;
                if weekday_of_days(days) != target { continue; }
                let date = date_of_days(days);
                let ts = shanghai_local_ms(&date, m)?;
                if ts > now_ms { return Some(ts); }
            }
            None
        }
        "weekly_last_workday" => {
            let m = parse_hhmm(&rule.time_of_day)?;
            let wd = weekday_of_days(start_days) as i64;
            let this_monday = start_days - (wd - 1);
            for w in 0..=60 {
                let Some((date, _)) = cal.last_workday_of_week(this_monday + w * 7) else { continue; };
                let ts = shanghai_local_ms(&date, m)?;
                if ts > now_ms { return Some(ts); }
            }
            None
        }
        "cron" => {
            let spec = parse_cron(&rule.cron_expr).ok()?;
            cron_next_after(&spec, now_ms)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Window bounds / template variables
// ---------------------------------------------------------------------------

fn window_bounds(options: &Value, now_ms: i64) -> (i64, i64, String) {
    let kind = options.get("window").and_then(|v| v.as_str()).unwrap_or("none").to_string();
    let days = today_days(now_ms);
    let wd = weekday_of_days(days) as i64;
    let monday = days - (wd - 1);
    match kind.as_str() {
        "last_24h" => (now_ms - 86_400_000, now_ms, kind),
        "last_7d" => (now_ms - 7 * 86_400_000, now_ms, kind),
        "this_week" => {
            let start = shanghai_local_ms(&date_of_days(monday), 0).unwrap_or(now_ms);
            (start, now_ms, kind)
        }
        "last_calendar_week" => {
            let start = shanghai_local_ms(&date_of_days(monday - 7), 0).unwrap_or(now_ms);
            let end = shanghai_local_ms(&date_of_days(monday), 0).unwrap_or(now_ms);
            (start, end, kind)
        }
        _ => (now_ms, now_ms, "none".to_string()),
    }
}

fn window_label(kind: &str) -> &'static str {
    match kind {
        "last_24h" => "过去 24 小时",
        "last_7d" => "过去 7 天",
        "this_week" => "本周一至触发时刻",
        "last_calendar_week" => "上一个自然周",
        _ => "未指定统计窗口",
    }
}

fn render_template(text: &str, vars: &HashMap<String, String>) -> String {
    let Ok(re) = regex::Regex::new(r"\{\{\s*([a-z_][a-z0-9_]*)\s*\}\}") else { return text.to_string(); };
    re.replace_all(text, |caps: &regex::Captures| {
        let key = &caps[1];
        vars.get(key).cloned().unwrap_or_else(|| caps[0].to_string())
    }).to_string()
}

fn default_title_template(preset: &str) -> &'static str {
    match preset {
        PRESET_AI_NEWS => AI_NEWS_DEFAULT_TITLE,
        PRESET_WEEKLY => WEEKLY_DEFAULT_TITLE,
        _ => CUSTOM_DEFAULT_TITLE,
    }
}

// ---------------------------------------------------------------------------
// Templates / draft validation
// ---------------------------------------------------------------------------

fn parse_options(row: &Value) -> Value {
    let raw = sv(row, "options");
    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if v.is_object() { v } else { json!({}) }
}

fn body_str(body: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = body.get(*k) {
            if v.is_null() { return Some(String::new()); }
            if let Some(s) = v.as_str() { return Some(s.to_string()); }
        }
    }
    None
}

fn body_bool(body: &Value, keys: &[&str]) -> Option<bool> {
    for k in keys {
        if let Some(v) = body.get(*k) {
            if let Some(b) = v.as_bool() { return Some(b); }
            if let Some(n) = v.as_i64() { return Some(n != 0); }
        }
    }
    None
}

fn body_i64(body: &Value, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = body.get(*k) {
            if let Some(n) = v.as_i64() { return Some(n); }
            if let Some(s) = v.as_str() { if let Ok(n) = s.trim().parse::<i64>() { return Some(n); } }
        }
    }
    None
}

#[derive(Clone, Debug)]
struct Draft {
    name: String,
    description: String,
    preset: String,
    mode: String,
    rule: Rule,
    group_id: String,
    project_id: String,
    workflow: String,
    prompt: String,
    output_template: String,
    title_template: String,
    options: Value,
    enabled: bool,
}

fn defaults_for(preset: &str, mode: &str) -> Map<String, Value> {
    let mut m = Map::new();
    let window = match preset { PRESET_AI_NEWS => "last_24h", PRESET_WEEKLY => "last_7d", _ => "none" };
    m.insert("window".into(), json!(window));
    m.insert("autoSignoff".into(), json!(mode != "reminder"));
    m.insert("scope".into(), json!("all"));
    m.insert("staleHours".into(), json!(3));
    m.insert("notifyWhenEmpty".into(), json!(false));
    m.insert("maxItems".into(), json!(6));
    if mode == "reminder" { m.insert("window".into(), json!("none")); m.insert("autoSignoff".into(), json!(false)); }
    m
}

fn template_draft(preset: &str, gid: &str) -> Draft {
    let tpl = template_value(preset).unwrap_or_else(|| template_value(PRESET_CUSTOM).unwrap());
    let rule_kind = sv(&tpl, "ruleKind");
    let mode = sv(&tpl, "mode");
    Draft {
        name: sv(&tpl, "name"),
        description: sv(&tpl, "desc"),
        preset: preset.to_string(),
        mode: mode.clone(),
        rule: Rule {
            kind: rule_kind,
            time_of_day: sv(&tpl, "timeOfDay"),
            weekday: tpl.get("weekday").and_then(|v| v.as_i64()),
            cron_expr: String::new(),
        },
        group_id: gid.to_string(),
        project_id: String::new(),
        workflow: sv(&tpl, "workflow"),
        prompt: sv(&tpl, "prompt"),
        output_template: sv(&tpl, "outputTemplate"),
        title_template: sv(&tpl, "titleTemplate"),
        options: tpl.get("options").cloned().unwrap_or(json!({})),
        enabled: true,
    }
}

fn draft_from_row(row: &Value) -> Draft {
    Draft {
        name: sv(row, "name"),
        description: sv(row, "description"),
        preset: sv(row, "preset"),
        mode: sv(row, "mode"),
        rule: rule_from_row(row),
        group_id: sv(row, "group_id"),
        project_id: sv(row, "project_id"),
        workflow: sv(row, "workflow"),
        prompt: sv(row, "prompt"),
        output_template: sv(row, "output_template"),
        title_template: sv(row, "title_template"),
        options: parse_options(row),
        enabled: nv(row, "enabled") != 0,
    }
}

fn apply_patch(conn: &rusqlite::Connection, cfg: &Config, base: Draft, body: &Value) -> Result<Draft, String> {
    let mut d = base;
    if let Some(name) = body_str(body, &["name"]) { d.name = name.trim().to_string(); }
    if d.name.is_empty() { return Err("请填写定时任务名称".into()); }
    if d.name.chars().count() > 80 { return Err("定时任务名称不能超过 80 字".into()); }
    if let Some(desc) = body_str(body, &["description", "desc"]) { d.description = desc.trim().to_string(); }
    if d.description.chars().count() > 300 { return Err("说明不能超过 300 字".into()); }

    let preset_changed = match body_str(body, &["preset", "template"]) {
        Some(p) => {
            let p = p.trim().to_string();
            if !matches!(p.as_str(), PRESET_AI_NEWS | PRESET_WEEKLY | PRESET_FOLLOWUP | PRESET_CUSTOM) {
                return Err(format!("不支持的场景：{}", p));
            }
            let changed = p != d.preset;
            d.preset = p;
            changed
        }
        None => false,
    };
    if preset_changed && d.preset == PRESET_FOLLOWUP { d.mode = "reminder".into(); }
    if preset_changed && d.preset != PRESET_FOLLOWUP { d.mode = "task".into(); }
    d.mode = if d.preset == PRESET_FOLLOWUP { "reminder".into() } else { "task".into() };

    // --- rule ---
    let mut rule = d.rule.clone();
    if let Some(k) = body_str(body, &["ruleKind", "rule_kind"]) { rule.kind = k.trim().to_string(); }
    if !matches!(rule.kind.as_str(), "daily" | "workdays" | "weekly" | "weekly_last_workday" | "cron") {
        return Err(format!("不支持的触发频率：{}", rule.kind));
    }
    if let Some(t) = body_str(body, &["timeOfDay", "time_of_day", "time"]) {
        match parse_hhmm(&t) {
            Some(m) => rule.time_of_day = fmt_hhmm(m),
            None => return Err("时间格式应为 HH:MM（例如 09:00）".into()),
        }
    }
    if parse_hhmm(&rule.time_of_day).is_none() { rule.time_of_day = "09:00".into(); }
    if let Some(w) = body_i64(body, &["weekday"]) { rule.weekday = Some(w); }
    if rule.kind == "weekly" {
        let w = rule.weekday.unwrap_or(0);
        if !(1..=7).contains(&w) { return Err("每周触发需要选择星期（1=周一 … 7=周日）".into()); }
        rule.weekday = Some(w);
    } else {
        rule.weekday = None;
    }
    if let Some(c) = body_str(body, &["cronExpr", "cron_expr", "cron"]) { rule.cron_expr = c.trim().to_string(); }
    if rule.kind == "cron" {
        validate_cron(&rule.cron_expr, now_ms())?;
    } else {
        rule.cron_expr = String::new();
    }
    d.rule = rule;

    // --- target workspace / project ---
    if let Some(g) = body_str(body, &["groupId", "group_id"]) {
        if !g.trim().is_empty() { d.group_id = g.trim().to_string(); }
    }
    if d.group_id.trim().is_empty() { d.group_id = active_group_id(conn, cfg); }
    let group = q1(conn, "SELECT id, name FROM groups WHERE id=? OR slug=?", &[&d.group_id, &d.group_id]).ok_or("目标工作空间不存在")?;
    d.group_id = sv(&group, "id");
    if let Some(p) = body_str(body, &["projectId", "project_id"]) { d.project_id = p.trim().to_string(); }
    if !d.project_id.is_empty() {
        if crate::projects::get_project(conn, &d.group_id, &d.project_id).is_none() {
            return Err("所属项目不存在或不属于该工作空间".into());
        }
    }

    // --- job content ---
    if let Some(wf) = body_str(body, &["workflow"]) { d.workflow = wf.trim().to_string(); }
    if d.mode == "reminder" {
        d.workflow = String::new();
    } else {
        if d.workflow.is_empty() { d.workflow = "answer".into(); }
        // Scheduled executions have no task card / no interactive 待办 entry, so only
        // autonomous lanes without mandatory human gates are allowed.
        if !matches!(d.workflow.as_str(), "answer" | "doc" | "standard" | "review") {
            return Err(format!("定时任务仅支持自动完成的工作流（快速问答 / 文档方案 / 标准交付 / 评审巡检），当前：{}", d.workflow));
        }
    }
    if let Some(p) = body_str(body, &["prompt"]) { d.prompt = p.trim().to_string(); }
    if let Some(t) = body_str(body, &["outputTemplate", "output_template"]) { d.output_template = t.trim().to_string(); }
    if let Some(t) = body_str(body, &["titleTemplate", "title_template"]) { d.title_template = t.trim().to_string(); }
    if d.mode == "task" {
        if d.prompt.trim().is_empty() { return Err("请填写要交给 Agent 的执行指令".into()); }
        if d.prompt.chars().count() > 100_000 { return Err("执行指令过长（≤ 100000 字符）".into()); }
        if d.output_template.chars().count() > 50_000 { return Err("输出模板过长（≤ 50000 字符）".into()); }
        if d.title_template.trim().is_empty() { d.title_template = default_title_template(&d.preset).to_string(); }
        if d.title_template.chars().count() > 120 { return Err("标题模板过长（≤ 120 字符）".into()); }
    } else {
        d.prompt = String::new();
        d.output_template = String::new();
        d.title_template = String::new();
    }

    // --- options ---
    let mut opts = if preset_changed { defaults_for(&d.preset, &d.mode) } else {
        let mut m = options_obj_from_value(&d.options);
        let defs = defaults_for(&d.preset, &d.mode);
        for (k, v) in defs { m.entry(k).or_insert(v); }
        m
    };
    if let Some(body_opts) = body.get("options").and_then(|v| v.as_object()) {
        for (k, v) in body_opts { opts.insert(k.clone(), v.clone()); }
    }
    if d.mode == "reminder" {
        opts.insert("window".into(), json!("none"));
        opts.insert("autoSignoff".into(), json!(false));
    }
    let window = opts.get("window").and_then(|v| v.as_str()).unwrap_or("none").to_string();
    if !matches!(window.as_str(), "last_24h" | "last_7d" | "this_week" | "last_calendar_week" | "none") {
        return Err(format!("不支持的统计窗口：{}", window));
    }
    let scope = opts.get("scope").and_then(|v| v.as_str()).unwrap_or("all").to_string();
    if !matches!(scope.as_str(), "all" | "group") { return Err("巡检范围只能是全部工作空间或指定工作空间".into()); }
    let stale_hours = opts.get("staleHours").and_then(|v| v.as_i64()).unwrap_or(3);
    if !(1..=168).contains(&stale_hours) { return Err("卡住阈值应为 1–168 小时".into()); }
    let max_items = opts.get("maxItems").and_then(|v| v.as_i64()).unwrap_or(6);
    if !(1..=20).contains(&max_items) { return Err("每类最多展示条数应为 1–20".into()); }
    // Auto-sign is not optional for scheduled executions: they are execution records.
    let auto_sign = d.mode != "reminder";
    let notify_empty = opts.get("notifyWhenEmpty").and_then(|v| v.as_bool()).unwrap_or(false);
    d.options = json!({
        "window": window, "autoSignoff": auto_sign, "scope": scope,
        "staleHours": stale_hours,
        "notifyWhenEmpty": notify_empty, "maxItems": max_items,
    });

    if let Some(en) = body_bool(body, &["enabled"]) { d.enabled = en; }
    Ok(d)
}

fn options_obj_from_value(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Schedule JSON / CRUD
// ---------------------------------------------------------------------------

fn run_status_label(st: &str) -> &'static str {
    match st {
        "running" => "运行中",
        "waiting_input" => "等待你确认",
        "done" => "已完成",
        "failed" => "失败",
        "skipped" => "已跳过",
        "cancelled" => "已停止",
        _ => "未知",
    }
}

fn get_schedule(conn: &rusqlite::Connection, id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM schedules WHERE id=?", &[&id])
}

fn group_meta(conn: &rusqlite::Connection, gid: &str) -> (String, String) {
    q1(conn, "SELECT name, slug FROM groups WHERE id=?", &[&gid])
        .map(|g| (sv(&g, "name"), sv(&g, "slug"))).unwrap_or_default()
}

fn schedule_run_json(conn: &rusqlite::Connection, run: &Value, now: i64) -> Value {
    let status = sv(run, "status");
    let tid = sv(run, "task_id");
    let task = if tid.is_empty() { None } else { get_task(conn, &tid) };
    let (task_code, task_title, task_status, task_group_id) = match &task {
        Some(t) => (sv(t, "code"), sv(t, "title"), sv(t, "status"), sv(t, "group_id")),
        None => (String::new(), String::new(), String::new(), String::new()),
    };
    let requester_name = task.as_ref().map(|t| sv(t, "requester_name")).unwrap_or_default();
    let (_, task_group_slug) = if task_group_id.is_empty() { (String::new(), String::new()) } else { group_meta(conn, &task_group_id) };
    let group_key = if task_group_slug.is_empty() { task_group_id.clone() } else { task_group_slug.clone() };
    let group_q = urlencoding::encode(&group_key).to_string();
    // Deliverables of this execution are exposed directly on the run so the schedule page can
    // list execution records without linking to a task card/detail.
    let artifacts: Vec<Value> = match &task {
        Some(t) if !task_code.is_empty() => q(conn, "SELECT id, name, path, kind, size FROM artifacts WHERE task_id=? AND category='deliverable' ORDER BY name", &[&tid]).iter().map(|a| {
            let aid = sv(a, "id");
            json!({
                "id": aid, "name": sv(a, "name"), "path": sv(a, "path"), "kind": sv(a, "kind"),
                "size": nv(a, "size"),
                "previewUrl": format!("/#/preview/{}?artifact={}&group={}", task_code, aid, group_q),
                "downloadUrl": format!("/api/tasks/{}/artifacts/{}?download=1&group={}", task_code, aid, group_q),
            })
        }).collect(),
        _ => vec![],
    };
    // Agent runs of this execution, with only the light execution metadata needed by the
    // schedule page (role / CLI / model / thinking effort / MCP / skills). The full trace
    // (thoughts + tool chain) is fetched lazily from /api/runs/{runId}/trace when opened.
    let execution_runs: Vec<Value> = if tid.is_empty() { vec![] } else {
        q(conn, "SELECT id, role, status, executor, model, started_at, ended_at, input_kind, external_session_id, context_used, context_window, context_pct, stop_reason, error, meta FROM runs WHERE task_id=? ORDER BY started_at ASC, rowid ASC", &[&tid])
            .into_iter()
            .map(|rr| {
                let meta = rr.get("meta").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(json!({}));
                let row_exec = sv(&rr, "executor");
                let executor = if row_exec.is_empty() { meta.get("executor").and_then(|v| v.as_str()).unwrap_or("").to_string() } else { row_exec };
                let row_model = sv(&rr, "model");
                let model = if row_model.is_empty() { meta.get("model").and_then(|v| v.as_str()).unwrap_or("").to_string() } else { row_model };
                let reasoning = meta.get("reasoning").cloned().unwrap_or(Value::Null);
                let mcp_servers = meta.get("mcpServers").cloned().unwrap_or(Value::Null);
                let skills = meta.get("skills").cloned().unwrap_or(Value::Null);
                let tool_calls = meta.get("toolCalls").and_then(|v| v.as_i64());
                let thought_chars = meta.get("thoughtChars").and_then(|v| v.as_i64());
                let tokens = meta.get("tokens").cloned().unwrap_or(Value::Null);
                let meta_captured = meta.get("mcpServers").is_some() || meta.get("skills").is_some() || meta.get("reasoning").is_some();
                let light_meta = json!({
                    "executor": executor, "model": model, "reasoning": reasoning,
                    "mcpServers": mcp_servers, "skills": skills,
                    "toolCalls": tool_calls, "thoughtChars": thought_chars, "tokens": tokens,
                    "metaCaptured": meta_captured,
                });
                json!({
                    "id": sv(&rr, "id"), "role": sv(&rr, "role"), "status": sv(&rr, "status"),
                    "executor": executor, "model": model, "reasoning": reasoning,
                    "mcpServers": mcp_servers, "skills": skills,
                    "toolCalls": tool_calls, "thoughtChars": thought_chars,
                    "metaCaptured": meta_captured,
                    "started_at": rr.get("started_at").cloned().unwrap_or(Value::Null),
                    "ended_at": rr.get("ended_at").cloned().unwrap_or(Value::Null),
                    "input_kind": sv(&rr, "input_kind"),
                    "context_used": rr.get("context_used").cloned().unwrap_or(Value::Null),
                    "context_window": rr.get("context_window").cloned().unwrap_or(Value::Null),
                    "context_pct": rr.get("context_pct").cloned().unwrap_or(Value::Null),
                    "stop_reason": sv(&rr, "stop_reason"), "error": sv(&rr, "error"),
                    "tokens": tokens, "meta": light_meta,
                })
            })
            .collect()
    };
    let scheduled_for = nv(run, "scheduled_for");
    let started = nv(run, "started_at");
    let finished = run.get("finished_at").and_then(|v| v.as_i64());
    let trigger = sv(run, "trigger");
    let schedule_name = q1(conn, "SELECT name FROM schedules WHERE id=?", &[&sv(run, "schedule_id")]).map(|r| sv(&r, "name")).unwrap_or_default();
    json!({
        "id": sv(run, "id"), "scheduleId": sv(run, "schedule_id"),
        "scheduleName": schedule_name,
        "scheduledFor": scheduled_for, "scheduledForLabel": format_run_time(scheduled_for),
        "trigger": trigger, "triggerLabel": if trigger == "manual" { "手动" } else { "自动" },
        "status": status, "statusLabel": run_status_label(&status),
        "taskId": tid, "taskCode": task_code, "taskTitle": task_title,
        "taskStatus": task_status,
        "taskStatusLabel": if task_status.is_empty() { String::new() } else { crate::routing::status_label(&task_status).to_string() },
        "taskGroupId": task_group_id, "taskGroupSlug": task_group_slug,
        "artifacts": artifacts,
        "requesterName": requester_name,
        "executionRuns": execution_runs,
        "error": sv(run, "error"), "result": sv(run, "result"),
        "startedAt": started, "startedAtLabel": shanghai_datetime(started),
        "finishedAt": finished, "finishedAtLabel": finished.map(shanghai_datetime),
        "durationMs": finished.map(|f| (f - started).max(0)),
        "createdAt": scheduled_for,
        "now": now,
    })
}

/// In-flight scheduled executions for the 「执行中」 page (normal tasks are listed separately).
pub fn running_schedule_runs(conn: &rusqlite::Connection, gid: &str) -> Vec<Value> {
    let now = now_ms();
    let rows = if gid == "all" {
        q(conn, "SELECT sr.* FROM schedule_runs sr JOIN schedules s ON s.id=sr.schedule_id WHERE sr.status='running' ORDER BY sr.started_at DESC, sr.rowid DESC", &[])
    } else {
        q(conn, "SELECT sr.* FROM schedule_runs sr JOIN schedules s ON s.id=sr.schedule_id WHERE sr.status='running' AND s.group_id=? ORDER BY sr.started_at DESC, sr.rowid DESC", &[&gid])
    };
    rows.iter().map(|r| schedule_run_json(conn, r, now)).collect()
}

fn schedule_json(conn: &rusqlite::Connection, row: &Value, now: i64) -> Value {
    let id = sv(row, "id");
    let options = parse_options(row);
    let rule = rule_from_row(row);
    let enabled = nv(row, "enabled") != 0;
    let group_id = sv(row, "group_id");
    let (group_name, group_slug) = group_meta(conn, &group_id);
    let project_id = sv(row, "project_id");
    let project_name = if project_id.is_empty() { String::new() } else {
        crate::projects::get_project(conn, &group_id, &project_id).map(|p| sv(&p, "name")).unwrap_or_default()
    };
    let preset = sv(row, "preset");
    let preset_name = template_value(&preset).map(|t| sv(&t, "name")).unwrap_or_else(|| preset.clone());
    let next_run_at = row.get("next_run_at").and_then(|v| v.as_i64());
    let last = q1(conn, "SELECT * FROM schedule_runs WHERE schedule_id=? ORDER BY started_at DESC, rowid DESC LIMIT 1", &[&id]);
    let running = q1(conn, "SELECT id FROM schedule_runs WHERE schedule_id=? AND status='running' LIMIT 1", &[&id]).is_some();
    let run_count = q1(conn, "SELECT COUNT(*) AS n FROM schedule_runs WHERE schedule_id=?", &[&id]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    let last_run = last.map(|r| {
        let mut v = schedule_run_json(conn, &r, now);
        let res = sv(&v, "result");
        if let Some(o) = v.as_object_mut() {
            o.insert("result".into(), json!(trunc_chars(&res, 300)));
        }
        v
    });
    let recent_rows = q(conn, "SELECT * FROM schedule_runs WHERE schedule_id=? ORDER BY started_at DESC, rowid DESC LIMIT 5", &[&id]);
    let recent_runs: Vec<Value> = recent_rows.iter().map(|r| {
        let mut v = schedule_run_json(conn, r, now);
        let res = sv(&v, "result");
        if res.chars().count() > 900 {
            if let Some(o) = v.as_object_mut() {
                o.insert("result".into(), json!(trunc_chars(&res, 900)));
                o.insert("resultTruncated".into(), json!(true));
            }
        }
        v
    }).collect();
    let mode = sv(row, "mode");
    json!({
        "id": id, "name": sv(row, "name"), "description": sv(row, "description"),
        "preset": preset, "presetName": preset_name,
        "mode": mode, "modeLabel": if mode == "reminder" { "平台提醒" } else { "Agent 任务" },
        "ruleKind": rule.kind, "timeOfDay": rule.time_of_day, "weekday": rule.weekday, "cronExpr": rule.cron_expr,
        "timezone": sv(row, "timezone"), "ruleLabel": rule.label(),
        "groupId": group_id, "groupName": group_name, "groupSlug": group_slug,
        "projectId": project_id, "projectName": project_name,
        "workflow": sv(row, "workflow"),
        "prompt": sv(row, "prompt"), "outputTemplate": sv(row, "output_template"), "titleTemplate": sv(row, "title_template"),
        "options": options,
        "enabled": enabled,
        "nextRunAt": next_run_at,
        "nextRunLabel": match next_run_at { Some(ms) => format_run_time(ms), None => String::new() },
        "lastRunAt": row.get("last_run_at").and_then(|v| v.as_i64()),
        "lastStatus": sv(row, "last_status"), "lastError": sv(row, "last_error"),
        "runCount": run_count, "running": running,
        "lastRun": last_run.unwrap_or(Value::Null),
        "recentRuns": recent_runs,
        "createdAt": nv(row, "created_at"), "updatedAt": nv(row, "updated_at"),
    })
}

fn insert_draft(conn: &rusqlite::Connection, d: &Draft) -> Result<Value, String> {
    let now = now_ms();
    let next = next_run_after(conn, &d.rule, now).ok_or("无法计算下次触发时间，请检查触发规则")?;
    let id = new_id("sch");
    conn.execute(
        "INSERT INTO schedules(id,name,description,preset,mode,rule_kind,time_of_day,weekday,cron_expr,timezone,group_id,project_id,workflow,prompt,output_template,title_template,options,enabled,next_run_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![
            id, d.name, d.description, d.preset, d.mode, d.rule.kind, d.rule.time_of_day, d.rule.weekday, d.rule.cron_expr,
            TZ, d.group_id, d.project_id, d.workflow, d.prompt, d.output_template, d.title_template, d.options.to_string(),
            if d.enabled { 1 } else { 0 }, next, now, now,
        ],
    ).map_err(|e| e.to_string())?;
    get_schedule(conn, &id).ok_or_else(|| "创建定时任务失败".into())
}

/// Upgrade the seeded weekly report from the old seven-section default to the
/// owner's fixed email format. Only an untouched legacy default is rewritten;
/// any customization of the schedule keeps the user's content.
fn migrate_legacy_weekly_template(conn: &rusqlite::Connection) -> usize {
    let rows = q(conn, "SELECT * FROM schedules WHERE preset=?", &[&PRESET_WEEKLY]);
    let mut migrated = 0usize;
    for row in rows {
        let untouched = sv(&row, "prompt") == LEGACY_WEEKLY_PROMPT
            && sv(&row, "output_template") == LEGACY_WEEKLY_TEMPLATE
            && sv(&row, "title_template") == LEGACY_WEEKLY_TITLE
            && sv(&row, "description") == LEGACY_WEEKLY_DESC;
        if !untouched { continue; }
        let id = sv(&row, "id");
        if conn.execute(
            "UPDATE schedules SET description=?, prompt=?, output_template=?, title_template=?, updated_at=? WHERE id=?",
            rusqlite::params![WEEKLY_DESC, WEEKLY_PROMPT, WEEKLY_TEMPLATE, WEEKLY_DEFAULT_TITLE, now_ms(), id],
        ).is_ok() {
            migrated += 1;
        }
    }
    migrated
}

/// Upgrade the seeded AI news daily from the flat 6–10 item layout to the
/// categorized six-board layout with official-source and depth requirements.
/// Only a completely untouched legacy default is rewritten; any customization
/// of the prompt / template / title / description keeps the user's content.
fn migrate_legacy_ai_news_template(conn: &rusqlite::Connection) -> usize {
    let rows = q(conn, "SELECT * FROM schedules WHERE preset=?", &[&PRESET_AI_NEWS]);
    let mut migrated = 0usize;
    for row in rows {
        let untouched_v1 = sv(&row, "prompt") == LEGACY_AI_NEWS_PROMPT
            && sv(&row, "output_template") == LEGACY_AI_NEWS_TEMPLATE
            && sv(&row, "title_template") == AI_NEWS_DEFAULT_TITLE
            && sv(&row, "description") == LEGACY_AI_NEWS_DESC;
        let untouched_v2 = sv(&row, "prompt") == AI_NEWS_PROMPT_V2
            && sv(&row, "output_template") == AI_NEWS_TEMPLATE
            && sv(&row, "title_template") == AI_NEWS_DEFAULT_TITLE
            && sv(&row, "description") == AI_NEWS_DESC;
        if !untouched_v1 && !untouched_v2 { continue; }
        let id = sv(&row, "id");
        if conn.execute(
            "UPDATE schedules SET description=?, prompt=?, output_template=?, updated_at=? WHERE id=?",
            rusqlite::params![AI_NEWS_DESC, AI_NEWS_PROMPT, AI_NEWS_TEMPLATE, now_ms(), id],
        ).is_ok() {
            migrated += 1;
        }
    }
    migrated
}

/// Scheduled executions are execution records, not user task cards, so they must not consume
/// the workspace task-number sequence (PUCK-xx etc.). New runs get a separate `SCH-*`
/// execution code; this migration also renumbers historical scheduled task rows and restores
/// each workspace's task_seq to the max non-scheduled task number.
fn migrate_scheduled_task_codes(conn: &rusqlite::Connection) -> usize {
    let rows = q(conn, "SELECT * FROM tasks WHERE COALESCE(schedule_id,'')<>'' AND code NOT LIKE 'SCH-%' ORDER BY created_at ASC, id ASC", &[]);
    let mut migrated = 0usize;
    for t in rows {
        let tid = sv(&t, "id");
        let old_code = sv(&t, "code");
        let created = nv(&t, "created_at");
        let old_ws = sv(&t, "workspace");
        let mut new_code = schedule_execution_code(conn, created, &tid);
        let mut new_ws = old_ws.clone();
        if !old_ws.is_empty() {
            let old_path = std::path::PathBuf::from(&old_ws);
            let parent = old_path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let mut new_path = parent.join(&new_code);
            let mut n = 1usize;
            while new_path.exists() && new_path != old_path {
                n += 1;
                new_code = format!("{}-{}", schedule_execution_code(conn, created, &tid), n);
                new_path = parent.join(&new_code);
            }
            if old_path.exists() {
                if let Err(e) = std::fs::rename(&old_path, &new_path) {
                    eprintln!("[schedule] skip code migration {}: rename workspace failed: {}", old_code, e);
                    continue;
                }
            }
            new_ws = new_path.to_string_lossy().to_string();
        }
        if conn.execute("UPDATE tasks SET code=?, workspace=?, updated_at=? WHERE id=?", rusqlite::params![new_code, new_ws, now_ms(), tid]).is_ok() {
            // Keep any stored preview link pointing at the renamed execution code.
            let _ = conn.execute("UPDATE artifacts SET preview_url=REPLACE(preview_url, ?, ?) WHERE task_id=?", rusqlite::params![format!("/preview/{}", old_code), format!("/preview/{}", new_code), tid]);
            migrated += 1;
        }
    }
    if migrated > 0 {
        for g in q(conn, "SELECT id, slug, task_prefix FROM groups", &[]) {
            let gid = sv(&g, "id");
            let prefix = { let slug = sv(&g, "slug"); if slug.is_empty() { sv(&g, "task_prefix") } else { slug.to_ascii_uppercase() } };
            if prefix.is_empty() { continue; }
            let prefix_dash = format!("{}-", prefix);
            let max_seq = q(conn, "SELECT code FROM tasks WHERE group_id=? AND COALESCE(schedule_id,'')=''", &[&gid]).iter()
                .filter_map(|r| { let code = sv(r, "code"); code.strip_prefix(&prefix_dash).and_then(|x| x.parse::<i64>().ok()) })
                .max().unwrap_or(0);
            let _ = conn.execute("UPDATE groups SET task_seq=? WHERE id=?", rusqlite::params![max_seq, gid]);
        }
    }
    migrated
}

fn schedule_execution_code(conn: &rusqlite::Connection, at_ms: i64, seed: &str) -> String {
    let (date, _) = shanghai_date_weekday(at_ms);
    let compact = date.replace('-', "");
    let seed_tail = seed.rsplit('_').next().unwrap_or(seed);
    let tail: String = seed_tail.chars().filter(|c| c.is_ascii_alphanumeric()).take(6).collect::<String>().to_uppercase();
    let base = format!("SCH-{}-{}", compact, if tail.is_empty() { "RUN".to_string() } else { tail });
    let mut candidate = base.clone();
    let mut n = 1usize;
    while q1(conn, "SELECT id FROM tasks WHERE code=?", &[&candidate]).is_some() {
        n += 1;
        candidate = format!("{}-{}", base, n);
    }
    candidate
}

pub fn init(state: &AppState) {
    let conn = state.db.lock().unwrap();
    let now = now_ms();
    let seeded = q1(&conn, "SELECT value FROM settings WHERE key=?", &[&SEED_MARKER_KEY]).is_some();
    if !seeded {
        let active = active_group_id(&conn, &state.cfg);
        let mut created = 0usize;
        for (preset, enabled) in [(PRESET_AI_NEWS, true), (PRESET_WEEKLY, true), (PRESET_FOLLOWUP, false)] {
            if q1(&conn, "SELECT id FROM schedules WHERE preset=? LIMIT 1", &[&preset]).is_some() { continue; }
            let mut base = template_draft(preset, &active);
            base.enabled = enabled;
            match apply_patch(&conn, &state.cfg, base, &json!({})).and_then(|d| insert_draft(&conn, &d)) {
                Ok(_) => created += 1,
                Err(e) => eprintln!("[schedule] seed {} failed: {}", preset, e),
            }
        }
        let _ = conn.execute("INSERT OR REPLACE INTO settings(key, value) VALUES(?, ?)", rusqlite::params![SEED_MARKER_KEY, json!(now).to_string()]);
        eprintln!("[schedule] seeded {} preset schedule(s)", created);
    }
    let migrated = migrate_legacy_weekly_template(&conn);
    if migrated > 0 {
        eprintln!("[schedule] migrated {} legacy weekly report template(s)", migrated);
    }
    let migrated_ai = migrate_legacy_ai_news_template(&conn);
    if migrated_ai > 0 {
        eprintln!("[schedule] migrated {} legacy AI news template(s)", migrated_ai);
    }
    let renumbered = migrate_scheduled_task_codes(&conn);
    if renumbered > 0 {
        eprintln!("[schedule] renumbered {} scheduled task code(s) to SCH-*", renumbered);
    }
    // Repair missing next_run_at (e.g. a row inserted by a test/older build).
    let rows = q(&conn, "SELECT * FROM schedules WHERE next_run_at IS NULL", &[]);
    for row in rows {
        let rule = rule_from_row(&row);
        if let Some(next) = next_run_after(&conn, &rule, now) {
            let _ = conn.execute("UPDATE schedules SET next_run_at=? WHERE id=?", rusqlite::params![next, sv(&row, "id")]);
        }
    }
    let total = q1(&conn, "SELECT COUNT(*) AS n FROM schedules", &[]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    eprintln!("[schedule] initialized: {} schedule(s)", total);
}

pub fn create_schedule(state: &AppState, body: &Value) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let preset = body.get("preset").or_else(|| body.get("template")).and_then(|v| v.as_str()).unwrap_or(PRESET_CUSTOM).trim().to_string();
    if !matches!(preset.as_str(), PRESET_AI_NEWS | PRESET_WEEKLY | PRESET_FOLLOWUP | PRESET_CUSTOM) {
        return Err(format!("不支持的场景：{}", preset));
    }
    let active = active_group_id(&conn, &state.cfg);
    let base = template_draft(&preset, &active);
    let d = apply_patch(&conn, &state.cfg, base, body)?;
    let row = insert_draft(&conn, &d)?;
    Ok(schedule_json(&conn, &row, now_ms()))
}

pub fn update_schedule(state: &AppState, id: &str, body: &Value) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let existing = q1(&conn, "SELECT * FROM schedules WHERE id=?", &[&id]).ok_or("定时任务不存在")?;
    let base = draft_from_row(&existing);
    let d = apply_patch(&conn, &state.cfg, base, body)?;
    let next = next_run_after(&conn, &d.rule, now_ms()).ok_or("无法计算下次触发时间，请检查触发规则")?;
    conn.execute(
        "UPDATE schedules SET name=?, description=?, preset=?, mode=?, rule_kind=?, time_of_day=?, weekday=?, cron_expr=?, group_id=?, project_id=?, workflow=?, prompt=?, output_template=?, title_template=?, options=?, enabled=?, next_run_at=?, updated_at=? WHERE id=?",
        rusqlite::params![
            d.name, d.description, d.preset, d.mode, d.rule.kind, d.rule.time_of_day, d.rule.weekday, d.rule.cron_expr,
            d.group_id, d.project_id, d.workflow, d.prompt, d.output_template, d.title_template, d.options.to_string(),
            if d.enabled { 1 } else { 0 }, next, now_ms(), id,
        ],
    ).map_err(|e| e.to_string())?;
    let row = get_schedule(&conn, id).ok_or("定时任务不存在")?;
    Ok(schedule_json(&conn, &row, now_ms()))
}

pub fn delete_schedule(state: &AppState, id: &str) -> Result<(), String> {
    let conn = state.db.lock().unwrap();
    if get_schedule(&conn, id).is_none() { return Err("定时任务不存在".into()); }
    let _ = conn.execute("DELETE FROM schedule_runs WHERE schedule_id=?", &[&id]);
    conn.execute("DELETE FROM schedules WHERE id=?", &[&id]).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn list_payload(state: &AppState) -> Value {
    let conn = state.db.lock().unwrap();
    let now = now_ms();
    let rows = q(&conn, "SELECT * FROM schedules ORDER BY CASE WHEN enabled=1 THEN 0 ELSE 1 END, created_at ASC", &[]);
    let schedules: Vec<Value> = rows.iter().map(|r| schedule_json(&conn, r, now)).collect();
    let groups: Vec<Value> = q(&conn, "SELECT id, name, slug FROM groups ORDER BY created_at, name", &[]).iter().map(|g| json!({
        "id": sv(g, "id"), "name": sv(g, "name"), "slug": sv(g, "slug"),
    })).collect();
    let enabled = schedules.iter().filter(|s| bv(s, "enabled")).count();
    let next = schedules.iter().filter(|s| bv(s, "enabled")).filter_map(|s| s.get("nextRunAt").and_then(|v| v.as_i64()).map(|t| (t, sv(s, "id"), sv(s, "name")))).min_by_key(|(t, _, _)| *t);
    let running = schedules.iter().filter(|s| bv(s, "running")).count();
    let day_start = shanghai_local_ms(&date_of_days(today_days(now)), 0).unwrap_or(now - 86_400_000);
    let today_runs = q1(&conn, "SELECT COUNT(*) AS n FROM schedule_runs WHERE started_at>=? AND status!='skipped'", &[&day_start]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    let failed_24h = q1(&conn, "SELECT COUNT(*) AS n FROM schedule_runs WHERE started_at>=? AND status='failed'", &[&(now - 86_400_000)]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    json!({
        "schedules": schedules,
        "templates": templates(),
        "groups": groups,
        "now": now,
        "stats": {
            "total": schedules.len(), "enabled": enabled, "running": running,
            "todayRuns": today_runs, "failed24h": failed_24h,
            "nextRunAt": next.as_ref().map(|(t, _, _)| *t),
            "nextScheduleId": next.as_ref().map(|(_, id, _)| id.clone()),
            "nextScheduleName": next.as_ref().map(|(_, _, name)| name.clone()),
        }
    })
}

fn norm_run_status(status: &str) -> &'static str {
    match status.trim() {
        "done" => "done",
        "failed" => "failed",
        "skipped" => "skipped",
        "cancelled" => "cancelled",
        "waiting_input" => "waiting_input",
        "running" => "running",
        _ => "",
    }
}

/// One page of schedule runs + per-status totals. `status` is ignored when empty/unknown so
/// the list page can degrade to "all" instead of returning an error.
fn runs_page(conn: &rusqlite::Connection, schedule_id: &str, limit: usize, offset: usize, status: &str, now: i64) -> (Vec<Value>, usize, Value) {
    let limit = limit.clamp(1, 100) as i64;
    let offset = offset as i64;
    let status = norm_run_status(status);
    let mut counts = Map::new();
    for st in ["running", "waiting_input", "done", "failed", "skipped", "cancelled"] {
        counts.insert(st.into(), json!(0));
    }
    let mut all_total = 0i64;
    for row in q(conn, "SELECT status, COUNT(*) AS n FROM schedule_runs WHERE schedule_id=? GROUP BY status", &[&schedule_id]) {
        let st = sv(&row, "status");
        let n = nv(&row, "n");
        counts.insert(st, json!(n));
        all_total += n;
    }
    counts.insert("all".into(), json!(all_total));
    let (rows, total) = if status.is_empty() {
        let rows = q(conn, "SELECT * FROM schedule_runs WHERE schedule_id=? ORDER BY started_at DESC, rowid DESC LIMIT ? OFFSET ?", &[&schedule_id, &limit, &offset]);
        (rows, all_total as usize)
    } else {
        let total = q1(conn, "SELECT COUNT(*) AS n FROM schedule_runs WHERE schedule_id=? AND status=?", &[&schedule_id, &status])
            .and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0) as usize;
        let rows = q(conn, "SELECT * FROM schedule_runs WHERE schedule_id=? AND status=? ORDER BY started_at DESC, rowid DESC LIMIT ? OFFSET ?", &[&schedule_id, &status, &limit, &offset]);
        (rows, total)
    };
    let runs: Vec<Value> = rows.iter().map(|r| schedule_run_json(conn, r, now)).collect();
    (runs, total, Value::Object(counts))
}

pub fn runs_payload(state: &AppState, id: &str, limit: usize, offset: usize, status: &str) -> Result<Value, String> {
    let conn = state.db.lock().unwrap();
    let now = now_ms();
    let sched = get_schedule(&conn, id).ok_or("定时任务不存在")?;
    let (runs, total, status_counts) = runs_page(&conn, &id, limit, offset, status, now);
    Ok(json!({
        "schedule": schedule_json(&conn, &sched, now),
        "runs": runs, "total": total, "offset": offset, "limit": limit, "status": norm_run_status(status),
        "statusCounts": status_counts, "now": now,
    }))
}

// ---------------------------------------------------------------------------
// Auto-signoff lookup (used by the scheduler's monitor loop)
// ---------------------------------------------------------------------------

pub fn task_auto_signoff(conn: &rusqlite::Connection, task: &Value) -> bool {
    let _ = conn;
    // Scheduled executions are execution records, not user-facing deliverables; they are
    // always auto-signed (no signoff card, never in 待办) regardless of legacy stored options.
    !task.get("schedule_id").and_then(|v| v.as_str()).unwrap_or("").is_empty()
}

/// Schedule metadata for a scheduled internal execution task.
pub fn schedule_for_task(conn: &rusqlite::Connection, task: &Value) -> Option<Value> {
    let sid = task.get("schedule_id").and_then(|v| v.as_str()).unwrap_or("");
    if sid.is_empty() { return None; }
    q1(conn, "SELECT id, name, preset, mode FROM schedules WHERE id=?", &[&sid])
}

// ---------------------------------------------------------------------------
// Task creation + prompt composition
// ---------------------------------------------------------------------------

fn compose_task_prompt(cfg: &Config, sched: &Value, options: &Value, now: i64, start: i64, end: i64, data: &str) -> (String, String) {
    let vars = template_vars_for_sched(cfg, sched, options, now, start, end, data);
    let raw_prompt = sv(sched, "prompt");
    let raw_template = sv(sched, "output_template");
    let title_tpl = { let t = sv(sched, "title_template"); if t.trim().is_empty() { default_title_template(&sv(sched, "preset")).to_string() } else { t } };
    let title = one_line(&render_template(&title_tpl, &vars));
    let mut prompt = render_template(&raw_prompt, &vars);
    if !data.trim().is_empty() && !raw_prompt.contains("{{data}}") {
        prompt.push_str("\n\n");
        prompt.push_str(data);
    }
    let rendered_template = render_template(&raw_template, &vars);
    if !rendered_template.trim().is_empty() {
        prompt.push_str("\n\n【输出模板（必须严格遵守；不得更改章节标题与顺序）】\n");
        prompt.push_str(&rendered_template);
    }
    prompt.push_str("\n\n【本次运行上下文（Puck 平台自动注入）】\n");
    let sid = sv(sched, "id");
    prompt.push_str(&format!("- 定时任务：{}{}\n", sv(sched, "name"), if sid.is_empty() { String::new() } else { format!("（{}）", sid) }));
    prompt.push_str(&format!("- 触发时间：{}（{}，北京时间）\n", shanghai_datetime(now), weekday_cn(shanghai_date_weekday(now).1)));
    prompt.push_str(&format!("- 统计窗口：{} — {}（{}）\n", shanghai_datetime(start), shanghai_datetime(end), window_label(options.get("window").and_then(|v| v.as_str()).unwrap_or("none"))));
    prompt.push_str("- 交付要求：把完整结果写入当前工作区 `answer.md`（覆盖写入，不要写其他无关文件）；完成后输出结构化交付摘要。\n");
    (title, prompt)
}

fn template_vars_for_sched(cfg: &Config, sched: &Value, options: &Value, now: i64, start: i64, end: i64, data: &str) -> HashMap<String, String> {
    let (date, wd) = shanghai_date_weekday(now);
    let (start_date, _) = shanghai_date_weekday(start);
    let (end_date, _) = shanghai_date_weekday(end);
    let kind = options.get("window").and_then(|v| v.as_str()).unwrap_or("none");
    let week_label = if start_date == end_date { start_date.clone() } else { format!("{} ~ {}", start_date, end_date) };
    let scope = options.get("scope").and_then(|v| v.as_str()).unwrap_or("all");
    let scope_label = if scope == "group" { format!("仅工作空间「{}」", sv(sched, "group_id")) } else { "全部工作空间".to_string() };
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("date_compact".into(), date.replace('-', ""));
    vars.insert("date".into(), date);
    vars.insert("weekday".into(), weekday_cn(wd).to_string());
    vars.insert("now".into(), shanghai_datetime(now));
    vars.insert("schedule_name".into(), sv(sched, "name"));
    vars.insert("window_start".into(), shanghai_datetime(start));
    vars.insert("window_end".into(), shanghai_datetime(end));
    vars.insert("window_label".into(), window_label(kind).to_string());
    vars.insert("week_start".into(), start_date);
    vars.insert("week_end".into(), end_date);
    vars.insert("week_label".into(), week_label);
    vars.insert("scope_label".into(), scope_label);
    vars.insert("data".into(), data.to_string());
    vars.insert("owner_name".into(), cfg.owner_name.clone());
    vars
}

async fn create_scheduled_task(state: &AppState, sched: &Value, run_id: &str, title: &str, prompt: &str, scheduled_for: i64) -> Result<Value, String> {
    let gid = sv(sched, "group_id");
    let sid = sv(sched, "id");
    let sname = sv(sched, "name");
    let project_id = { let p = sv(sched, "project_id"); if p.is_empty() { None } else { Some(p) } };
    let workflow = { let w = sv(sched, "workflow"); if w.is_empty() || w == "auto" { None } else { Some(w) } };
    let task = {
        let conn = state.db.lock().unwrap();
        if q1(&conn, "SELECT id FROM groups WHERE id=?", &[&gid]).is_none() { return Err(format!("工作空间不存在：{}", gid)); }
        let requester = json!({"userId": state.cfg.owner_username, "name": state.cfg.owner_name});
        let exec_code = schedule_execution_code(&conn, scheduled_for, run_id);
        let created = crate::routing::create_task(
            state, &conn, &gid, prompt, Some(title), &requester, "schedule", None,
            workflow.as_deref(), project_id.as_deref(), Some(&exec_code),
        );
        let tid = task_id(&created);
        let ts = now_ms();
        let _ = conn.execute(
            "UPDATE tasks SET schedule_id=?, schedule_run_id=?, title_source='schedule', title_note='定时任务固定标题', title_updated_at=?, project_source=CASE WHEN project_source='pending' THEN 'unassigned' ELSE project_source END, updated_at=? WHERE id=?",
            rusqlite::params![sid, run_id, ts, ts, tid],
        );
        let _ = conn.execute("UPDATE schedule_runs SET task_id=? WHERE id=?", rusqlite::params![tid, run_id]);
        add_event(&conn, &tid, "schedule_triggered", &format!("定时任务「{}」触发（计划 {}）", sname, format_run_time(scheduled_for)), Some(json!({
            "scheduleId": sid, "scheduleName": sname, "scheduleRunId": run_id, "scheduledFor": scheduled_for,
            "preset": sv(sched, "preset"), "mode": sv(sched, "mode"),
        })));
        get_task(&conn, &tid).unwrap_or(created)
    };
    crate::pipeline::start_pipeline(state.clone(), task_id(&task));
    Ok(task)
}

// ---------------------------------------------------------------------------
// Context collection (weekly report / custom data-aware tasks)
// ---------------------------------------------------------------------------

fn task_detail_link(conn: &rusqlite::Connection, cfg: &Config, task: &Value) -> String {
    let gid = sv(task, "group_id");
    let (_, slug) = group_meta(conn, &gid);
    task_link(cfg, if slug.is_empty() { &gid } else { &slug }, &sv(task, "code"))
}

fn scope_group_ids(conn: &rusqlite::Connection, sched: &Value, options: &Value) -> Vec<(String, String, String)> {
    let all = q(conn, "SELECT id, name, slug FROM groups ORDER BY created_at, name", &[]);
    let list: Vec<(String, String, String)> = all.into_iter().map(|g| (sv(&g, "id"), sv(&g, "name"), sv(&g, "slug"))).collect();
    let scope = options.get("scope").and_then(|v| v.as_str()).unwrap_or("all");
    if scope == "group" {
        let gid = sv(sched, "group_id");
        list.into_iter().filter(|(id, _, _)| *id == gid).collect()
    } else { list }
}

/// Deterministic platform data snapshot for the weekly report / data-aware custom tasks.
/// Returns `(sections, stats)`; includes Puck tasks/deliverables, current todos and run stats.
fn collect_platform_context(conn: &rusqlite::Connection, cfg: &Config, sched: &Value, options: &Value, start_ms: i64, end_ms: i64) -> (Vec<String>, Value) {
    let scoped = scope_group_ids(conn, sched, options);
    let scope_ids: HashSet<String> = scoped.iter().map(|(id, _, _)| id.clone()).collect();
    let mut sections: Vec<String> = vec![];

    // --- tasks touched in the window (scheduled routine tasks excluded) ---
    let task_rows = q(conn,
        "SELECT * FROM tasks WHERE COALESCE(schedule_id,'')='' AND ((updated_at>=? AND updated_at<?) OR (created_at>=? AND created_at<?) OR (COALESCE(delivered_at,0)>=? AND COALESCE(delivered_at,0)<?) OR (COALESCE(signed_at,0)>=? AND COALESCE(signed_at,0)<?)) ORDER BY updated_at DESC LIMIT 120",
        &[&start_ms, &end_ms, &start_ms, &end_ms, &start_ms, &end_ms, &start_ms, &end_ms]);
    let mut tasks: Vec<Value> = task_rows.into_iter().filter(|t| {
        let gid = { let g = sv(t, "group_id"); if g.is_empty() { "default".to_string() } else { g } };
        scope_ids.contains(&gid)
    }).collect();
    let task_total = tasks.len();
    let created_in_window = tasks.iter().filter(|t| { let ts = nv(t, "created_at"); ts >= start_ms && ts < end_ms }).count();
    let signed_in_window = tasks.iter().filter(|t| { let ts = nv(t, "signed_at"); ts >= start_ms && ts < end_ms }).count();
    let awaiting = tasks.iter().filter(|t| sv(t, "status") == "awaiting_signoff").count();
    tasks.truncate(30);
    let mut task_lines = String::new();
    if tasks.is_empty() {
        task_lines.push_str("- 窗口内没有新的/更新的 Puck 任务。");
    }
    for t in &tasks {
        let tid = task_id(t);
        let gid = sv(t, "group_id");
        let (gname, _) = group_meta(conn, &gid);
        let (wf_label, _) = crate::task_workflow_labels(t);
        let proj = crate::projects::snapshot_of_task(t);
        let proj_name = sv(&proj, "name");
        let summary_raw = { let ts = sv(t, "test_summary"); if ts.trim().is_empty() { sv(t, "builder_summary") } else { ts } };
        let summary = trunc_chars(&one_line(&summary_raw), 220);
        let deliverables: Vec<String> = q(conn, "SELECT name FROM artifacts WHERE task_id=? AND category='deliverable' ORDER BY name LIMIT 6", &[&tid]).iter().map(|a| sv(a, "name")).collect();
        let status = sv(t, "status");
        task_lines.push_str(&format!(
            "- [{}] {} ｜ 状态：{} ｜ 流程：{} ｜ 工作空间：{}{} ｜ 更新：{}\n    链接：{}\n",
            sv(t, "code"), one_line(&sv(t, "title")), crate::routing::status_label(&status), wf_label,
            if gname.is_empty() { gid.clone() } else { gname }, if proj_name.is_empty() { String::new() } else { format!(" ｜ 项目：{}", proj_name) },
            short_datetime(nv(t, "updated_at")), task_detail_link(conn, cfg, t),
        ));
        if !summary.is_empty() { task_lines.push_str(&format!("    摘要：{}\n", summary)); }
        if !deliverables.is_empty() { task_lines.push_str(&format!("    交付物：{}\n", deliverables.join("、"))); }
    }
    if task_total > tasks.len() {
        task_lines.push_str(&format!("- ……另有 {} 个任务未列出。\n", task_total - tasks.len()));
    }
    sections.push(format!("### Puck 任务（窗口内新建/更新，共 {} 个）\n{}", task_total, task_lines.trim_end()));

    // --- current Puck todos (needs human attention) ---
    let mut todo_items: Vec<(String, Value)> = vec![];
    for (gid, _, _) in &scoped {
        let v = crate::build_todos(conn, gid);
        if let Some(arr) = v.get("todos").and_then(|x| x.as_array()) {
            for it in arr { todo_items.push((gid.clone(), it.clone())); }
        }
    }
    let todo_total = todo_items.len();
    let mut todo_lines = String::new();
    if todo_items.is_empty() { todo_lines.push_str("- 当前没有等待你处理的 Puck 待办。"); }
    for (si, (_, it)) in todo_items.iter().take(12).enumerate() {
        let kind = sv(it, "todoKind");
        let code = sv(it, "code");
        let gid = sv(it, "group_id");
        let (_, slug) = group_meta(conn, &gid);
        let url = task_link(cfg, if slug.is_empty() { &gid } else { &slug }, &code);
        let label = match kind.as_str() { "signoff" => "待签收", "failed" => "失败待处理", _ => "待确认" };
        todo_lines.push_str(&format!("- [{} · {}]({}) — {}：{}\n", code, trunc_chars(&link_text(&sv(it, "title")), 44), url, label, trunc_chars(&one_line(&sv(it, "todoHeadline")), 120)));
        let _ = si;
    }
    if todo_total > 12 { todo_lines.push_str(&format!("- ……另有 {} 项待办未列出。\n", todo_total - 12)); }
    sections.push(format!("### 当前待你处理（Puck 待办，共 {} 项）\n{}", todo_total, todo_lines.trim_end()));

    // --- run stats ---
    let run_stats = q1(conn, "SELECT COUNT(*) AS n, COALESCE(SUM(total_tokens),0) AS tokens, COALESCE(SUM(cost_cny),0) AS cost FROM runs WHERE started_at>=? AND started_at<?", &[&start_ms, &end_ms]).unwrap_or(Value::Null);
    let scheduled_runs = q1(conn, "SELECT COUNT(*) AS n FROM schedule_runs WHERE started_at>=? AND started_at<? AND status!='skipped'", &[&start_ms, &end_ms]).and_then(|r| r.get("n").and_then(|v| v.as_i64())).unwrap_or(0);
    let runs_n = nv(&run_stats, "n");
    let tokens = nv(&run_stats, "tokens");
    let cost = run_stats.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let overview = format!(
        "- 平台任务：窗口内新建 {} 个、更新 {} 个、签收 {} 个；当前待签收 {} 个\n- 平台运行：{} 次 · Token {} · 成本 ¥{:.2}；定时任务自动执行 {} 次\n- 当前待你处理：{} 项",
        created_in_window, task_total, signed_in_window, awaiting, runs_n, tokens, cost, scheduled_runs, todo_total
    );
    sections.insert(0, format!("### 平台概览\n{}", overview));
    let stats = json!({
        "taskTotal": task_total, "taskCreated": created_in_window, "taskSigned": signed_in_window,
        "taskAwaiting": awaiting, "todoTotal": todo_total,
        "runCount": runs_n, "tokens": tokens, "costCny": cost, "scheduledRuns": scheduled_runs,
    });
    (sections, stats)
}

/// Build the platform context string for a task-mode schedule (no external chats/integrations
/// in the open-source edition).
async fn build_work_context(state: &AppState, sched: &Value, options: &Value, start_ms: i64, end_ms: i64, now: i64) -> String {
    let _ = now;
    let (sections, _stats) = { let conn = state.db.lock().unwrap(); collect_platform_context(&conn, &state.cfg, sched, options, start_ms, end_ms) };
    format!("【本期工作数据】\n\n{}", sections.join("\n\n"))
}

// ---------------------------------------------------------------------------
// Follow-up reminder digest
// ---------------------------------------------------------------------------

/// Build the deterministic follow-up reminder. Returns None when there is nothing to report
/// and `notifyWhenEmpty` is off (so an empty reminder does not disturb the user).
fn build_followup_digest(conn: &rusqlite::Connection, cfg: &Config, name: &str, group_id: &str, options: &Value, now: i64) -> Option<(String, Value)> {
    let max_items = options.get("maxItems").and_then(|v| v.as_i64()).unwrap_or(6).clamp(1, 20) as usize;
    let stale_hours = options.get("staleHours").and_then(|v| v.as_i64()).unwrap_or(3).clamp(1, 168);
    let notify_empty = options.get("notifyWhenEmpty").and_then(|v| v.as_bool()).unwrap_or(false);
    let scope = options.get("scope").and_then(|v| v.as_str()).unwrap_or("all");
    let gids: Vec<String> = if scope == "group" { vec![group_id.to_string()] } else {
        q(conn, "SELECT id FROM groups ORDER BY created_at, name", &[]).iter().map(|g| sv(g, "id")).collect()
    };
    let gid_set: HashSet<String> = gids.iter().cloned().collect();

    let mut signoffs: Vec<Value> = vec![];
    let mut inputs: Vec<Value> = vec![];
    let mut failed: Vec<Value> = vec![];
    for gid in &gids {
        let v = crate::build_todos(conn, gid);
        for it in v.get("todos").and_then(|x| x.as_array()).into_iter().flatten() {
            match sv(it, "todoKind").as_str() {
                "signoff" => signoffs.push(it.clone()),
                "failed" => failed.push(it.clone()),
                _ => inputs.push(it.clone()),
            }
        }
    }
    signoffs.sort_by_key(|t| t.get("delivered_at").and_then(|v| v.as_i64()).unwrap_or_else(|| nv(t, "updated_at")));
    inputs.sort_by_key(|t| nv(t, "updated_at"));
    failed.sort_by_key(|t| nv(t, "updated_at"));

    let stale_rows = q(conn, "SELECT * FROM tasks WHERE status IN ('queued','building','reviewing','testing') AND updated_at < ? ORDER BY updated_at ASC LIMIT 60", &[&(now - stale_hours * 3600 * 1000)]);
    let mut stale: Vec<Value> = stale_rows.into_iter().filter(|t| {
        let g = { let x = sv(t, "group_id"); if x.is_empty() { "default".to_string() } else { x } };
        gid_set.contains(&g)
    }).collect();
    stale.sort_by_key(|t| nv(t, "updated_at"));
    let n_stale_all = stale.len();
    stale.truncate(max_items);

    let (n_signoff, n_input, n_failed, n_stale) = (signoffs.len(), inputs.len(), failed.len(), n_stale_all);
    let total = n_signoff + n_input + n_failed + n_stale;

    let header_time = format!("{}（{}）", shanghai_datetime(now), weekday_cn(shanghai_date_weekday(now).1));
    let scope_text = if scope == "group" {
        let (gname, _) = group_meta(conn, group_id);
        format!("仅工作空间「{}」", if gname.is_empty() { group_id.to_string() } else { gname })
    } else { "全部工作空间".to_string() };

    if total == 0 {
        if !notify_empty { return None; }
        let text = format!("✅ **{}** · {}\n当前没有需要你跟进的事项。", name, header_time);
        return Some((text, json!({"total": 0, "signoff": 0, "input": 0, "failed": 0, "stale": 0})));
    }

    let mut lines: Vec<String> = vec![
        format!("⏰ **{}** · {}", name, header_time),
        format!("当前有 **{}** 项待跟进（{}）：待签收 {} · 待确认 {} · 失败 {} · 卡住 {}", total, scope_text, n_signoff, n_input, n_failed, n_stale),
        String::new(),
    ];
    let mut suggestions: Vec<String> = vec![];

    let url_for = |it: &Value| -> String {
        let code = sv(it, "code");
        let gid = sv(it, "group_id");
        let (_, slug) = group_meta(conn, &gid);
        task_link(cfg, if slug.is_empty() { &gid } else { &slug }, &code)
    };
    let label_for = |it: &Value, max: usize| -> String { format!("{} · {}", sv(it, "code"), trunc_chars(&link_text(&one_line(&sv(it, "title"))), max)) };

    if n_input > 0 {
        lines.push(format!("**待你确认 / 回复（{}）**", n_input));
        for it in inputs.iter().take(max_items) {
            let headline = trunc_chars(&one_line(&sv(it, "todoHeadline")), 110);
            let detail = if headline.is_empty() { format!("已等待 {}", age_text(now - nv(it, "updated_at"))) } else { format!("{}；已等待 {}", headline, age_text(now - nv(it, "updated_at"))) };
            lines.push(format!("- [{}]({}) — {}", label_for(it, 44), url_for(it), detail));
        }
        if n_input > max_items { lines.push(format!("- ……另有 {} 项", n_input - max_items)); }
        if let Some(first) = inputs.first() { suggestions.push(format!("[{}]({})", label_for(first, 36), url_for(first))); }
        lines.push(String::new());
    }
    if n_signoff > 0 {
        lines.push(format!("**待你签收（{}）**", n_signoff));
        for it in signoffs.iter().take(max_items) {
            let ts = it.get("delivered_at").and_then(|v| v.as_i64()).filter(|v| *v > 0).unwrap_or_else(|| nv(it, "updated_at"));
            let detail = format!("交付于 {}，已等待 {}", short_datetime(ts), age_text(now - ts));
            lines.push(format!("- [{}]({}) — {}", label_for(it, 44), url_for(it), detail));
        }
        if n_signoff > max_items { lines.push(format!("- ……另有 {} 项", n_signoff - max_items)); }
        if let Some(first) = signoffs.first() { suggestions.push(format!("[{}]({})", label_for(first, 36), url_for(first))); }
        lines.push(String::new());
    }
    if n_failed > 0 {
        lines.push(format!("**失败待处理（{}）**", n_failed));
        for it in failed.iter().take(max_items) {
            let err = trunc_chars(&one_line(&sv(it, "todoError")), 100);
            let detail = if err.is_empty() { format!("{} 失败", short_datetime(nv(it, "updated_at"))) } else { format!("{} 失败：{}", short_datetime(nv(it, "updated_at")), err) };
            lines.push(format!("- [{}]({}) — {}", label_for(it, 44), url_for(it), detail));
        }
        if n_failed > max_items { lines.push(format!("- ……另有 {} 项", n_failed - max_items)); }
        if let Some(first) = failed.first() { suggestions.push(format!("[{}]({})", label_for(first, 36), url_for(first))); }
        lines.push(String::new());
    }
    if n_stale > 0 {
        lines.push(format!("**运行中卡住（{}，超过 {} 小时无更新）**", n_stale, stale_hours));
        for t in stale.iter().take(max_items) {
            let code = sv(t, "code");
            let gid = sv(t, "group_id");
            let (_, slug) = group_meta(conn, &gid);
            let url = task_link(cfg, if slug.is_empty() { &gid } else { &slug }, &code);
            let detail = format!("状态：{}；最后更新 {}（已 {}无更新）", crate::routing::status_label(&sv(t, "status")), short_datetime(nv(t, "updated_at")), age_text(now - nv(t, "updated_at")));
            lines.push(format!("- [{} · {}]({}) — {}", code, trunc_chars(&link_text(&one_line(&sv(t, "title"))), 40), url, detail));
        }
        if n_stale > max_items { lines.push(format!("- ……另有 {} 项", n_stale - max_items)); }
        if let Some(first) = stale.first() {
            let gid = sv(first, "group_id"); let (_, slug) = group_meta(conn, &gid);
            suggestions.push(format!("[{} · {}]({})", sv(first, "code"), trunc_chars(&link_text(&one_line(&sv(first, "title"))), 32), task_link(cfg, if slug.is_empty() { &gid } else { &slug }, &sv(first, "code"))));
        }
        lines.push(String::new());
    }
    if !suggestions.is_empty() {
        lines.push(format!("**建议先处理**：{}", suggestions.into_iter().take(3).collect::<Vec<_>>().join("、")));
    }
    lines.push(format!("查看全部待办：{}/#/todos", cfg.public_base_url.trim_end_matches('/')));
    let counts = json!({"total": total, "signoff": n_signoff, "input": n_input, "failed": n_failed, "stale": n_stale});
    Some((lines.join("\n").trim_end().to_string(), counts))
}

// ---------------------------------------------------------------------------
// Run rows + trigger
// ---------------------------------------------------------------------------

fn run_slot(conn: &rusqlite::Connection, schedule_id: &str, scheduled_for: i64) -> Option<Value> {
    q1(conn, "SELECT * FROM schedule_runs WHERE schedule_id=? AND scheduled_for=?", &[&schedule_id, &scheduled_for])
}

fn get_run(conn: &rusqlite::Connection, id: &str) -> Option<Value> {
    q1(conn, "SELECT * FROM schedule_runs WHERE id=?", &[&id])
}

fn advance_next(state: &AppState, schedule_id: &str, now: i64) {
    let conn = state.db.lock().unwrap();
    let Some(row) = get_schedule(&conn, schedule_id) else { return; };
    let rule = rule_from_row(&row);
    let next = next_run_after(&conn, &rule, now);
    let _ = conn.execute("UPDATE schedules SET next_run_at=? WHERE id=?", rusqlite::params![next, schedule_id]);
}

fn record_skipped(state: &AppState, sched: &Value, scheduled_for: i64, trigger: &str, now: i64, reason: &str) -> Value {
    let conn = state.db.lock().unwrap();
    let id = new_id("srun");
    let _ = conn.execute(
        "INSERT OR IGNORE INTO schedule_runs(id,schedule_id,scheduled_for,trigger,status,error,started_at,finished_at) VALUES(?,?,?,?,?,?,?,?)",
        rusqlite::params![id, sv(sched, "id"), scheduled_for, trigger, "skipped", reason, now, now],
    );
    let _ = conn.execute("UPDATE schedules SET last_run_at=?, last_status='skipped', last_error=?, run_count=run_count+1, updated_at=? WHERE id=?", rusqlite::params![now, reason, now, sv(sched, "id")]);
    let row = run_slot(&conn, &sv(sched, "id"), scheduled_for).unwrap_or(Value::Null);
    json!({"run": schedule_run_json(&conn, &row, now), "task": Value::Null})
}

fn finish_run_status(state: &AppState, run_id: &str, schedule_id: &str, status: &str, result: Option<&str>, error: Option<&str>, now: i64) {
    let conn = state.db.lock().unwrap();
    let _ = conn.execute(
        "UPDATE schedule_runs SET status=?, result=COALESCE(?, result), error=?, finished_at=? WHERE id=? AND status IN ('running','waiting_input')",
        rusqlite::params![status, result.map(|x| trunc_chars(x, 8000)), error.map(|x| trunc_chars(x, 1200)), now, run_id],
    );
    let _ = conn.execute(
        "UPDATE schedules SET last_status=?, last_error=? WHERE id=?",
        rusqlite::params![status, error.map(|x| trunc_chars(x, 500)).unwrap_or_default(), schedule_id],
    );
}

async fn dispatch_reminder(state: &AppState, sched: &Value, run_id: &str, now: i64) {
    let sid = sv(sched, "id");
    let options = parse_options(sched);
    let digest = { let conn = state.db.lock().unwrap(); build_followup_digest(&conn, &state.cfg, &sv(sched, "name"), &sv(sched, "group_id"), &options, now) };
    let Some((text, _counts)) = digest else {
        finish_run_status(state, run_id, &sid, "done", Some("没有需要跟进的事项，本次不打扰"), None, now);
        return;
    };
    // The open-source edition has no external chat integration: the digest is stored in the
    // execution record and can be read from the schedule page / API.
    finish_run_status(state, run_id, &sid, "done", Some(&text), None, now);
}

async fn dispatch_task(state: &AppState, sched: &Value, run_id: &str, scheduled_for: i64, now: i64) {
    let sid = sv(sched, "id");
    let options = parse_options(sched);
    let (start, end, win_kind) = window_bounds(&options, now);
    let raw_prompt = sv(sched, "prompt");
    let raw_template = sv(sched, "output_template");
    let preset = sv(sched, "preset");
    let data_needed = preset == PRESET_WEEKLY
        || raw_prompt.contains("{{data}}") || raw_template.contains("{{data}}")
        || (preset == PRESET_CUSTOM && win_kind != "none");
    let data = if data_needed { build_work_context(state, sched, &options, start, end, now).await } else { String::new() };
    let (title, prompt) = compose_task_prompt(&state.cfg, sched, &options, now, start, end, &data);
    match create_scheduled_task(state, sched, run_id, &title, &prompt, scheduled_for).await {
        Ok(task) => {
            let conn = state.db.lock().unwrap();
            let _ = conn.execute("UPDATE schedule_runs SET task_id=? WHERE id=?", rusqlite::params![task_id(&task), run_id]);
            let _ = conn.execute("UPDATE schedules SET last_status='running', last_error='' WHERE id=?", &[&sid]);
        }
        Err(e) => {
            let err = format!("创建任务失败：{}", e);
            finish_run_status(state, run_id, &sid, "failed", None, Some(&err), now);
        }
    }
}

async fn monitor_runs(state: &AppState, now: i64) {
    let runs = { let conn = state.db.lock().unwrap(); q(&conn, "SELECT * FROM schedule_runs WHERE status IN ('running','waiting_input') ORDER BY started_at ASC", &[]) };
    for run in runs {
        let run_id = sv(&run, "id");
        let schedule_id = sv(&run, "schedule_id");
        let task_id = sv(&run, "task_id");
        if task_id.is_empty() { continue; }
        let (task, sched) = {
            let conn = state.db.lock().unwrap();
            (get_task(&conn, &task_id), get_schedule(&conn, &schedule_id))
        };
        let Some(sched) = sched else {
            finish_run_status(state, &run_id, &schedule_id, "failed", None, Some("定时任务已删除"), now);
            continue;
        };
        let Some(task) = task else {
            finish_run_status(state, &run_id, &schedule_id, "failed", None, Some("关联任务不存在"), now);
            continue;
        };
        let status = sv(&task, "status");
        match status.as_str() {
            "awaiting_signoff" => {
                let auto_sign = { let conn = state.db.lock().unwrap(); task_auto_signoff(&conn, &task) };
                let mut done = !auto_sign;
                if auto_sign {
                    let signed = {
                        let conn = state.db.lock().unwrap();
                        crate::routing::complete_signoff(&conn, &task_id, "定时任务交付自动签收", Some(json!({
                            "via": "schedule", "scheduleId": schedule_id, "scheduleRunId": run_id,
                        })), None)
                    };
                    if signed.is_ok() { done = true; }
                    else {
                        let st = { let conn = state.db.lock().unwrap(); get_task(&conn, &task_id).map(|t| sv(&t, "status")).unwrap_or_default() };
                        if st == "done" || st == "archived" || st == "failed" || st == "cancelled" { done = st == "done" || st == "archived"; }
                    }
                }
                if done {
                    let summary = { let ts = sv(&task, "test_summary"); let bs = sv(&task, "builder_summary"); if ts.trim().is_empty() { bs } else { ts } };
                    let text = if summary.trim().is_empty() { "交付已生成".to_string() } else { summary };
                    finish_run_status(state, &run_id, &schedule_id, "done", Some(&text), None, now);
                }
            }
            "done" => {
                let summary = { let ts = sv(&task, "test_summary"); let bs = sv(&task, "builder_summary"); if ts.trim().is_empty() { bs } else { ts } };
                let text = if summary.trim().is_empty() { "交付已生成".to_string() } else { summary };
                finish_run_status(state, &run_id, &schedule_id, "done", Some(&text), None, now);
            }
            "archived" => {
                // Archived is terminal; honour the state it was archived from so a task that
                // was stopped (or failed) before archiving never shows up as a success.
                let from = sv(&task, "archived_from_status");
                if from == "cancelled" {
                    finish_run_status(state, &run_id, &schedule_id, "cancelled", None, Some("任务已停止"), now);
                } else if from == "failed" {
                    let err = { let e = sv(&task, "error"); if e.trim().is_empty() { "任务执行失败".to_string() } else { e } };
                    finish_run_status(state, &run_id, &schedule_id, "failed", None, Some(&err), now);
                } else {
                    let summary = { let ts = sv(&task, "test_summary"); let bs = sv(&task, "builder_summary"); if ts.trim().is_empty() { bs } else { ts } };
                    let text = if summary.trim().is_empty() { "交付已生成".to_string() } else { summary };
                    finish_run_status(state, &run_id, &schedule_id, "done", Some(&text), None, now);
                }
            }
            "failed" => {
                let err = { let e = sv(&task, "error"); if e.trim().is_empty() { "任务执行失败".to_string() } else { e } };
                finish_run_status(state, &run_id, &schedule_id, "failed", None, Some(&err), now);
            }
            "cancelled" => {
                finish_run_status(state, &run_id, &schedule_id, "cancelled", None, Some("任务已停止"), now);
            }
            "needs_input" => {
                if sv(&run, "status") != "waiting_input" {
                    {
                        let conn = state.db.lock().unwrap();
                        let _ = conn.execute("UPDATE schedule_runs SET status='waiting_input' WHERE id=? AND status='running'", &[&run_id]);
                        let _ = conn.execute("UPDATE schedules SET last_status='waiting_input', last_error='' WHERE id=?", &[&schedule_id]);
                    }
                }
            }
            _ => { /* queued / building / reviewing / testing: still running */ }
        }
    }
}

fn trigger_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn run_schedule_locked(state: &AppState, schedule_id: &str, scheduled_for: i64, trigger: &str, manual: bool) -> Result<Value, String> {
    let now = now_ms();
    let sched = { let conn = state.db.lock().unwrap(); get_schedule(&conn, schedule_id) }.ok_or("定时任务不存在")?;
    let rule_kind = sv(&sched, "rule_kind");
    if trigger == "auto" {
        let grace = catch_up_ms(&rule_kind);
        if scheduled_for + grace < now {
            let v = record_skipped(state, &sched, scheduled_for, trigger, now, "服务停机错过触发窗口，已跳过");
            advance_next(state, schedule_id, now);
            return Ok(v);
        }
    }
    // Dedup: the unique (schedule_id, scheduled_for) slot is the idempotency key.
    if let Some(existing) = { let conn = state.db.lock().unwrap(); run_slot(&conn, schedule_id, scheduled_for) } {
        if trigger == "auto" { advance_next(state, schedule_id, now); }
        let conn = state.db.lock().unwrap();
        return Ok(json!({"run": schedule_run_json(&conn, &existing, now), "task": Value::Null}));
    }
    // Overlap guard: only one actively-running run per schedule.
    let active = { let conn = state.db.lock().unwrap(); q1(&conn, "SELECT * FROM schedule_runs WHERE schedule_id=? AND status='running' ORDER BY started_at DESC LIMIT 1", &[&schedule_id]) };
    if active.is_some() {
        if trigger == "auto" {
            let v = record_skipped(state, &sched, scheduled_for, trigger, now, "上一次运行尚未结束，本次跳过");
            advance_next(state, schedule_id, now);
            return Ok(v);
        }
        return Err("上一次运行尚未结束，请稍后再试".into());
    }
    let run_id = new_id("srun");
    let mut insert_err: Option<String> = None;
    let inserted = {
        let conn = state.db.lock().unwrap();
        match conn.execute(
            "INSERT INTO schedule_runs(id,schedule_id,scheduled_for,trigger,status,started_at) VALUES(?,?,?,?,?,?)",
            rusqlite::params![run_id, schedule_id, scheduled_for, trigger, "running", now],
        ) {
            Ok(_) => {
                let _ = conn.execute("UPDATE schedules SET last_run_at=?, last_status='running', last_error='', run_count=run_count+1, updated_at=? WHERE id=?", rusqlite::params![now, now, schedule_id]);
                true
            }
            Err(e) => { insert_err = Some(e.to_string()); false }
        }
    };
    if !inserted {
        // Lost a race on the unique slot: return the existing run.
        let existing = { let conn = state.db.lock().unwrap(); run_slot(&conn, schedule_id, scheduled_for) };
        if let Some(existing) = existing {
            if trigger == "auto" { advance_next(state, schedule_id, now); }
            let conn = state.db.lock().unwrap();
            return Ok(json!({"run": schedule_run_json(&conn, &existing, now), "task": Value::Null}));
        }
        return Err(insert_err.unwrap_or_else(|| "写入运行记录失败".into()));
    }
    if trigger == "auto" { advance_next(state, schedule_id, now); }
    if sv(&sched, "mode") == "reminder" {
        dispatch_reminder(state, &sched, &run_id, now).await;
    } else {
        let _ = manual;
        dispatch_task(state, &sched, &run_id, scheduled_for, now).await;
    }
    let conn = state.db.lock().unwrap();
    let row = get_run(&conn, &run_id).unwrap_or(Value::Null);
    let task = { let tid = sv(&row, "task_id"); if tid.is_empty() { None } else { get_task(&conn, &tid) } };
    let task_card = task.map(|t| crate::task_card(&conn, &t)).unwrap_or(Value::Null);
    Ok(json!({"run": schedule_run_json(&conn, &row, now), "task": task_card}))
}

pub async fn run_schedule_now(state: &AppState, schedule_id: &str) -> Result<Value, String> {
    let now = now_ms();
    monitor_runs(state, now).await;
    let _guard = trigger_lock().lock().await;
    // Manual runs must never be skipped by the catch-up window; use the slot of the actual
    // trigger time (rounded to ms) so two rapid manual clicks are deduped by the unique slot.
    if get_schedule(&state.db.lock().unwrap(), schedule_id).is_none() { return Err("定时任务不存在".into()); }
    run_schedule_locked(state, schedule_id, now, "manual", true).await
}

pub async fn scheduler_tick(state: &AppState) {
    let now = now_ms();
    monitor_runs(state, now).await;
    let _guard = trigger_lock().lock().await;
    let due = {
        let conn = state.db.lock().unwrap();
        q(&conn, "SELECT * FROM schedules WHERE enabled=1 AND next_run_at IS NOT NULL AND next_run_at <= ? ORDER BY next_run_at ASC", &[&now])
    };
    for row in due {
        let sid = sv(&row, "id");
        let at = row.get("next_run_at").and_then(|v| v.as_i64()).unwrap_or(now);
        if let Err(e) = run_schedule_locked(state, &sid, at, "auto", false).await {
            eprintln!("[schedule] due run {} failed: {}", sid, e);
            advance_next(state, &sid, now);
        }
    }
}

pub fn start_scheduler(state: Arc<AppState>) {
    if std::env::var("PUCK_SCHEDULES_DISABLED").ok().as_deref() == Some("1") {
        eprintln!("[schedule] scheduler disabled by PUCK_SCHEDULES_DISABLED=1");
        return;
    }
    let tick_ms = std::env::var("PUCK_SCHEDULE_TICK_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v >= 500).unwrap_or(15_000);
    tokio::spawn(async move {
        // Give the runtime a moment to come up before catching up.
        tokio::time::sleep(Duration::from_secs(3)).await;
        loop {
            scheduler_tick(&state).await;
            tokio::time::sleep(Duration::from_millis(tick_ms)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// Preview (no side effects)
// ---------------------------------------------------------------------------

pub async fn preview(state: &AppState, body: &Value) -> Result<Value, String> {
    let now = now_ms();
    let draft = {
        let conn = state.db.lock().unwrap();
        let existing = body.get("id").and_then(|v| v.as_str()).and_then(|id| get_schedule(&conn, id));
        let base = match existing {
            Some(row) => draft_from_row(&row),
            None => {
                let preset = body.get("preset").or_else(|| body.get("template")).and_then(|v| v.as_str()).unwrap_or(PRESET_CUSTOM).trim().to_string();
                let active = active_group_id(&conn, &state.cfg);
                template_draft(&preset, &active)
            }
        };
        let d = apply_patch(&conn, &state.cfg, base, body)?;
        d
    };
    let (next_run, next_run_label) = {
        let conn = state.db.lock().unwrap();
        let nr = next_run_after(&conn, &draft.rule, now);
        (nr, nr.map(format_run_time).unwrap_or_default())
    };
    let sched = json!({
        "id": "", "name": draft.name, "preset": draft.preset, "mode": draft.mode, "group_id": draft.group_id,
        "workflow": draft.workflow, "prompt": draft.prompt, "output_template": draft.output_template,
        "title_template": draft.title_template, "options": draft.options,
    });
    if draft.mode == "reminder" {
        let digest = { let conn = state.db.lock().unwrap(); build_followup_digest(&conn, &state.cfg, &draft.name, &draft.group_id, &draft.options, now) };
        return Ok(match digest {
            Some((text, counts)) => json!({"mode": "reminder", "digest": text, "counts": counts, "empty": false, "nextRunAt": next_run, "nextRunLabel": next_run_label}),
            None => json!({"mode": "reminder", "digest": "", "counts": {"total": 0}, "empty": true, "nextRunAt": next_run, "nextRunLabel": next_run_label}),
        });
    }
    let (start, end, win_kind) = window_bounds(&draft.options, now);
    let data_needed = draft.preset == PRESET_WEEKLY
        || draft.prompt.contains("{{data}}") || draft.output_template.contains("{{data}}")
        || (draft.preset == PRESET_CUSTOM && win_kind != "none");
    let data = if data_needed { build_work_context(state, &sched, &draft.options, start, end, now).await } else { String::new() };
    let (title, prompt) = compose_task_prompt(&state.cfg, &sched, &draft.options, now, start, end, &data);
    Ok(json!({
        "mode": "task", "title": title, "prompt": prompt,
        "windowKind": win_kind, "windowLabel": window_label(&win_kind),
        "windowStart": start, "windowEnd": end,
        "dataIncluded": !data.is_empty(),
        "outputTemplate": draft.output_template,
        "nextRunAt": next_run, "nextRunLabel": next_run_label,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        init_schema(&conn);
        crate::holidays::seed(&conn);
        conn.execute("INSERT OR IGNORE INTO groups(id,name,slug,description,created_at,updated_at) VALUES('default','默认工作空间','puck','',1,1)", []).unwrap();
        conn
    }

    fn at(date: &str, h: u16, m: u16) -> i64 { shanghai_local_ms(date, h * 60 + m).unwrap() }

    fn rule(kind: &str, time: &str, weekday: Option<i64>, cron: &str) -> Rule {
        Rule { kind: kind.into(), time_of_day: time.into(), weekday, cron_expr: cron.into() }
    }

    #[test]
    fn work_calendar_uses_holidays_and_make_up_workdays() {
        let conn = mem();
        let cal = WorkCalendar::load(&conn);
        let wd = |y: i64, m: i64, d: i64| weekday_of_days(days_from_civil(y, m, d));
        assert!(!cal.is_workday("2027-01-01", wd(2027, 1, 1)), "New Year is a holiday");
        assert!(cal.is_workday("2026-12-31", wd(2026, 12, 31)));
        assert!(cal.is_workday("2026-02-14", wd(2026, 2, 14)), "make-up Saturday is a workday");
        assert!(!cal.is_workday("2026-02-16", wd(2026, 2, 16)), "Spring Festival weekday is off");
        assert!(cal.is_workday("2027-01-31", wd(2027, 1, 31)), "2027 make-up Sunday");
        assert!(cal.is_workday("2026-12-29", wd(2026, 12, 29)));
    }

    #[test]
    fn daily_and_weekly_rules_advance_to_next_occurrence() {
        let conn = mem();
        let daily = rule("daily", "09:00", None, "");
        assert_eq!(next_run_after(&conn, &daily, at("2026-12-29", 8, 59)), Some(at("2026-12-29", 9, 0)));
        assert_eq!(next_run_after(&conn, &daily, at("2026-12-29", 9, 0)), Some(at("2026-12-30", 9, 0)));
        assert_eq!(next_run_after(&conn, &daily, at("2026-12-29", 23, 0)), Some(at("2026-12-30", 9, 0)));
        let weekly = rule("weekly", "09:00", Some(3), "");
        assert_eq!(next_run_after(&conn, &weekly, at("2026-12-30", 10, 0)), Some(at("2027-01-06", 9, 0)));
        assert_eq!(next_run_after(&conn, &weekly, at("2026-12-30", 8, 0)), Some(at("2026-12-30", 9, 0)));
    }

    #[test]
    fn workdays_rule_skips_holidays_and_honours_make_up_days() {
        let conn = mem();
        let r = rule("workdays", "09:30", None, "");
        assert_eq!(next_run_after(&conn, &r, at("2026-12-31", 9, 0)), Some(at("2026-12-31", 9, 30)));
        assert_eq!(next_run_after(&conn, &r, at("2026-12-31", 10, 0)), Some(at("2027-01-04", 9, 30)));
        assert_eq!(next_run_after(&conn, &r, at("2026-01-03", 10, 0)), Some(at("2026-01-04", 9, 30)));
        assert_eq!(next_run_after(&conn, &r, at("2026-12-30", 10, 0)), Some(at("2026-12-31", 9, 30)));
    }

    #[test]
    fn last_workday_rule_is_holiday_aware_and_skips_empty_weeks() {
        let conn = mem();
        let r = rule("weekly_last_workday", "16:00", None, "");
        // 2027-01-01 (Fri) is a holiday, so the last workday of 2026-12-28 week is Thu 12-31.
        assert_eq!(next_run_after(&conn, &r, at("2026-12-29", 10, 0)), Some(at("2026-12-31", 16, 0)));
        assert_eq!(next_run_after(&conn, &r, at("2026-12-31", 17, 0)), Some(at("2027-01-08", 16, 0)));
        // Spring Festival week 2026-02-16..22 has no workday → skipped; next week ends on the
        // make-up Saturday 2026-02-28.
        assert_eq!(next_run_after(&conn, &r, at("2026-02-16", 10, 0)), Some(at("2026-02-28", 16, 0)));
        // The week before Spring Festival ends on make-up Saturday 2026-02-14.
        assert_eq!(next_run_after(&conn, &r, at("2026-02-09", 10, 0)), Some(at("2026-02-14", 16, 0)));
        // National Day week 2026-09-28..10-04 ends on Wed 2026-09-30.
        assert_eq!(next_run_after(&conn, &r, at("2026-09-28", 10, 0)), Some(at("2026-09-30", 16, 0)));
    }

    #[test]
    fn cron_rules_support_lists_ranges_steps_and_raw_weekdays() {
        let conn = mem();
        let r = rule("cron", "", None, "30 9 * * 1-5");
        assert_eq!(next_run_after(&conn, &r, at("2026-12-30", 10, 0)), Some(at("2026-12-31", 9, 30)));
        // Cron follows its own day fields (it does not consult the statutory calendar).
        assert_eq!(next_run_after(&conn, &r, at("2026-12-31", 10, 0)), Some(at("2027-01-01", 9, 30)));
        let weekly = rule("cron", "", None, "0 9 * * 1");
        assert_eq!(next_run_after(&conn, &weekly, at("2026-12-29", 10, 0)), Some(at("2027-01-04", 9, 0)));
        let step = rule("cron", "", None, "*/15 * * * *");
        assert_eq!(next_run_after(&conn, &step, at("2026-12-29", 9, 7)), Some(at("2026-12-29", 9, 15)));
        assert!(validate_cron("30 9 * * 1-5", at("2026-12-29", 10, 0)).is_ok());
        assert!(validate_cron("30 9 * *", at("2026-12-29", 10, 0)).is_err());
        assert!(validate_cron("61 9 * * *", at("2026-12-29", 10, 0)).is_err());
        assert!(validate_cron("0 0 30 2 *", at("2026-12-29", 10, 0)).is_err(), "Feb 30 never occurs");
    }

    #[test]
    fn templates_render_known_variables_and_leave_unknown_ones() {
        let mut vars = HashMap::new();
        vars.insert("date".to_string(), "2026-12-30".to_string());
        vars.insert("schedule_name".to_string(), "日报".to_string());
        assert_eq!(render_template("{{date}} · {{ schedule_name }} · {{unknown}}", &vars), "2026-12-30 · 日报 · {{unknown}}");
        let full = render_template(AI_NEWS_TEMPLATE, &{
            let mut v = HashMap::new();
            v.insert("date".into(), "2026-12-30".into());
            v.insert("window_start".into(), "2026-12-29 09:00".into());
            v.insert("window_end".into(), "2026-12-30 09:00".into());
            v
        });
        assert!(full.starts_with("# AI 行业资讯日报 · 2026-12-30"));
        assert!(full.contains("2026-12-29 09:00 — 2026-12-30 09:00"));
    }

    #[test]
    fn weekly_report_template_matches_personal_email_format() {
        let cfg = Config::load();
        let sched = json!({
            "preset": PRESET_WEEKLY,
            "name": "个人工作周报",
            "group_id": "default",
            "prompt": WEEKLY_PROMPT,
            "output_template": WEEKLY_TEMPLATE,
            "title_template": WEEKLY_DEFAULT_TITLE,
        });
        let now = at("2026-12-31", 16, 0);
        let start = now - 7 * 86_400_000;
        let options = json!({"window": "last_7d"});
        let (title, prompt) = compose_task_prompt(
            &cfg, &sched, &options, now, start, now, "【本期工作数据】\n\n### 测试数据\n- PUCK-1 示例",
        );
        assert_eq!(title, format!("【工作周报】{}-20261231", cfg.owner_name));
        assert!(prompt.contains("**【值班问题】**"), "prompt should carry the personal section format");
        assert!(prompt.contains("-专项\n\n1. **……（专项项目名）**"));
        assert!(prompt.contains("\n-非专项\n\n1. **……（职责或平台名）**"));
        assert!(prompt.contains("**【下周计划】**"));
        assert!(prompt.contains("不要写「本周无」"));
        assert!(!WEEKLY_TEMPLATE.contains("本周概览"));
        assert!(!WEEKLY_TEMPLATE.contains("数据说明"));
        assert!(!prompt.contains("## 一、本周概览"));
        // Open-source data sources only: the prompt references platform data, not external integrations.
        assert!(WEEKLY_PROMPT.contains("Puck 任务与交付物、待办与运行统计"));

        let vars = template_vars_for_sched(&cfg, &sched, &options, now, start, now, "");
        assert_eq!(vars.get("date_compact").map(String::as_str), Some("20261231"));
        let tpl = template_value(PRESET_WEEKLY).unwrap();
        assert_eq!(sv(&tpl, "desc"), WEEKLY_DESC);
        assert_eq!(sv(&tpl, "titleTemplate"), WEEKLY_DEFAULT_TITLE);
    }

    #[test]
    fn legacy_weekly_template_migrates_only_when_untouched() {
        let conn = mem();
        let mut legacy = template_draft(PRESET_WEEKLY, "default");
        legacy.description = LEGACY_WEEKLY_DESC.into();
        legacy.prompt = LEGACY_WEEKLY_PROMPT.into();
        legacy.output_template = LEGACY_WEEKLY_TEMPLATE.into();
        legacy.title_template = LEGACY_WEEKLY_TITLE.into();
        let merged = insert_draft(&conn, &legacy).unwrap();
        let merged_id = sv(&merged, "id");

        let mut customized = legacy.clone();
        customized.prompt = "只汇总 A 项目，保留我自己的写法".into();
        let custom = insert_draft(&conn, &customized).unwrap();
        let custom_id = sv(&custom, "id");

        assert_eq!(migrate_legacy_weekly_template(&conn), 1);
        let row = q1(&conn, "SELECT * FROM schedules WHERE id=?", &[&merged_id]).unwrap();
        assert_eq!(sv(&row, "description"), WEEKLY_DESC);
        assert_eq!(sv(&row, "prompt"), WEEKLY_PROMPT);
        assert_eq!(sv(&row, "output_template"), WEEKLY_TEMPLATE);
        assert_eq!(sv(&row, "title_template"), WEEKLY_DEFAULT_TITLE);

        let kept = q1(&conn, "SELECT * FROM schedules WHERE id=?", &[&custom_id]).unwrap();
        assert_eq!(sv(&kept, "prompt"), "只汇总 A 项目，保留我自己的写法");
        assert_eq!(sv(&kept, "output_template"), LEGACY_WEEKLY_TEMPLATE);
        assert_eq!(sv(&kept, "title_template"), LEGACY_WEEKLY_TITLE);
        assert_eq!(sv(&kept, "description"), LEGACY_WEEKLY_DESC);
        assert_eq!(migrate_legacy_weekly_template(&conn), 0, "migration must be idempotent");
    }

    #[test]
    fn ai_news_template_has_six_boards_and_depth_sections() {
        let cfg = Config::load();
        let sched = json!({
            "preset": PRESET_AI_NEWS,
            "name": "AI 行业资讯日报",
            "group_id": "default",
            "prompt": AI_NEWS_PROMPT,
            "output_template": AI_NEWS_TEMPLATE,
            "title_template": AI_NEWS_DEFAULT_TITLE,
        });
        let now = at("2026-12-30", 9, 0);
        let start = now - 24 * 3600 * 1000;
        let options = json!({"window": "last_24h"});
        let (title, prompt) = compose_task_prompt(&cfg, &sched, &options, now, start, now, "");
        assert_eq!(title, "AI 行业资讯日报 · 2026-12-30");
        for section in [
            "## 一、行业与政策",
            "## 二、模型与前沿",
            "## 三、工具与产品",
            "## 四、落地与用法",
            "## 五、算力与基础设施",
            "## 六、安全与风险",
            "## 趋势研判",
            "## 深读",
            "## 本期覆盖",
        ] {
            assert!(prompt.contains(section), "missing section: {}", section);
        }
        assert!(prompt.contains("热度分 S/A/B"));
        assert!(prompt.contains("一手来源优先"));
        assert!(prompt.contains("本窗口无高热度新增"));
        assert!(prompt.contains("2 家独立可信媒体交叉验证"));
        assert!(prompt.contains("事实（2–3 句"));
        assert!(prompt.contains("- **热度**：S · 依据"));
        assert!(prompt.contains("- **解读**"));
        assert!(prompt.contains("- **跟踪**"));
        assert!(prompt.contains("硬性时间盒"));
        assert!(!prompt.contains("## 重点资讯"), "old flat layout must be gone");
        let tpl = template_value(PRESET_AI_NEWS).unwrap();
        assert_eq!(sv(&tpl, "desc"), AI_NEWS_DESC);
        assert_eq!(tpl["tags"], json!(["六大板块", "官方源优先", "每天"]));
    }

    #[test]
    fn legacy_ai_news_template_migrates_only_when_untouched() {
        let conn = mem();
        let mut legacy = template_draft(PRESET_AI_NEWS, "default");
        legacy.description = LEGACY_AI_NEWS_DESC.into();
        legacy.prompt = LEGACY_AI_NEWS_PROMPT.into();
        legacy.output_template = LEGACY_AI_NEWS_TEMPLATE.into();
        legacy.title_template = AI_NEWS_DEFAULT_TITLE.into();
        let merged = insert_draft(&conn, &legacy).unwrap();
        let merged_id = sv(&merged, "id");

        let mut customized = legacy.clone();
        customized.prompt = "只保留我自己的资讯格式".into();
        let custom = insert_draft(&conn, &customized).unwrap();
        let custom_id = sv(&custom, "id");

        // The first categorized rollout (v2 prompt, final template) must also upgrade.
        let mut v2 = legacy.clone();
        v2.description = AI_NEWS_DESC.into();
        v2.prompt = AI_NEWS_PROMPT_V2.into();
        v2.output_template = AI_NEWS_TEMPLATE.into();
        let v2_row = insert_draft(&conn, &v2).unwrap();
        let v2_id = sv(&v2_row, "id");

        assert_eq!(migrate_legacy_ai_news_template(&conn), 2);
        let row = q1(&conn, "SELECT * FROM schedules WHERE id=?", &[&merged_id]).unwrap();
        assert_eq!(sv(&row, "description"), AI_NEWS_DESC);
        assert_eq!(sv(&row, "prompt"), AI_NEWS_PROMPT);
        assert_eq!(sv(&row, "output_template"), AI_NEWS_TEMPLATE);
        assert_eq!(sv(&row, "title_template"), AI_NEWS_DEFAULT_TITLE);
        let upgraded = q1(&conn, "SELECT * FROM schedules WHERE id=?", &[&v2_id]).unwrap();
        assert_eq!(sv(&upgraded, "prompt"), AI_NEWS_PROMPT);
        assert_eq!(sv(&upgraded, "description"), AI_NEWS_DESC);
        assert_eq!(sv(&upgraded, "output_template"), AI_NEWS_TEMPLATE);

        let kept = q1(&conn, "SELECT * FROM schedules WHERE id=?", &[&custom_id]).unwrap();
        assert_eq!(sv(&kept, "prompt"), "只保留我自己的资讯格式");
        assert_eq!(sv(&kept, "output_template"), LEGACY_AI_NEWS_TEMPLATE);
        assert_eq!(sv(&kept, "description"), LEGACY_AI_NEWS_DESC);
        assert_eq!(migrate_legacy_ai_news_template(&conn), 0, "migration must be idempotent");
    }

    #[test]
    fn scheduled_executions_get_sch_codes_without_consuming_task_sequence() {
        let conn = mem();
        let ts = at("2026-12-29", 15, 0);
        let root = std::env::temp_dir().join(format!("puck-sch-test-{}-{}", now_ms(), std::process::id()));
        let old_ws = root.join("PUCK-99");
        let old_ws_s = old_ws.to_string_lossy().to_string();
        let _ = std::fs::create_dir_all(&old_ws);
        conn.execute("INSERT INTO tasks(id,code,title,prompt,status,group_id,created_at,updated_at) VALUES('t-normal','PUCK-5','普通任务','p','done','default',?,?)", rusqlite::params![ts, ts]).unwrap();
        conn.execute("INSERT INTO tasks(id,code,title,prompt,status,group_id,created_at,updated_at,workspace,schedule_id) VALUES('t-sched','PUCK-99','定时日报','p','done','default',?,?,?,'sch1')", rusqlite::params![ts, ts, old_ws_s]).unwrap();
        conn.execute("UPDATE groups SET task_seq=99 WHERE id='default'", []).unwrap();

        assert_eq!(migrate_scheduled_task_codes(&conn), 1);
        let sched = q1(&conn, "SELECT * FROM tasks WHERE id='t-sched'", &[]).unwrap();
        assert!(sv(&sched, "code").starts_with("SCH-"), "scheduled task must get a separate execution code");
        assert_eq!(sv(&sched, "code"), "SCH-20261229-TSCHED");
        assert_eq!(sv(&sched, "workspace"), root.join("SCH-20261229-TSCHED").to_string_lossy().to_string(), "workspace directory follows the new execution code");
        assert!(!old_ws.exists() && root.join("SCH-20261229-TSCHED").exists(), "workspace must be renamed on disk");
        let normal = q1(&conn, "SELECT * FROM tasks WHERE id='t-normal'", &[]).unwrap();
        assert_eq!(sv(&normal, "code"), "PUCK-5");
        let seq = q1(&conn, "SELECT task_seq FROM groups WHERE id='default'", &[]).unwrap().get("task_seq").and_then(|v| v.as_i64());
        assert_eq!(seq, Some(5), "task_seq must be restored to the max non-scheduled task number");
        assert_eq!(migrate_scheduled_task_codes(&conn), 0, "renumbering must be idempotent");

        // New SCH codes are date-based and never collide with existing codes.
        assert_eq!(schedule_execution_code(&conn, ts, "run_abc123"), "SCH-20261229-ABC123");
        conn.execute("INSERT INTO tasks(id,code,title,prompt,status,group_id,created_at,updated_at) VALUES('t-dup','SCH-20261229-ABC123','x','p','done','default',?,?)", rusqlite::params![ts, ts]).unwrap();
        assert_eq!(schedule_execution_code(&conn, ts, "run_abc123"), "SCH-20261229-ABC123-2", "collision gets a numeric suffix");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn window_bounds_cover_rolling_and_calendar_windows() {
        let now = at("2026-12-29", 11, 30); // Tuesday
        let (s, e, k) = window_bounds(&json!({"window": "last_7d"}), now);
        assert_eq!(k, "last_7d");
        assert_eq!(e, now);
        assert_eq!(e - s, 7 * 86_400_000);
        let (s, e, _) = window_bounds(&json!({"window": "this_week"}), now);
        assert_eq!(s, at("2026-12-28", 0, 0));
        assert_eq!(e, now);
        let (s, e, _) = window_bounds(&json!({"window": "last_calendar_week"}), now);
        assert_eq!(s, at("2026-12-21", 0, 0));
        assert_eq!(e, at("2026-12-28", 0, 0));
        let (s, e, k) = window_bounds(&json!({"window": "none"}), now);
        assert_eq!(k, "none");
        assert_eq!((s, e), (now, now));
    }

    #[test]
    fn draft_validation_defaults_and_rejects_bad_rules() {
        let conn = mem();
        let cfg = Config::load();
        let base = template_draft(PRESET_AI_NEWS, "default");
        let d = apply_patch(&conn, &cfg, base.clone(), &json!({"name": "我的日报", "timeOfDay": "8:05"})).unwrap();
        assert_eq!(d.name, "我的日报");
        assert_eq!(d.rule.time_of_day, "08:05");
        assert_eq!(d.rule.kind, "daily");
        assert_eq!(d.options["window"], "last_24h");
        assert_eq!(d.options["autoSignoff"], true);
        assert!(d.title_template.starts_with("AI 行业资讯日报"));
        assert!(apply_patch(&conn, &cfg, base.clone(), &json!({"timeOfDay": "25:00"})).is_err());
        assert!(apply_patch(&conn, &cfg, base.clone(), &json!({"ruleKind": "weekly"})).is_err());
        assert!(apply_patch(&conn, &cfg, base.clone(), &json!({"ruleKind": "cron", "cronExpr": "bad"})).is_err());
        assert!(apply_patch(&conn, &cfg, base.clone(), &json!({"workflow": "nope"})).is_err());
        assert!(apply_patch(&conn, &cfg, base.clone(), &json!({"workflow": "dev"})).is_err(), "human-gate workflows are not allowed for schedules");
        assert!(apply_patch(&conn, &cfg, base, &json!({"name": "   "})).is_err());
        let custom = template_draft(PRESET_CUSTOM, "default");
        assert!(apply_patch(&conn, &cfg, custom.clone(), &json!({"name": "x"})).is_err());
        let ok = apply_patch(&conn, &cfg, custom, &json!({"name": "x", "prompt": "写一份摘要"})).unwrap();
        assert_eq!(ok.options["autoSignoff"], true);
        assert_eq!(ok.options["window"], "none");
        let follow = template_draft(PRESET_FOLLOWUP, "default");
        let f = apply_patch(&conn, &cfg, follow, &json!({"name": "跟进", "options": {"staleHours": 5}})).unwrap();
        assert_eq!(f.mode, "reminder");
        assert_eq!(f.options["staleHours"], 5);
        assert!(apply_patch(&conn, &cfg, template_draft(PRESET_FOLLOWUP, "default"), &json!({"options": {"staleHours": 0}})).is_err());
    }

    #[test]
    fn inserted_schedule_exposes_next_run_label_and_defaults() {
        let conn = mem();
        let cfg = Config::load();
        let d = apply_patch(&conn, &cfg, template_draft(PRESET_WEEKLY, "default"), &json!({})).unwrap();
        let row = insert_draft(&conn, &d).unwrap();
        let v = schedule_json(&conn, &row, now_ms());
        assert_eq!(v["ruleLabel"], "每周最后一个工作日 16:00");
        assert_eq!(v["modeLabel"], "Agent 任务");
        assert_eq!(v["groupId"], "default");
        assert_eq!(v["groupName"], "默认工作空间");
        assert!(v["nextRunAt"].as_i64().unwrap() > now_ms());
        assert!(v["nextRunLabel"].as_str().unwrap().contains('周'));
        assert_eq!(v["enabled"], true);
    }

    #[test]
    fn followup_digest_collects_todos_and_stale_tasks() {
        let conn = mem();
        let now = at("2026-12-30", 9, 30);
        let insert = |id: &str, code: &str, title: &str, status: &str, updated: i64, delivered: Option<i64>| {
            conn.execute(
                "INSERT INTO tasks(id,code,title,prompt,status,group_id,created_at,updated_at,delivered_at) VALUES(?,?,?,?,?,?,?,?,?)",
                rusqlite::params![id, code, title, "p", status, "default", updated, updated, delivered],
            ).unwrap();
        };
        insert("t1", "PUCK-1", "待签收任务", "awaiting_signoff", now - 2 * 3600_000, Some(now - 2 * 3600_000));
        insert("t2", "PUCK-2", "待确认任务", "needs_input", now - 3 * 3600_000, None);
        insert("t3", "PUCK-3", "失败任务", "failed", now - 4 * 3600_000, None);
        conn.execute("UPDATE tasks SET error='构建失败' WHERE id='t3'", []).unwrap();
        insert("t4", "PUCK-4", "卡住任务", "building", now - 5 * 3600_000, None);
        insert("t5", "PUCK-5", "正常进行中", "building", now - 600_000, None);
        let cfg = Config::load();
        let opts = json!({"maxItems": 6, "staleHours": 3, "notifyWhenEmpty": false, "scope": "all"});
        let (text, counts) = build_followup_digest(&conn, &cfg, "待跟进提醒", "default", &opts, now).expect("digest");
        assert!(text.contains("待跟进提醒"));
        assert!(text.contains("PUCK-1") && text.contains("待你签收（1）"));
        assert!(text.contains("PUCK-2") && text.contains("待你确认 / 回复（1）"));
        assert!(text.contains("PUCK-3") && text.contains("失败：构建失败"));
        assert!(text.contains("PUCK-4") && text.contains("运行中卡住（1"));
        assert!(!text.contains("PUCK-5"), "recent running task should not be reported as stale");
        assert_eq!(counts["total"], 4);
        assert_eq!(counts["signoff"], 1);
        assert_eq!(counts["input"], 1);
        assert_eq!(counts["failed"], 1);
        assert_eq!(counts["stale"], 1);

        // Empty reminder: silent by default, explicit message when notifyWhenEmpty is on.
        let conn2 = mem();
        assert!(build_followup_digest(&conn2, &cfg, "提醒", "default", &opts, now).is_none());
        let on = json!({"maxItems": 6, "staleHours": 3, "notifyWhenEmpty": true, "scope": "all"});
        let (empty_text, empty_counts) = build_followup_digest(&conn2, &cfg, "提醒", "default", &on, now).unwrap();
        assert!(empty_text.contains("没有需要你跟进的事项"));
        assert_eq!(empty_counts["total"], 0);
    }

    #[test]
    fn auto_signoff_is_always_true_for_scheduled_executions() {
        let conn = mem();
        assert!(task_auto_signoff(&conn, &json!({"schedule_id": "s1"})));
        assert!(task_auto_signoff(&conn, &json!({"schedule_id": "missing"})));
        assert!(!task_auto_signoff(&conn, &json!({})));
    }

    #[test]
    fn runs_page_paginates_and_filters_by_status() {
        let conn = mem();
        let base = at("2026-12-29", 9, 0);
        // 12 runs: 9 done, 1 skipped, 2 failed; r12 is the newest.
        for i in 0..12 {
            let status = if i >= 10 { "failed" } else if i == 9 { "skipped" } else { "done" };
            let id = format!("r{:02}", i + 1);
            let sf = base + (i as i64) * 60_000;
            conn.execute("INSERT INTO schedule_runs(id,schedule_id,scheduled_for,trigger,status,result,started_at,finished_at) VALUES(?,'s1',?,'auto',?,?,?,?)",
                rusqlite::params![id, sf, status, format!("result {}", i), sf, sf + 1000]).unwrap();
        }
        let now = base + 3_600_000;
        let (page1, total, counts) = runs_page(&conn, "s1", 8, 0, "", now);
        assert_eq!(total, 12);
        assert_eq!(page1.len(), 8);
        assert_eq!(sv(&page1[0], "id"), "r12");
        assert_eq!(counts["all"], 12);
        assert_eq!(counts["done"], 9);
        assert_eq!(counts["failed"], 2);
        assert_eq!(counts["skipped"], 1);
        let (page2, total2, _) = runs_page(&conn, "s1", 8, 8, "", now);
        assert_eq!(total2, 12);
        assert_eq!(page2.len(), 4);
        assert_eq!(sv(&page2[3], "id"), "r01");
        let (fails, fail_total, _) = runs_page(&conn, "s1", 8, 0, "failed", now);
        assert_eq!(fail_total, 2);
        assert_eq!(fails.len(), 2);
        assert!(fails.iter().all(|r| sv(r, "status") == "failed"));
        let (all_unknown, unknown_total, _) = runs_page(&conn, "s1", 8, 0, "bogus", now);
        assert_eq!(unknown_total, 12);
        assert_eq!(all_unknown.len(), 8);
    }
}
