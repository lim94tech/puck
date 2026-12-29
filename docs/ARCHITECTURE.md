# 架构

Puck 由 **Platform（控制面）** 与 **Runtime（执行面）** 两部分组成，二者在默认部署中是两个 Rust 进程，也可以单进程运行。

```text
Browser (SolidJS workbench)
   │  HTTP /api/* + SSE /api/events
   ▼
┌──────────────────────────── puck-server (Platform) ────────────────────────────┐
│ axum HTTP API · SQLite (WAL) · 任务/项目/工作流/阶段引擎 · 角色配置 · MCP/Skills  │
│ 执行中 · 定时任务/执行过程 · 产物库/多格式预览/清理与保留 · 用量/成本 · 反馈      │
│ 自动归档 · 工作空间磁盘治理 · 静态前端托管                                      │
└───────────────────────────────────┬─────────────────────────────────────────────┘
                                    │ HTTP NDJSON /v1/execute（PUCK_RUNTIME_URL）
                                    ▼
┌──────────────────────────── puck-runtime (Execution Plane) ────────────────────┐
│ 执行器适配：DSH ACP / opencode ACP / pi RPC / Codex CLI                         │
│ 采集 thought/tool/command/output/token；上下文与模型配置；按 run 取消            │
└────────────────────────────────────────────────────────────────────────────────┘
                                    │ 子进程
                                    ▼
                 dsh / opencode / pi / codex 安装与登录状态由宿主环境提供
```

## 组件职责

### Platform（`server/`，二进制 `puck-server`）

- **API 与静态资源**：`main.rs` 注册 `/api/*`、`/healthz`、SSE `/api/events`，并把 `web/dist` 作为 SPA 托管（hash 路由）；包含 `/api/running`、产物列表 / 清理 / 单删、`GET /api/tasks/{id}/artifacts/{aid}?raw=1` 内联原始字节与定时产物保留 sweeper。
- **持久化**：`db.rs` 管理 SQLite schema、迁移辅助、设置、工作空间、任务、运行、会话、事件、产物、阶段、验证环境与运行、交付项等；`storage.rs` 管理归档工作区回收与共享 Git 对象缓存。
- **任务与协作**：`routing.rs` 负责任务创建、自动工作流分类、标题、人工动作（签收/退回/重开/重试/停止/归档）和主 Agent Session；`titles.rs` 负责 AI 标题提炼。
- **执行中与运行元数据**：`pipeline.rs` 在 run 创建时把 `executor/model/reasoning/mcpServers/skills` 写入 `runs.meta`（完成后补 `toolCalls/thoughtChars/tokens`），`main.rs` 组装 `activeRun` / `executionRuns`，供 `#/running`、定时任务执行记录与任务卡片使用。
- **工作流**：`workflows.rs` 定义内置工作流与阶段编译/校验；`stage_engine.rs` 执行阶段计划、返工、人工门、诊断分支、部署门、E2E 豁免与运行中插话。
- **定时任务**：`schedules.rs` 负责触发规则 / Cron（引用 `holidays.rs` 的节假日日历）、默认模板与旧模板迁移、数据注入、提醒摘要、调度循环、执行记录（`executionRuns` / `requesterName` / `scheduleName`）、`SCH-YYYYMMDD-XXXXXX` 执行编号与历史编号迁移，以及 `running_schedule_runs`。
- **资源**：`resources.rs` 管理工作空间、角色配置、MCP、Skills、代码库、内置 MCP seed、Skills 物化、运行时 MCP 导入。
- **项目**：`projects.rs` 管理项目、仓库关联、E2E 配置和项目自动归属。
- **执行器调用**：`runtime.rs` 负责与 Runtime 通信（或 `local` 模式内嵌执行）以及各执行器的模型目录/调用适配；`acp.rs`、`codex.rs`、`pi.rs`、`cli_probe.rs`、`mcp_probe.rs` 是协议/探测实现。
- **交付与验证**：`deliverables.rs`（Git 分支交付校验）、`verify.rs`（E2E profile、环境、报告门禁与 `puck-verify` 工具生成）、`diagnosis.rs`（诊断 JSON 契约）。
- **产物治理**：`artifacts` 记录与任务工作区文件由 `main.rs` 的 `api_artifacts_cleanup` / `api_artifact_delete` / `sweep_schedule_artifacts` 管理——批量清理先 dry-run 匹配、再逐份删除；后台 sweeper 仅清理超期的定时任务产物。`pipeline.rs` 的 `artifact_kind` 识别 Markdown / 图片 / JSON / YAML / TOML / draw.io / PDF / Word / Excel / PPT / HTML / CSV / TSV 等类型。
- **Prompt**：`prompts.rs` 定义角色默认指令、阶段 prompt、分类器 prompt 与交付摘要规范。

