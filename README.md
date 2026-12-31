# Puck

**Puck 是一个架在 Coding Agent CLI 之上的 AI 交付团队工作台。** 你只负责提出目标，Puck 把任务拆给 **Builder / Reviewer / Tester** 多角色流水线，真实调用你本机的编码 Agent，在工作区里产出可检查、可验收、可下载的文件，并把每一步思考、工具调用、用量与验收证据完整留在面板里。

[English](README.en.md) · [文档](docs/README.md) · [MIT License](LICENSE)

> 本仓库是 Puck 的**开源自托管版**：保留了通用的多 Agent 交付工作台、任务/工作流/阶段引擎、四类 CLI 执行器、MCP/Skills、代码库与项目、E2E 验证、产物库、用量与定价、反馈与归档等能力；不包含任何公司内部聊天平台、内部工单/发布审计或内部服务集成。
>
> **GitHub 同步约定**：Puck 上游主仓（内部全功能版）的每次修改，除纯内部专属集成外，都必须在同一次工作中同步到本开源仓并推送到 GitHub `main`：完成开源适配（移除内部集成、内部链接与内部数据）、通过测试与 CI。只改上游、不同步本仓库的提交视为未完成。详见 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) 的「上游同步 / 发布流程」。

## 能力一览

- **多角色交付流水线**：`Builder → Reviewer → Tester`，独立角色会话、`VERDICT: PASS/FAIL` 门禁、失败自动返工、人工确认门、退回修改、重试、停止。
- **可编辑工作流**：内置 `standard / dev / review / doc / answer / diagnose` 六条工作流；支持阶段流程画布编辑、门禁开关、最大返工轮次、自动识别规则与试匹配。自动识别语义优先，语义分类失败会重试一次再回退项目默认与关键词规则；排查类关键词覆盖「什么情况 / 怎么回事 / 排查问题 / 帮我排查」等常见表述（裸「排查」不收录）。
- **执行中**：侧栏「任务 → 执行中」（`#/running`）实时列出正在执行的普通任务与定时任务，直接显示当前角色、CLI、模型、思考强度、MCP、Skills、工具次数与思考字数，一键打开执行过程 trace，无需先进入任务详情。运行环境元数据在 run 创建时即落库；历史运行缺少元数据时显示「未记录」。
- **定时任务**：侧栏「任务 → 定时任务」（`#/schedules`）——每天 / 工作日 / 每周固定日 / 每周最后工作日 / 5 段 Cron（北京时间，节假日含调休补班）；任务模式自动执行并产出交付物（不生成任务卡片、不占待办，恒自动签收），提醒模式确定性汇总待跟进事项；内置 AI 行业资讯日报（六大板块 + 官方源优先 + S/A/B 热度 + 时间盒与信源校验）、个人工作周报（固定邮件格式【值班问题】【本周工作】【下周计划】）、待跟进提醒、自定义 4 模板；定时执行使用独立 `SCH-YYYYMMDD-XXXXXX` 执行编号、不消耗工作空间任务序号，执行记录展示每次 Agent 运行的角色 / CLI / 模型 / 思考强度 / MCP / Skills / 工具与思考统计并支持一键查看执行过程；旧版默认日报 / 周报模板启动自动迁移；主从布局 + 整页编辑，执行记录默认每页 8 条分页并支持状态筛选。
- **真实 Stage Engine**：工作流会编译为可执行阶段计划，落盘 `task_stages / stage_attempts / decision_requests`；支持需求对齐与确认门、方案确认门、诊断结论门、部署门、E2E 豁免、运行中插话（interrupt_resume）。
- **四类 Coding Agent 执行器**：DSH ACP、opencode ACP、pi RPC、Codex CLI；每个角色可独立配置执行器、模型与思考强度；统一支持平台 MCP 与 Skills。
- **平台 MCP / Skills**：按工作空间维护 HTTP / stdio MCP 与多文件 Skills；支持 MCP 握手测试、密钥脱敏、运行时导入与物化；检测到 `playwright-mcp` / `drawio-mcp` 时自动 seed 为内置能力。
- **个人网站登录凭据**：点击侧栏用户卡片进入「个人管理」（`#/me`）登记站点账号；凭据按用户隔离、不随工作空间共享，密码加密保存；运行时生成 0600 `--secrets` 文件注入 Playwright MCP，Agent 遇到登录页时用占位名自动填写，真实值不进入模型上下文或日志。
- **项目与代码库**：登记 Git 仓库 / 本地路径，按仓库、关键词或主 Agent 语义自动归属项目；支持 `local` 与 `deploy` 两种 E2E 模式。
- **真实 E2E 验证**：`puck.verify.json` + `./puck-verify up/status/logs/test/report/down`，支持 host 进程或 Docker Compose 隔离环境、随机端口、Playwright 浏览器测试、截图/日志/trace 证据与 `verification/report.json` 门禁。
- **交付契约**：Builder 阶段可声明 `git_branch` 交付要求，引擎真实校验分支、提交、改动文件、代码/文档占比以及远端是否已 push。
- **多格式产物预览**：产物库、独立阅读页（`#/preview/...`）与任务详情共用可视化预览——Markdown、JSON/YAML/TOML 折叠树、图片、draw.io，以及 Word（`.docx`）、Excel（`.xlsx`/`.xls`）、PPT（`.pptx`）、PDF、HTML、CSV、TSV；Office/PDF 解析器按需懒加载，二进制原件通过 `?raw=1` 内联读取；预览面板全宽 / 全高，任务内单滚动与预览防抖，Word 自适应缩放，`ResizeObserver` 回调使用 `requestAnimationFrame` 调度。
- **产物库与清理**：普通任务产物 / 定时任务产物两个互斥 tab（来源分离），支持按任务类型（工作流）、任务状态、产物分类、文件类型、时间与关键词筛选；单份删除与按条件批量清理（后端 dry-run 预览匹配数、预计释放空间与示例，二次确认后执行，失败项列明原因）。定时任务产物按工作空间保留天数 `scheduleArtifactRetentionDays`（默认 30，`0`=不自动清理）后台清理，普通任务产物仅手动清理；删除只允许任务工作区内的普通文件。
- **产物与运行记录**：交付物/验收记录自动归档、在线阅读与下载、运行 trace（思考 / 工具 / 命令 / 输出；Skill 步骤紫色、MCP 步骤绿色区分展示，并可按步骤类型筛选）、Token 与成本统计、模型单价（含峰谷价）与重算。
- **会话与交接**：主 Agent Session、任务 Session、每角色 Agent Session、上下文阈值 handoff、轮替链。
- **工作空间与运营**：工作空间隔离、任务编号前缀、Logo、自动归档、归档工作区磁盘回收、共享 Git 对象缓存、平台级反馈池。
- **工作台导航**：侧栏固定顶部（品牌 / 空间切换）、中部菜单独立滚动、底部反馈 / 运行时状态 / 用户信息固定；一级菜单强化标题层级与图标，新建任务移入「任务」子菜单；桌面端（≥961px）可收起为 80px 图标 rail（空间切换只保留独立无框 Logo），移动端保持抽屉；设置分组统一命名为「空间设置」。
- **单进程/双进程皆可**：默认 Platform（`puck-server`）与 Runtime（`puck-runtime`）分离；`PUCK_RUNTIME_URL=local` 可单进程运行。

