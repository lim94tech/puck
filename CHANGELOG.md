# Changelog

## Unreleased — 个人网站登录凭据

### 个人管理 / 网站登录

- 侧栏底部用户卡片新增「个人管理」入口（`#/me`），用于存放仅属于当前登录用户的配置，不随工作空间切换或共享给团队；团队空间「工具与技能」保持 MCP 服务器 / Skills 两个 tab。
- 新增「网站登录」凭据管理：登记站点名称、适用域名、登录入口 URL、用户名、密码、用户名/密码/提交按钮选择器、备注与启停。密码以 **AES-256-GCM** 加密落库（`v1:` + base64 nonce/ciphertext/tag），密钥存于 `data/browser-credentials.key`（0600），也可用 `PUCK_BROWSER_CRED_KEY` 注入 32 字节 base64 密钥；接口只返回 `hasPassword` 与占位名，不回显密码或密文。
- 凭据按 `user_id` 隔离，SQLite 表 `browser_credentials`（旧行启动时回填 owner）；个人凭据变更后会同步刷新该用户所有工作空间的 Playwright MCP 配置。
- 运行时为每个工作空间生成 `data/browser-secrets/<group>-<user>.env`（目录 0700、文件 0600），并把 `--secrets <path>` 追加到该工作空间 Playwright MCP 的 args；没有启用凭据时自动移除文件与参数。
- 角色上下文新增登录说明：Agent 访问登记站点被重定向到登录页时，用占位名调用 `browser_fill_form` / `browser_type`，Playwright 在页面中替换为真实值，并在工具输出与 snapshot 中脱敏为 `<secret>KEY</secret>`。登录页阶段提示词禁止 `browser_evaluate`、`browser_run_code_unsafe`、`browser_console_messages`、`browser_take_screenshot`、网络请求查看与读取输入框 value，避免绕过脱敏；短信/扫码/MFA 等二次验证会停止并报告，不自动绕过。
- dotenv 写入采用「单引号 → 反引号 → 双引号（仅无引号/反斜杠冲突）」策略，不依赖反斜杠转义（Playwright 的 dotenv 解析器不会反转义 `\"` / `\\`）；无法无损表达的值在保存时拒绝。

### API / 文档

- 新增 `GET/POST /api/browser-logins`、`PUT/DELETE /api/browser-logins/{id}`；`/api/capabilities` 不再混入个人凭据。
- API / README 增补个人管理入口与网站登录凭据说明。

## Unreleased — 2026-12-29 下午同步

### 运行 trace：Skill / MCP 步骤区分

- 执行过程抽屉将 **Skill 步骤**（`skill` 工具调用，紫色）与 **MCP 步骤**（原生 `mcp__*` 工具、经 `mcporter call` 或 opencode `execute` 的 `tools[...]` 桥接调用，绿色）作为独立步骤类型展示，不再混在通用“工具 / Shell”里。
- Skill / MCP 步骤带专属图标、左侧强调线、头部渐变与能力徽标（含 Skill 名、MCP 服务器 / 工具名及 mcporter / execute 来源）；原生 MCP 与 Skill 行不再重复显示泛化工具徽标。
- 新增“步骤类型”筛选：全部 / Skill / MCP，并显示各自步骤数；切换运行自动回到全部，无对应步骤时显示空态。
- 运行详情、执行中页面与定时任务执行记录中的 MCP / Skills 清单标注为“已挂载 / 可用”，与时间线中的实际调用步骤区分。

### 执行中（Running）

- 新增侧栏「任务 → 执行中」页面（`#/running`）与 `GET /api/running`：只列出执行中的普通任务（`queued/building/reviewing/testing`）与 `running` 状态的定时执行。
- 普通任务卡片展示当前 `activeRun`，定时任务卡片展示 `executionRuns`：角色、CLI（executor）、模型、思考强度、MCP、Skills、工具调用次数、思考字数、上下文占用与已执行时长；可一键打开执行过程抽屉（trace），无需先进入任务详情。
- Run 元数据在 run 创建时即写入 `runs.meta`（`executor/model/reasoning/mcpServers/skills`），完成时补 `toolCalls/thoughtChars/tokens` 等；上线前的历史运行缺少这些字段时显示「未记录」。
- 侧栏「执行中」入口带活跃数量角标（原「任务」入口的活跃角标迁移至此）。