### Runtime（`server/src/bin/puck-runtime.rs`）

- 监听 `PUCK_RUNTIME_PORT`（默认 8011），注册到 Platform 并心跳。
- 接收 `/v1/execute`，按执行器类型启动 coding agent CLI，将输出解析为 `trace` 事件与最终 `result` 的 NDJSON 流。
- 负责运行环境隔离（如 opencode 的隔离 XDG 配置、Codex 的 per-run `CODEX_HOME` profile、pi 的隔离 `--agent-dir`）、超时/取消（进程组）、CLI 探测与心跳。
- 不直接访问 SQLite；所有任务状态持久化由 Platform 完成。

### 工作台（`web/`）

- **外壳与导航**：`App.jsx` 定义 hash 路由与导航分组（总览、任务、资源、统计、空间设置）；侧栏固定顶部（品牌 / 空间切换）、中部 `.sidebar-scroll` 独立滚动、底部固定（反馈 / 运行时状态 / 用户）；桌面端（≥961px）可收起为 80px rail 并持久化到 `localStorage`，移动端保持抽屉。
- **执行中**：`pages/running.jsx` 读取 `/api/running`，展示普通任务 `activeRun` 与定时执行 `executionRuns`，复用 `pages/trace.jsx` 的 `TraceDrawer` 查看执行过程；trace 按步骤类型区分 Skill（紫色）与 MCP（绿色）并支持筛选。
- **定时任务**：`pages/schedules.jsx` 使用主从布局与整页编辑器；执行记录内展示「执行过程」卡并可打开 trace。
- **产物库与预览**：`pages/artifacts.jsx` 提供普通 / 定时两个互斥 tab、筛选、单删与批量清理弹窗；`components/artifact-viewer.jsx` 是产物库预览、独立阅读页（`pages/preview.jsx`）与任务详情（`pages/task-detail.jsx`）共用的渲染器。Word / Excel / PPT / PDF 解析器通过动态 `import()` 懒加载，二进制原件经 `?raw=1` 读取；HTML 使用 `sandbox` iframe；Word 自适应缩放与 PDF 宽度监听使用 `ResizeObserver` + `requestAnimationFrame`。
- **任务页预览稳定性**：`task-detail.jsx` 对选中产物做字段级相等 memo，viewer 内部对源值做 memo 隔离，避免轮询重建预览；任务页与阅读页保持单层滚动。

## 典型请求流

1. **创建任务**：工作台 `POST /api/tasks` → `routing::create_task_from_panel_in_group`（项目识别、自动工作流语义分类、标题生成、写 `tasks`/`sessions`/`events`）→ `pipeline::start_pipeline`。
2. **执行**：阶段引擎挑选下一个待执行阶段 → 组装角色指令/上下文/可用 MCP 与 Skills → `runtime::execute` 调用 Runtime → 流式 `run_events` 写入并广播 SSE → 更新 `runs`、token、阶段状态。
3. **门禁与返工**：Reviewer/Tester 结论（文本 `VERDICT` 或 E2E 报告门禁）决定通过、返工或升级为人工决策；人力输入经 `task_inputs` 恢复流程。
4. **交付**：所有阶段通过后，任务进入 `awaiting_signoff`，产物同步到 `artifacts`；用户在工作台签收、退回或重新打开迭代。
5. **归档**：已签收/已停止任务超过工作空间保留期（默认 7 天）自动归档为只读终态；也可手动归档。
6. **执行中**：工作台 `#/running` 轮询 `GET /api/running` → Platform 从 `tasks` 取 `queued/building/reviewing/testing` 的普通任务并附 `activeRun`，从 `schedule_runs` 取 `running` 的定时执行并附 `executionRuns`；前端一键打开 `GET /api/runs/{id}/trace`。
7. **产物浏览与清理**：`#/artifacts` 读取 `GET /api/artifacts`，按 `source` 分普通 / 定时 tab 并在前端按任务类型 / 状态 / 时间 / 关键词过滤；单删走 `DELETE /api/artifacts/{id}`，批量清理先 `POST /api/artifacts/cleanup`（`dryRun:true`）展示匹配数 / 预计释放 / 示例，确认后删除；后台 sweeper 按工作空间保留天数清理过期定时产物。
8. **定时执行**：调度器命中 → 生成 `SCH-*` 执行编号创建内部任务 → 正常跑阶段引擎与产物流程 → 执行记录在运行中即可见 `executionRuns`，完成后自动签收。