## 架构

```mermaid
flowchart LR
  U[Browser Workbench<br/>SolidJS] -->|/api + /api/events| P[puck-server<br/>Platform · axum · SQLite]
  P -->|NDJSON /v1/execute| R[puck-runtime<br/>Execution Plane]
  R --> E1[DSH ACP]
  R --> E2[opencode ACP]
  R --> E3[pi RPC]
  R --> E4[Codex CLI]
  P --> DB[(data/puck.sqlite)]
  R --> W[data/workspaces/&lt;TASK&gt;]
  P --> F[data/workspaces + logs + artifacts]
```

- **Platform（`server/`，`puck-server`）**：任务、工作流、阶段引擎、项目/仓库、MCP/Skills、会话、产物、用量、反馈、SQLite、静态工作台资源。
- **Runtime（`puck-runtime`）**：真正启动 coding agent CLI 进程，采集思考/工具/命令/输出和 token 用量，按 NDJSON 流回传；Platform 只通过 HTTP 调用 Runtime，可拆分部署。
- **数据**：`data/puck.sqlite`（WAL）、`data/workspaces/<TASK>/`、`data/logs/`、`data/group-logos/` 等，都在 `.gitignore` 中，不会进入仓库。

更多细节见 [架构说明](docs/ARCHITECTURE.md)。