### 多格式产物预览

- 新增共享 `ArtifactViewer`，接入产物库预览、独立阅读页（`#/preview/...`）与任务详情「产物」tab。
- 新增 Word（`.docx`，`docx-preview`）、Excel（`.xlsx`/`.xls`，`xlsx`）、PPT（`.pptx`，`pptx-preview`）、PDF（`pdfjs-dist` Canvas 阅读器）、HTML（沙箱 iframe）、CSV 与 TSV 预览；保留 Markdown、JSON/YAML/TOML 折叠树、图片与 draw.io。
- Office/PDF 解析器按需懒加载；二进制原件通过 `GET /api/tasks/{id}/artifacts/{aid}?raw=1` 以内联 MIME 返回。HTML 预览使用 `sandbox` iframe（不含 `allow-same-origin`），并支持网页预览 / 源码切换。
- 预览面板全宽 / 全高；任务详情与阅读页保持单层滚动；任务轮询时保持选中产物对象稳定并隔离 viewer 重复触发；Word 按容器宽度自适应缩放；Word / PDF 的 `ResizeObserver` 回调改用 `requestAnimationFrame` 调度并跳过重复值，消除 ResizeObserver loop 警告。
- 懒加载 chunk 使用稳定文件名，静态资源缓存区分带 hash 资产（`immutable`）与稳定 chunk（`no-cache`）；新增旧页面 `vite:preloadError` 一次自动刷新兜底与下载回退提示。

### 产物库与清理

- 产物库按来源拆为「普通任务产物」/「定时任务产物」两个互斥 tab；`GET /api/artifacts` 纳入定时执行产物并返回 `source`、`is_schedule`、`schedule_id`、`schedule_name`、`workflow`、`workflow_label`、`task_status`、`task_status_label`、`task_created_at`，以及 `bySource/byWorkflow/byStatus` 统计（原有 `byCategory/byKind` 保留）。
- 支持按任务类型（工作流）、任务状态、产物分类、文件类型、时间范围与关键词筛选 / 搜索；分组、分页、预览与上一份 / 下一份均在当前 tab 内生效。
- 新增 `DELETE /api/artifacts/{id}` 单份删除与 `POST /api/artifacts/cleanup` 条件批量清理（`dryRun` 预览匹配数、预计释放空间与匹配示例；确认后删除；失败项返回原因）；清理范围固定为当前 tab，不跨类删除。
- 新增工作空间设置 `scheduleArtifactRetentionDays`（数据库列 `groups.schedule_artifact_retention_days`，默认 30，范围 0–3650，`0`=不自动清理）；后台清理只删除超过保留天数且所属任务非执行中的定时任务产物，普通任务产物仅手动清理；清理间隔由 `PUCK_ARTIFACT_RETENTION_INTERVAL_MS` 控制（默认 1 小时，启动约 15 秒后首轮）。
- 删除只允许任务工作区内的普通文件：拒绝绝对路径、`..`、符号链接与目录；文件或工作区已不存在时仍可清理对应产物记录；工作区外的副本不受影响。

### 定时任务

