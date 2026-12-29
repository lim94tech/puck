# 开发指南

## 1. 环境准备

- Rust stable（2021 edition；当前开发使用 1.100）
- Node.js 20+ / npm
- Git
- Python 3.9+（仅 `scripts/verify_selftest.py` 需要）
- 至少一个可用的 coding agent CLI（见 [EXECUTORS.md](EXECUTORS.md)）

```bash
git clone https://github.com/lim94tech/puck.git
cd puck
cp .env.example .env
cd web && npm ci && npm run build && cd ..
cd server && cargo build && cd ..
```

## 2. 目录

```text
server/         Rust crate（lib + puck-server bin + puck-runtime bin）
web/            SolidJS + Vite 前端（含共享 ArtifactViewer、执行中页、侧栏 rail）
scripts/        start/stop/restart、smoke、verify_selftest、setup-builtin-mcp
docs/           文档
```

后端 `server/Cargo.toml` 生成两个二进制：`puck-server` 与 `puck-runtime`。`server/src/lib.rs` 暴露执行面（`runtime`、`acp`、`codex`、`pi` 等）供 `puck-runtime` 使用。

## 3. 常用命令

```bash
# Rust 检查与测试（server/ 下执行）
cd server
cargo check
cargo test
cargo build --release

# 前端
cd web
npm test          # node --test src/lib/*.test.js
npm run build     # → web/dist
npm run dev       # http://127.0.0.1:4318，/api 代理到 :8000

# 本地运行
bash scripts/start.sh
PUCK_BASE=http://127.0.0.1:8000 node scripts/smoke.mjs
python3 scripts/verify_selftest.py     # 可选：E2E 验证功能自测
```

测试概览（**以 `cargo test` / `npm test` 实际输出为准**，不在文档中固定数量）：

- Rust：`cargo test` 覆盖定价/峰谷、工作流/阶段、Git 交付校验、验证门禁、归档、steering、CLI 适配、定时任务规则/模板/迁移/执行记录、`SCH-*` 执行编号与序号回填、定时产物保留、多格式 artifact kind、静态资源缓存、诊断关键词与工作流分类等。
- 前端：`npm test` 运行 `node --test src/lib/*.test.js`；`npm run build` 验证生产构建。涉及预览、侧栏或响应式布局的改动，请在桌面与移动视口做浏览器回归（Word / Excel / PPT / PDF / HTML / CSV / TSV、任务页预览防抖与单滚动、80px rail 收起与移动端抽屉）。
- `scripts/smoke.mjs`：对运行中的服务做只读 API 冒烟检查。

## 4. 运行模式

### 双进程（默认）

```bash
bash scripts/start.sh
# 等价于：
# PUCK_PLATFORM_URL=http://127.0.0.1:8000 PUCK_RUNTIME_PORT=8011 server/target/release/puck-runtime
# PUCK_RUNTIME_URL=http://127.0.0.1:8011 server/target/release/puck-server
```

### 单进程（内嵌执行）

```bash
PUCK_RUNTIME_URL=local PORT=8000 ./server/target/release/puck-server
```

适合本地开发/调试；生产建议拆分 Runtime 以隔离工具链与资源。

### 重置本地数据

停止服务后删除 `data/`（或设置临时 `PUCK_DATA_DIR=/tmp/puck-dev`）。服务启动时会自动创建 schema、默认工作空间、角色、六条工作流并 seed 定价/内置能力。

## 5. 调试

- **日志**：`data/logs/server.log`、`data/logs/server.out`、`data/logs/runtime.log`；前台运行时也输出到 stdout/stderr。
- **health**：`GET /api/health` 包含版本、Runtime、执行器、CLI 探测、当前工作空间/角色执行器。
- **MCP**：`POST /api/mcp/{id}/test` 做逐阶段握手探测，定位协议/兼容问题。
- **E2E**：`./puck-verify status/logs`、`verification/evidence/`、任务详情「验证」tab。
- **usage 调试**：`PUCK_DEBUG_USAGE=1` 打印执行器原始 usage 事件。
- **前端**：`npm run dev` + 浏览器 DevTools；SSE 在 `/api/events`，状态刷新也可通过普通轮询工作。

## 6. 改哪里

### 工作流/阶段

- 内置工作流与校验：`server/src/workflows.rs`
- 阶段执行、返工、人工门、部署/诊断/E2E 逻辑：`server/src/stage_engine.rs`
- 角色默认指令与阶段 prompt：`server/src/prompts.rs`
- 工作台画布：`web/src/pages/workflow-designer.jsx`、`workflows.jsx`