## 快速开始

### 前置条件

- Rust stable（2021 edition；开发时使用 1.100）
- Node.js 20+ 与 npm
- Git
- 至少一个可用的 coding agent CLI（按需安装并登录）：
  - DSH ACP：`dsh --profile acp`
  - opencode ACP：`opencode acp`
  - pi RPC：`pi --mode rpc`
  - Codex CLI：`codex exec --json`
- 可选：Python 3.9+（运行 `scripts/verify_selftest.py`）；Docker（Compose 模式的 E2E）。

> 只打开工作台或管理配置并不要求 CLI 已安装；真正执行任务时对应执行器必须可用。

### 启动

```bash
git clone https://github.com/lim94tech/puck.git
cd puck
cp .env.example .env          # 按需修改；默认只监听 127.0.0.1:8000
bash scripts/start.sh         # 缺前端/二进制时会自动构建，然后启动 runtime + platform
```

打开 <http://127.0.0.1:8000>。健康检查：<http://127.0.0.1:8000/api/health>。

也可以手动构建与启动：

```bash
# 前端 → web/dist
cd web && npm ci && npm run build && cd ..

# 后端 → server/target/release/{puck-server,puck-runtime}
cd server && cargo build --release && cd ..

bash scripts/start.sh
bash scripts/restart.sh
bash scripts/stop.sh
```

> **安全提示**：Puck 默认不内置登录鉴权，设计为**本机/受信网络内使用**。默认绑定 `127.0.0.1`；如需对外提供服务，请置于带认证的反向代理之后，并阅读 [SECURITY.md](SECURITY.md)。

### 运行冒烟测试

```bash
# 先启动服务；读取型检查，不会修改任务
PUCK_BASE=http://127.0.0.1:8000 node scripts/smoke.mjs
```

## 配置

最小配置见 [.env.example](.env.example)：`PORT`、`PUCK_OWNER_NAME`、`PUCK_RUNTIME_URL`、`DSH_BIN` 等。完整环境变量、执行器认证、MCP/Skills 与内置 MCP 安装说明见 [配置文档](docs/CONFIGURATION.md)。

- 运行数据默认位于 `data/`；可用 `PUCK_DATA_DIR`、`PUCK_WORKSPACE_ROOT`、`PUCK_WEB_DIST` 覆盖。
- 默认工作空间为 `default`（任务编号前缀 `PUCK`，如 `PUCK-1`）；可在工作台「空间设置 → 工作空间」中修改或新建工作空间。
- 模型单价在「用量」页面维护；默认带执行器级估算价，DeepSeek 模型支持峰谷价与节假日日历。
- 定时任务产物保留天数在「空间设置 → 工作空间」设置（默认 30 天，`0`=不自动清理，范围 0–3650）；后台清理间隔 `PUCK_ARTIFACT_RETENTION_INTERVAL_MS` 默认 1 小时（服务启动约 15 秒后首轮），普通任务产物仅手动清理。详见 [配置文档](docs/CONFIGURATION.md)。

## 内置工作流

| 工作流 | 角色链路 | 适用场景 |
| --- | --- | --- |
| `standard` | Builder → Reviewer → Tester（默认门禁） | 通用交付 |
| `dev` | 需求对齐 → 需求确认（你）→ 方案 → 方案审核 → 方案确认（按需）→ 实现 → Code Review → Tester 验收 | 功能/修复/重构 |
| `review` | Reviewer（评审 / 巡检，仅只读） | CR、代码评审、运维巡检 |
| `doc` | Builder → Reviewer | 文档/方案/报告，或需要实际执行的运维操作 |
| `answer` | Builder | 快速问答、答疑、现状说明、轻量调研 |
| `diagnose` | Builder 定位 → Reviewer 复核 → 是否跟进修复（你）→ 修复分支（可选） | 故障/异常根因分析 |

`auto` 为可配置的自动识别：优先由主 Agent 做语义判定，语义分类失败自动重试一次，再回退到项目默认工作流与关键词规则；排查类兜底关键词覆盖「什么情况 / 怎么回事 / 排查问题」等表述（裸「排查」不收录）。每个角色可单独配置指令、执行器、模型与思考强度。详见 [工作流与阶段引擎](docs/WORKFLOWS.md)。