- AI 行业资讯日报升级为六大板块（行业与政策 / 模型与前沿 / 工具与产品 / 落地与用法 / 算力与基础设施 / 安全与风险），附今日速览、板块观察、趋势研判、深读、值得关注、本期覆盖 / 编辑说明；官方一手来源优先，媒体需独立交叉验证并附链接，热度分 S/A/B 并写可核验依据；提示词内置 ≤10 分钟硬时间盒（检索 ≤7 分钟、写作 3 分钟，到 8 分钟立即停止检索并按现有素材成稿）与并行抓取要求。
- 个人工作周报改为固定邮件格式：【值班问题】/【本周工作】（`-专项`、`-非专项` → 项目 → `a./b.` 进展）/【下周计划】；标题模板改为 `【工作周报】{{owner_name}}-{{date_compact}}`，新增 `{{date_compact}}` 变量；不再输出旧七段结构与表格。
- 旧版默认 AI 日报 / 周报模板在启动时自动迁移，仅迁移完全未改动的默认行（含 AI 日报 v1/v2 中间版本），自定义配置保留；迁移幂等。
- 定时执行使用独立执行编号 `SCH-YYYYMMDD-XXXXXX`（6 位字母数字来自运行 ID 尾段，冲突追加 `-2` 等），不调用任务编号序列、不消耗工作空间 `task_seq`；历史定时任务编号在启动时迁移为 `SCH-*`，同步重命名工作区并回填 `task_seq`，迁移幂等。
- 定时任务执行记录与 `/api/running` 返回 `executionRuns`：每次 Agent 运行的角色、CLI、模型、思考强度、MCP、Skills、工具数、思考字数、token、状态与时间；执行记录内新增「执行过程」卡并可一键打开 trace；同时返回 `requesterName`、`scheduleName`、`taskCode`（`SCH-*`）。
- 定时任务产物进入产物库「定时任务产物」tab，与普通任务产物完全分开；支持保留天数与自动清理。

### 工作流与自动分类

- `diagnose` 关键词兜底扩展：补充「排查问题 / 排查故障 / 排查异常 / 问题排查 / 排查下 / 帮我排查 / 帮忙排查 / 什么情况 / 怎么回事 / 什么原因 / 啥情况 / 咋回事 / 查一下为什么 / 查下为什么 / 看看为什么 / 看下为什么 / 查查原因」等排查类短语；**裸「排查」仍不收录**，保留开发动作守卫（如「写一个排查脚本」不判为 `diagnose`）。
- 语义分类失败时自动重试一次（两次尝试、间隔约 0.8 秒，日志记录 attempt）；两次都失败才回退项目默认工作流与关键词规则；分类器 prompt 补充排查类示例。

### 侧栏与导航

- 侧栏改为固定顶部（品牌 / 空间切换）+ 独立滚动菜单 + 固定底部（反馈 / 运行时状态 / 用户）。
- 一级菜单分组强化为 14px / 650 并带图标、可折叠；子菜单缩进并带细竖线；「新建任务」移入「任务」子菜单，不再占用侧栏顶部主按钮。
- 桌面端（≥961px）可收起为 80px 图标 rail，状态持久化：分组以图标 + 分隔线展示，空间切换只保留独立无框 Logo，新建任务为加号按钮，底部状态合并为双灯胶囊；移动端（≤960px）保持抽屉并隐藏收起按钮。
- 设置分组统一命名为「空间设置」，设置子项继续作为侧栏子菜单。

### 文档与同步约定

- README / README.en 补充执行中、多格式预览、产物清理、侧栏 rail 等能力说明，并在显著位置加入「GitHub 同步」约定。
- CONTRIBUTING 与 docs/DEVELOPMENT 新增上游同步 / 发布流程：上游主仓（内部全功能版）的每次修改必须同步到本开源仓并推送到 GitHub `main`（纯内部专属集成除外），完成开源适配、测试与 CI；只改上游、不同步开源仓的提交视为未完成。
- 更新 API / CONFIGURATION / SCHEDULED_TASKS / WORKFLOWS / ARCHITECTURE / DEVELOPMENT 文档，补充执行中、产物清理、保留策略、SCH 编号、`executionRuns`、AI 日报六大板块、周报邮件格式与诊断重试说明。

### 升级与兼容性

- 新增 DB 列 `groups.schedule_artifact_retention_days`（默认 30）；启动时自动补列。
- 启动迁移（均幂等）：历史定时执行编号改为 `SCH-*` 并回填任务序号；旧默认 AI 日报 / 周报模板升级；旧运行缺少执行环境元数据时界面显示「未记录」。
- 新增 API：`GET /api/running`、`POST /api/artifacts/cleanup`、`DELETE /api/artifacts/{id}`、`GET /api/tasks/{id}/artifacts/{aid}?raw=1`；`GET /api/artifacts`、`GET /api/schedules`、`GET /api/schedules/{id}/runs` 与任务卡片字段扩展。
- 验证：发布前运行 `cargo test`、`cargo check`、`npm test`、`npm run build`；具体测试数量与结果以仓库实际输出为准。