## 模块地图

```text
server/src/
├── main.rs            HTTP 路由、任务/资源/用量/反馈/验证等 API handler、启动与静态托管
├── config.rs          环境变量与产品根目录
├── state.rs           AppState（DB、运行中任务、取消 token、SSE、锁）
├── db.rs              SQLite schema、迁移辅助、查询/事件/设置/任务卡/会话/定价
├── routing.rs         任务创建、面板动作、自动工作流分类、主 Agent Session、标题启发式
├── titles.rs          AI 任务标题提炼/刷新
├── workflows.rs       内置工作流、阶段校验/编译、自动识别规则
├── stage_engine.rs    阶段引擎：执行、门禁、返工、人工门、部署/E2E、诊断、交付
├── pipeline.rs        运行编排、Agent run 与 run 元数据、steering、归档、自动归档、摘要/产物同步、artifact kind
├── runtime.rs         执行器适配、Runtime 客户端/心跳、模型列表、MCP/Skills 注入
├── acp.rs / codex.rs / pi.rs   各 CLI 协议适配
├── cli_probe.rs       Runtime 侧 CLI 可用性/版本探测
├── mcp_probe.rs       MCP 握手/工具列表探测
├── resources.rs       工作空间、角色、MCP、Skills、仓库、内置 MCP
├── projects.rs        项目、E2E 配置、项目自动归属
├── deliverables.rs    git_branch 交付校验
├── verify.rs          E2E profile/环境/运行/报告门禁与 puck-verify 生成
├── diagnosis.rs       诊断报告契约、选项与结案
├── storage.rs         归档工作区清理、repo-cache 共享对象
├── holidays.rs        节假日日历与调休补班日（峰谷定价 / 定时任务工作日规则）
├── schedules.rs       定时任务：规则/Cron、模板与旧模板迁移、数据注入、提醒摘要、调度循环、执行记录/executionRuns、SCH 编号
├── prompts.rs         角色/阶段/分类器 prompt
└── bin/puck-runtime.rs  Runtime 入口
```

前端关键模块：

```text
web/src/
├── App.jsx                     路由、侧栏分组与 80px rail、工作空间切换
├── pages/running.jsx           执行中（普通任务 + 定时执行 + trace）
├── pages/schedules.jsx         定时任务主从列表 / 整页编辑 / 执行过程
├── pages/artifacts.jsx         产物库两个 tab / 筛选 / 单删 / 批量清理
├── pages/preview.jsx           独立阅读页
├── pages/task-detail.jsx       任务详情（产物预览、单滚动、防抖）
├── pages/trace.jsx             TraceDrawer（思考 / 工具 / 输入输出）
├── components/artifact-viewer.jsx  共享多格式预览（懒加载解析器）
└── styles/{sidebar,artifact-viewer,running,schedules,theme}.css
```

## 数据模型（主要 SQLite 表）

