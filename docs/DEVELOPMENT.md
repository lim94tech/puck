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
web/            SolidJS + Vite 前端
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

测试概览（当前版本）：

- Rust：`cargo test` 约 36 个 lib 测试 + 257 个 bin 测试，覆盖定价/峰谷、工作流/阶段、Git 交付校验、验证门禁、归档、steering、CLI 适配、定时任务规则/模板/执行记录等。
- 前端：`npm test` 8 个日期/时间工具测试；`npm run build` 验证生产构建。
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

## 8. 发布检查清单

- [ ] `cargo test`、`cargo build --release`、`npm test`、`npm run build` 全过
- [ ] `scripts/smoke.mjs` 对本地启动的服务全过
- [ ] 没有提交 `.env` / `data/` / `web/dist/` / `server/target/` / 日志
- [ ] 没有内部 URL、主机名、员工姓名/工号、真实凭据、真实客户数据或内部系统截图
- [ ] README / docs / `.env.example` / CHANGELOG 与实际行为同步
- [ ] 变更涉及 DB 时说明迁移/兼容策略