## Unreleased — 定时任务与导航/页面重构（2026-12-29）

### Scheduled tasks (定时任务)

- New `#/schedules` page: platform-level scheduled automation with daily / workdays / weekly / last-workday-of-week / 5-field cron triggers in `Asia/Shanghai`, using the statutory holiday calendar plus make-up workdays (`holiday_calendar.workdays`).
- Two execution modes: `task` creates an internal auto-signed task (fixed title + rendered prompt + optional data injection) whose results and artifacts live in the schedule's execution record; `reminder` deterministically summarizes pending tasks (signoff / confirmation / failed / stuck) without calling a model.
- Four presets: AI industry news digest, personal weekly report, follow-up reminder and custom task. Weekly reports inject Puck tasks/deliverables, current todos and run statistics.
- Reliability: `(schedule_id, scheduled_for)` idempotency, catch-up windows, missed-run `skipped`, overlap protection, failure/stopped/needs-input state synced to execution records, automatic archive after workspace retention.
- Execution records: paginated (8 per page), status filters with counts, expandable Markdown result + artifact preview/download.
- New schema: `schedules`, `schedule_runs`; `tasks.schedule_id` / `schedule_run_id`; internal scheduled tasks are excluded from todos/tasks/archived/artifacts/overview/sessions/usage task options.
- No external chat or internal ticket integration: task and reminder results stay in the workbench.

### Navigation and workbench

- Sidebar reorganized into 总览 (standalone) + 任务 / 资源 / 统计 / 设置 groups; group headers collapse with persisted state and auto-expand when navigating into them.
- 智能体 merges 子 Agent and 工作流 into one entry with tabs (`/agents?tab=roles|workflows`); legacy `/workflows` and `/capabilities?tab=…` links still work.
- Settings sub-tabs moved to sidebar sub-items (工作空间 / 运行策略 / 执行器与 Runtime, `?tab=` driven); legacy `?tab=group` still maps to workspace.
- Scheduled-task page uses a master-detail layout (task list + selected task detail), single-line summary strip, full-page editor (`#/schedules/new`, `#/schedules/:id/edit`) and mobile list↔detail navigation.
- Scheduled artifact preview hides the internal task code and links back to the schedule execution record.

### Tests

- Rust: `36 lib + 257 bin = 293 passed` (adds schedule tests: work calendar/holidays, daily/workdays/weekly/last-workday/cron next-run, templates, windows, validation, digest, auto-signoff, pagination/status filter).
- Web: `npm test` and `npm run build` pass.

## 0.3.2 — Open-source edition (2026-12-29)

First public, self-hosted release of Puck.

### Highlights

- Full multi-agent workbench: tasks, six editable workflows, stage engine, human gates, diagnostics, E2E verification, artifacts, usage/pricing, feedback, archiving and workspace lifecycle.
- Four coding-agent executors (DSH ACP, opencode ACP, pi RPC, Codex CLI) with per-role model/reasoning configuration and platform MCP/Skills injection.
- Platform/Runtime split with a standalone `puck-runtime` execution plane.
- Git-branch deliverable verification (`git_branch`), including pushed-remote checks.
- Isolated E2E verification (`puck.verify.json` + `./puck-verify`) with evidence-bound report gates and local/deploy modes.

### Open-source cleanup

- Removed internal chat-platform, internal ticket/release-audit and internal service integrations, plus their modules, configuration, database tables and tests.
- Removed historical reports, research archives, internal screenshots, deployment notes and runtime data from the repository.
- Repackaged the tree as `server/` + `web/` + `scripts/` + `docs/`.
- Generalized default workspace/task prefixes, identities and test fixtures; no credentials, internal URLs, employee data or real customer data remain.
- Added MIT license, README (Chinese/English), architecture/configuration/workflows/executors/verification/development/API docs, contributing/security/conduct guides and CI.