## 执行器

| ID | CLI | 说明 |
| --- | --- | --- |
| `dsh-acp` | `dsh --profile acp` | DeepSeek Harness ACP；平台 MCP / Skills 原生注入 |
| `opencode-acp` | `opencode acp` | opencode ACP；MCP 配置与 Skills 索引经 `OPENCODE_CONFIG_CONTENT` 注入 |
| `pi-rpc` | `pi --mode rpc` | pi RPC；隔离 `--agent-dir` 与 `mcp.json`，`--skill` 注入 |
| `codex-cli` | `codex exec --json` | Codex CLI；per-run `CODEX_HOME` profile、MCP `mcp_servers`、工作区 `.agents/skills` |

每个执行器的认证与安装方式由对应 CLI 自己管理；Puck 不保存登录凭据。详见 [执行器接入](docs/EXECUTORS.md)。

## 端到端验证

Tester 可以用真实浏览器 / 接口 / CLI 验证交付，而不是只读源码：

```bash
# 在任务工作区（由 Tester / Builder 产物提供 puck.verify.json）
./puck-verify scan
./puck-verify up
./puck-verify test
./puck-verify report
./puck-verify down
```

验证报告 `verification/report.json` 需要把验收项（AC）、检查点、证据文件与本轮 `puck-verify test` run 绑定；平台会重算门禁并展示在任务详情「验证」tab。支持 `local`（host 进程或 Docker Compose）与 `deploy`（人工部署到测试环境后做远程 E2E）两种模式。详见 [E2E 验证](docs/VERIFICATION.md)。

## 目录结构

```text
puck/
├── server/                  # Rust：puck-server（Platform）+ puck-runtime（Execution Plane）
│   ├── src/main.rs          # API、任务、工作流、阶段引擎、资源、产物、用量…
│   ├── src/bin/puck-runtime.rs
│   └── src/{runtime,acp,codex,pi,verify,workflows,stage_engine,...}.rs
├── web/                     # SolidJS + Vite 工作台（dist/ 构建产物）
├── scripts/                 # start / stop / restart / smoke / verify_selftest / builtin MCP 安装
├── docs/                    # 架构、配置、工作流、执行器、验证、开发、API
├── .env.example
├── CONTRIBUTING.md
├── SECURITY.md
└── LICENSE
```

## 文档

- [docs/README.md](docs/README.md) — 文档索引
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — 架构、数据模型与模块职责
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — 环境变量、执行器认证、MCP/Skills、内置 MCP
- [docs/WORKFLOWS.md](docs/WORKFLOWS.md) — 工作流、阶段引擎、人工门与交付契约
- [docs/SCHEDULED_TASKS.md](docs/SCHEDULED_TASKS.md) — 定时任务：规则/模板/执行记录/API 与限制
- [docs/EXECUTORS.md](docs/EXECUTORS.md) — 四类 CLI 执行器的接入与能力差异
- [docs/VERIFICATION.md](docs/VERIFICATION.md) — E2E 验证、puck-verify 与报告门禁
- [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) — 本地开发、测试、调试、上游同步与发布检查
- [docs/API.md](docs/API.md) — HTTP API 概览
- [web/README.md](web/README.md) — 前端开发说明
- [CONTRIBUTING.md](CONTRIBUTING.md) / [SECURITY.md](SECURITY.md) / [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)

## 同步与发布

本仓库是 Puck 的 GitHub 开源发布仓（[lim94tech/puck](https://github.com/lim94tech/puck)，`main` 分支）。

- Puck 上游主仓（内部全功能版）每次修改完成后，除纯内部专属集成外，**必须**同步到本开源仓并推送到 GitHub `main`；只改上游、不同步本仓库的提交视为未完成。
- 同步时必须做开源适配：移除内部专属集成、内部链接 / 内部数据与内部报告，保留通用能力、界面与测试；同步后运行后端 / 前端测试与构建，并通过 GitHub Actions CI。
- 目录映射、适配规则、验证命令与推送 / CI 检查清单见 [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) 的「上游同步 / 发布流程」；外部贡献者请直接向本仓库提交 PR，见 [CONTRIBUTING.md](CONTRIBUTING.md)。

## 许可证

[MIT](LICENSE) © 2026 Puck contributors