修改内置工作流/默认指令后请同步更新相关单测（`workflows.rs`、`prompts.rs`、`stage_engine.rs` 的测试模块）。

### 执行器

- `server/src/runtime.rs`：执行器调度、模型目录、隔离环境、MCP/Skills 注入。
- `server/src/acp.rs` / `codex.rs` / `pi.rs`：具体 CLI 协议。
- `server/src/cli_probe.rs`：CLI 可用性/版本探测。
- `server/src/mcp_probe.rs`：MCP 握手测试。

### API / 数据模型

- 路由与 handler：`server/src/main.rs`。
- 表结构/兼容列：`server/src/db.rs` 的 `init_schema` + `add_col`；新增列需同时更新迁移辅助与相关 SQL。
- 前端 API 调用：`web/src/lib/api.js` 或页面内 `useApi()`；错误统一为 `{"error": "..."}`。
- 执行中与运行元数据：`server/src/pipeline.rs` 在 run 创建时写入 `runs.meta`；`server/src/main.rs` 的 `/api/running` 与 `activeRun` 组装；`web/src/pages/running.jsx`、`web/src/pages/trace.jsx`。
- 产物与预览：`server/src/main.rs` 的 `api_artifacts` / `api_artifacts_cleanup` / `api_artifact_delete` / `api_artifact`（含 `?raw=1`）；`web/src/components/artifact-viewer.jsx`、`web/src/pages/artifacts.jsx`、`preview.jsx`、`task-detail.jsx`、`web/src/styles/artifact-viewer.css`。
- 定时任务：`server/src/schedules.rs`（规则、模板与迁移、数据注入、提醒摘要、执行编号、执行记录与 `executionRuns`）；`web/src/pages/schedules.jsx`。
- 侧栏与导航：`web/src/App.jsx`（导航分组、rail 状态持久化、路由）与 `web/src/styles/sidebar.css`。

### 环境变量

在 `server/src/config.rs` 的 `Config` 中读取，并同步更新 `.env.example` 与 [CONFIGURATION.md](CONFIGURATION.md)。

## 7. 测试与提交检查

```bash
cd server && cargo test && cargo check && cd ..
cd web && npm test && npm run build && cd ..
```

- 新增/修复行为请补测试（Rust 单测 / 前端测试 / 必要时 E2E selftest）。
- 改动 `verify.rs`/stage engine 后建议跑一次 `python3 scripts/verify_selftest.py`（需要 Chrome/Chromium 或 Playwright）。
- PR 要求见 [CONTRIBUTING.md](../CONTRIBUTING.md)。

## 8. 上游同步 / 发布流程

本仓库是 Puck 的 GitHub 开源发布仓（`origin` = `git@github.com:lim94tech/puck.git`，分支 `main`，仓库 <https://github.com/lim94tech/puck>）。Puck 另有一个内部全功能上游主仓，用于内部部署；上游的通用改动通过本流程同步到这里。

### 8.1 仓库与路径

| 仓库 | 位置 | remote / 分支 | 说明 |
| --- | --- | --- | --- |
| 上游主仓（内部全功能版） | 开发机上与本仓库同级的内部 Puck 工作区（如 `../puck`，按本地环境为准） | 内部 `origin` / `master` | 内部部署源；包含内部专属集成 |
| 开源仓（本仓库） | 当前 checkout（如 `../puck-oss`） | `origin` = `git@github.com:lim94tech/puck.git` / `main` | 公开仓库；布局为 `server/` + `web/` + `scripts/` + `docs/` |

- 开源仓是独立 git 仓库，不是上游主仓的分支或 worktree；**不能直接把上游分支推到 GitHub**，需要按映射移植。
- 上游主仓的内部地址、内部 remote 与内部部署信息不写入本仓库文档；按各自开发机环境定位。

### 8.2 强制规则

1. 上游每次修改完成后，除纯内部专属集成（如内部聊天平台、内部工单 / 发布审计等）外，**必须在同一次工作中**同步到本开源仓并推送到 GitHub `main`；只改上游、不同步开源仓的提交视为未完成。
2. 纯内部集成不同步，但需在交付说明中明确列出「仅内部、未同步开源」的改动与原因。
3. 同步时做开源适配：移除内部专属集成、内部链接 / 内部数据、内部报告与内部任务编号；保留通用能力、界面与测试；测试数据使用通用示例（默认工作空间 `default`）。
4. 开源仓不得出现：内部域名 / 内网 IP / 内部 URL、员工姓名 / 工号 / 邮箱、内部任务编号、内部验收报告 / 截图、真实凭据、本地绝对路径。
5. 开源仓必须通过完整验证与 GitHub Actions CI；工作区干净，本地 `main` 与 `origin/main` 一致。