| 域 | 表 |
| --- | --- |
| 任务与流程 | `tasks`、`task_stages`、`stage_attempts`、`decision_requests`、`task_inputs`、`events`、`handoffs` |
| 运行与会话 | `runs`、`run_events`、`sessions` |
| 产物与交付 | `artifacts`、`task_deliverables` |
| 资源 | `groups`、`role_configs`、`mcp_servers`、`skills`、`workflow_configs`、`repositories`、`projects`、`project_repos` |
| 验证 | `verify_envs`、`verify_runs` |
| 用量与定价 | `model_prices`、`holiday_calendar` |
| 定时任务 | `schedules`、`schedule_runs`（任务通过 `tasks.schedule_id` / `schedule_run_id` 关联） |
| 平台 | `settings`、`feedback`、`runtimes` |

数据库文件：`<PUCK_DATA_DIR>/puck.sqlite`（默认 `data/puck.sqlite`），WAL 模式。

关键字段与迁移：

- `runs.meta` 在 run 创建时写入执行环境（`executor/model/reasoning/mcpServers/skills`），完成时补 `toolCalls/thoughtChars/tokens`；执行中页与执行记录都从这里读取。历史 run 缺少元数据时前端显示「未记录」。
- `groups.schedule_artifact_retention_days`（默认 30，`0`=不自动清理，范围 0–3650）控制定时任务产物保留；普通任务产物仅手动清理。
- 定时执行的 `tasks.code` 为 `SCH-YYYYMMDD-XXXXXX`，不占用工作空间任务序号；启动迁移 `migrate_scheduled_task_codes` 幂等处理历史记录，并回填各工作空间 `task_seq`。
- 启动迁移还包括旧默认 AI 日报 / 周报模板升级与 `groups.schedule_artifact_retention_days` 补列，均为幂等。

## 任务工作区布局

```text
data/workspaces/
└── PUCK-12/                 # 普通任务编号；定时执行为 SCH-YYYYMMDD-XXXXXX
    ├── repos/<name>/        # 由任务关联的代码库 clone 而来（保留 .git）
    ├── PLAN.md / REQUIREMENTS.md / diagnosis.* / answer.md …  # 角色交付物
    ├── verification/
    │   ├── report.json      # E2E 报告（Tester）
    │   ├── e2e/             # Playwright/接口测试脚本、ENVIRONMENT.md、compose 文件
    │   └── evidence/        # 截图、日志、本轮 run 日志（runs/<runId>.log）
    ├── .puck-verify/        # verify CLI 状态与 state.json
    ├── .puck/               # deliverables.json 等
    ├── .agents/ / .agents-home/  # 物化后的 Skills
    ├── puck.verify.json     # 验证 profile
    ├── puck-verify          # 生成的验证 CLI
    └── puck-subagent        # 生成的子 Agent CLI
```

其它数据目录：`data/logs/`、`data/group-logos/`、`data/main-agent/`、`data/pi-sessions/`、`data/repo-cache/`（Git 对象缓存，可用 `PUCK_REPO_CACHE=0` 关闭）。

## 设计约束

- **没有内置登录鉴权**：默认绑定 `127.0.0.1`；公开部署必须放在认证代理后（见 [SECURITY.md](../SECURITY.md)）。
- **Platform 不直接 spawn Agent CLI**（除 `PUCK_RUNTIME_URL=local` 的嵌入式模式）；Runtime 可独立扩容/拆分。
- **状态以 SQLite 为准**：任务/阶段/交付都能从 DB 重建；服务重启会把中断的 running run 标记为失败、恢复 steering 待处理项。
- **工作空间隔离**：任务只在自己的工作区读写；MCP/Skills/角色/项目/仓库按工作空间隔离。
- **定时执行独立编号**：`SCH-*` 不消耗工作空间任务序号，避免污染普通任务编号；执行记录、预览链接与产物读取路径使用该编号。
- **产物删除边界**：单删 / 批量清理只接受任务工作区内的普通文件，拒绝绝对路径、`..`、符号链接与目录；工作区外副本不受影响；定时产物按保留天数自动清理，普通任务产物仅手动清理。
- **预览在浏览器端解析**：Office / PDF / HTML 等由前端懒加载解析器或受控 iframe 渲染，二进制原件通过 `?raw=1` 读取；HTML 预览在 `sandbox` iframe 中运行（不授予 `allow-same-origin`）。
- **开源版不包含外部聊天/工单/发布审计集成**：所有入口与操作都在工作台 / API 内完成。