### 8.3 目录映射与适配

| 上游主仓 | 开源仓 | 说明 |
| --- | --- | --- |
| `product/server-rs/src/` | `server/src/` | 开源版移除内部集成模块；保留通用后端与测试 |
| `product/web-solid/` | `web/` | 开源版导航 / 页面不含内部集成入口 |
| `product/scripts/` | `scripts/` | 仅保留开源可用的启动、冒烟、验证与内置 MCP 脚本 |
| 上游 `README.md` / `docs/` | `README.md` / `README.en.md` / `docs/` | 开源文档单独维护；内部报告 `docs/reports/**` 不迁移 |

适配要点：

- 默认工作空间为 `default`，不要把内部工作空间 id、内部任务前缀或内部任务编号写进通用代码 / 测试。
- 上游的 `create_task` 签名、`workflow_type_label` 等可能与开源版不同；按本仓库现有签名移植并更新所有调用点。
- 定时任务旧模板迁移必须精确匹配**开源仓改前**的模板文本，只迁移完全未改动的默认行；自定义配置保留。
- 新依赖同步到 `web/package.json` 与 `web/package-lock.json`；新增环境变量同步到 `.env.example` 与 [CONFIGURATION.md](CONFIGURATION.md)。
- 内部验收报告、截图、内部任务编号与内部业务数据不得进入本仓库（包括测试 fixture 与示例链接）。

### 8.4 验证命令

```bash
# 后端
cd server
cargo test
cargo check

# 前端
cd ../web
npm ci
npm test
npm run build
cd ..

# 可选：启动本地服务后冒烟（只读）
PUCK_BASE=http://127.0.0.1:8000 node scripts/smoke.mjs

# 可选：改动 E2E 验证逻辑时
python3 scripts/verify_selftest.py
```

GitHub Actions（`.github/workflows/ci.yml`）在 push 到 `main` / `master` 与 PR 时执行：

- Backend：`cargo test --locked`、`cargo check --locked`
- Frontend（Node 22）：`npm ci`、`npm test`、`npm run build`

另外，提交前用维护者本地的检查清单扫描 `README*`、`CHANGELOG.md`、`CONTRIBUTING.md`、`docs/`、`server/src/`、`web/src/`、`.github/`，确认没有内部域名 / 内网 IP、员工信息、内部任务编号、内部报告或凭据；关键词清单不写入公开仓库。

### 8.5 推送与 CI 检查

```bash
git status --short --branch
git fetch origin --prune
git rev-list --left-right --count origin/main...HEAD   # 期望：0 0
git add -A
git commit -m "sync: ..."
git push origin main
git ls-remote origin refs/heads/main                   # 应与本地 HEAD 一致
```

- 在 GitHub 仓库的 Actions 页面确认最新提交的 backend / frontend 两个 job 均为绿色。
- 发布前按下文「发布检查清单」逐项确认。
- 每次同步在交付说明中记录：上游对应改动、开源提交、测试与 CI 结果、未同步项（如有）及原因。

> 提交信息建议：上游同步用 `sync: ...`；本仓库独立改动用 `feat(...)` / `fix(...)` / `docs(...)`。

## 9. 发布检查清单

- [ ] `cargo test`、`cargo build --release`、`npm test`、`npm run build` 全过
- [ ] `scripts/smoke.mjs` 对本地启动的服务全过
- [ ] 如为上游同步：已按「上游同步 / 发布流程」同步到本仓库并 push GitHub `main`，GitHub Actions CI 通过（纯内部集成除外）
- [ ] 没有提交 `.env` / `data/` / `web/dist/` / `server/target/` / 日志
- [ ] 没有内部 URL、主机名、员工姓名/工号、真实凭据、真实客户数据或内部系统截图
- [ ] README / docs / `.env.example` / CHANGELOG 与实际行为同步
- [ ] 变更涉及 DB 时说明迁移/兼容策略
- [ ] 涉及产物预览 / 侧栏的改动已在桌面与移动视口做过浏览器回归（如适用）
