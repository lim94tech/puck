# 配置

Puck 在启动时读取仓库根目录的 `.env`（可用环境变量覆盖同名项；已有的进程环境变量优先）。所有变量都可以写在 `.env`、start 脚本环境或 systemd/supervisor 中。

## 1. 服务与路径

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PORT` | `8000` | `puck-server` 监听端口 |
| `PUCK_BIND_HOST` | `127.0.0.1` | 监听地址。`0.0.0.0` 会暴露到网络，请配合认证反向代理 |
| `PUCK_PUBLIC_BASE_URL` | `http://127.0.0.1:<PORT>` | 返回给前端/API 的预览与下载链接前缀 |
| `PUCK_DATA_DIR` | `<repo>/data` | SQLite、workspace、日志、logo 等根目录 |
| `PUCK_WORKSPACE_ROOT` | `<data>/workspaces` | 任务工作区根目录 |
| `PUCK_WEB_DIST` | `<repo>/web/dist` | 前端构建产物目录 |
| `PUCK_OWNER_USERNAME` | `local` | 操作者 handle（任务 requester、usage 过滤） |
| `PUCK_OWNER_NAME` | `本地用户` | 操作者显示名（任务 requester / 默认 git 作者名） |
| `PUCK_GIT_USERNAME` | 同 `PUCK_OWNER_NAME` | 任务仓库/工作区 fallback git `user.name` |
| `PUCK_GIT_EMAIL` | `puck@localhost` | fallback git `user.email` |
| `PUCK_RUNTIME_URL` | `http://127.0.0.1:8011` | Runtime 地址；`local` 表示在 Platform 进程内嵌执行 |
| `PUCK_RUNTIME_PORT` | `8011` | `puck-runtime` 监听端口 |
| `PUCK_RUNTIME_ID` | `rt-local`（由 runtime 生成/可覆盖） | Runtime 注册 ID |
| `PUCK_RUNTIME_NAME` | `本机 Runtime` | Runtime 展示名 |
| `PUCK_RUNTIME_HOST` / `PUCK_RUNTIME_ENDPOINT` | 自动 | Runtime 注册/心跳使用的地址（反向代理/复杂网络时可显式指定） |
| `PUCK_PLATFORM_URL` | `http://127.0.0.1:8000` | Runtime 注册/心跳到 Platform 的地址（`scripts/start.sh` 会注入） |

> 模型与 agent 配置不保存在 `.env` 中：角色/工作流/MCP/Skills/项目/定价都在 SQLite 里，通过工作台或 API 管理。

## 2. 行为调优

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PUCK_RUN_TIMEOUT_MS` | `720000`（12 分钟） | 单个 Agent run 的**无进展看门狗**：连续无输出/工具活动才中止；`0` 关闭 |
| `PUCK_AUTO_ARCHIVE_AFTER_MS` | 按工作空间 `autoArchiveDays`（默认 7 天） | 仅测试/临时覆盖：固定归档窗口（毫秒） |
| `PUCK_AUTO_ARCHIVE_INTERVAL_MS` | `3600000` | 自动归档扫描间隔（毫秒） |
| `PUCK_REPO_CACHE` | `1` | 置 `0` 关闭共享 Git 对象缓存（`data/repo-cache`） |
| `PUCK_REPO_CACHE_REFRESH_MS` | 见代码 | 缓存对象刷新周期 |
| `PUCK_WORKSPACE_GC` | 开启 | 置 `0` 关闭归档工作区磁盘回收 |
| `PUCK_WORKSPACE_GC_INTERVAL_MS` | 每小时 | 回收扫描间隔 |
| `PUCK_SCHEDULES_DISABLED` | 未设置 | 置 `1` 关闭定时任务调度循环（预置任务 seed 与 `/api/schedules` 仍可用） |
| `PUCK_SCHEDULE_TICK_MS` | `15000` | 调度 tick 间隔（毫秒，最小 500） |
| `PUCK_SCHEDULE_CATCHUP_MS` | 见说明 | 仅测试/临时覆盖：全局补跑窗口（毫秒）；默认日任务/工作日 4h、周任务 24h |
| `PUCK_ARTIFACT_RETENTION_INTERVAL_MS` | `3600000`（1 小时） | 定时任务产物后台清理间隔（毫秒）；服务启动约 15 秒后首轮，之后按该间隔扫描。未设置、非法值或 `0` 回退默认值；只清理过期且非执行中的定时任务产物 |

### 定时任务模板预算与产物保留

- **AI 行业资讯日报**的“时间盒”是内置提示词约束，不是环境变量：总时长 ≤ 10 分钟——检索与核对 ≤ 7 分钟、写作 3 分钟；到 8 分钟无论素材多少立即停止检索并按现有合格素材成稿。提示词同时要求并行抓取、官方一手来源优先、媒体独立交叉验证、逐条核对原文链接与发布时间，并按 S/A/B 标注热度及依据。
- **个人工作周报**默认使用固定邮件格式（【值班问题】/【本周工作】/【下周计划】），标题模板为 `【工作周报】{{owner_name}}-{{date_compact}}`。旧版默认日报 / 周报模板会在启动时自动迁移（仅当各字段仍等于旧默认值，自定义配置保留）。
- **定时任务产物保留天数**按工作空间设置：`scheduleArtifactRetentionDays`（数据库列 `groups.schedule_artifact_retention_days`），默认 `30`，范围 `0–3650`，`0` 表示不自动清理；在「空间设置 → 工作空间」修改。
- **清理范围**：后台 sweeper 只处理 `source=schedule` 且创建时间早于保留截止点、且所属任务不处于 `queued/building/reviewing/testing` 的产物；普通任务产物永不自动清理，只能在产物库手动删除 / 批量清理。清理会删除工作区内对应普通文件与产物记录，日志关键字为 `[artifact-retention]`。
- **删除边界**：仅允许任务工作区内的普通文件（拒绝绝对路径、`..`、符号链接与目录）；工作区外已下载或已分享的副本不受影响。

## 3. 执行器

| 变量 | 说明 |
| --- | --- |
| `DSH_BIN` | DSH 可执行文件，默认 `dsh` |
| `DSH_ACP_ARGS` | DSH ACP 参数（逗号分隔），默认 `--profile,acp` |
| `DSH_MODEL` | 可选默认 DSH 模型标签（显示用） |
| `CODEX_BIN` | Codex CLI 路径，默认 `codex` |
| `CODEX_HOME` | Codex 配置/认证/会话目录；不设则 `~/.codex` |
| `PUCK_CODEX_MODELS` | 可选：逗号分隔的模型名，跳过 `codex debug models` 探测 |
| `PUCK_CODEX_MODEL` / `PUCK_CODEX_REASONING` | 可选默认模型 / 思考强度 |
| `PUCK_CODEX_REASONING_LEVELS` | 可选 reasoning 级别列表（默认 `low,medium,high,xhigh,max`） |
| `PUCK_CODEX_CONTEXT_WINDOW` | 可选上下文窗口覆盖值 |
| `DEEPSEEK_API_KEY` | 由自定义 Codex provider 的 `env_key` 引用（由 CLI 读取，Puck 不落库） |
| `OPENCODE_DB_PATH` / `OPENCODE_MODELS_CACHE` | 可选：opencode 本地状态/模型缓存路径覆盖 |
| `PUCK_DEBUG_USAGE` | 置 `1` 时打印 usage 原始事件（调试） |

opencode ACP 与 pi RPC 的可执行文件名由 Runtime 的 `PATH` 决定（`opencode`、`pi`）；请确保 Runtime 进程的 `PATH` 能找到它们。详见 [EXECUTORS.md](EXECUTORS.md)。

## 4. Runtime 侧 MCP / Skills

| 变量 | 说明 |
| --- | --- |
| `PUCK_RUNTIME_SKILLS_DIR` | Runtime 导入 Skills 的默认来源，默认 `~/.agents/skills` |
| `PUCK_RUNTIME_MCP_CONFIG` | Runtime 导入 MCP 的默认文件，默认 `~/.config/mcp/mcp.json` |
| `PUCK_PLAYWRIGHT_MCP_BIN` | 内置 Playwright MCP 可执行文件（默认 PATH 中 `playwright-mcp`） |
| `PUCK_DRAWIO_MCP_BIN` | 内置 draw.io MCP 可执行文件（默认 PATH 中 `drawio-mcp`） |

- 每个工作空间在启动时会 seed 角色、导入一次运行时 MCP/Skills、并把检测到的内置 MCP seed 为 `source='builtin'`（仅可启停）。
- MCP 的 headers/env 在 API 返回时脱敏；真实值保存在本地 SQLite。
- 安装内置 MCP：

```bash
bash scripts/setup-builtin-mcp.sh   # 安装 @playwright/mcp + @drawio/mcp 及 Chromium；重启服务生效
```

## 5. E2E 验证相关

| 变量 | 说明 |
| --- | --- |
| `PUCK_VERIFY_*` | 由平台在 `puck-verify` 的 `seed`/`test` 执行时注入：`BASE_URL`、`ENV_ID`、`PORT_<SERVICE>`、`PROFILE_DIR`、`ARTIFACTS_DIR` 等，一般无需手动设置 |
| `PUCK_VERIFY_MODE` | 任务验证模式（`local` / `deploy` / `remote`，由平台决定） |
| `PUCK_VERIFY_BASE_URL` | 验证环境 base URL（平台注入） |

`deploy` 模式的项目可在项目配置里设置 `allowedHosts`；它用于校验人类填写的测试环境 URL 主机，不是安全边界。

## 6. 数据、备份与重置

- **备份**：停止 `puck-server` 后复制 `data/puck.sqlite*`（WAL 模式需连 `-wal`/`-shm` 一起，或使用 SQLite backup）以及 `data/workspaces/`（如需保留任务产物）。`.env` 与任何密钥另行保管。
- **重置**：停止服务后删除 `data/`（会清空任务、工作空间、角色/MCP/Skills/定价等所有本地状态）；下次启动重新 seed。
- **日志**：`data/logs/server.log`、`data/logs/server.out`、`data/logs/runtime.log`。
- **工作区**：`data/workspaces/<TASK>/`；归档任务超过保留期后会清理其 `repos/` 以释放空间，但保留交付物与验收记录。
- **定时任务与产物迁移（启动时幂等）**：自动补 `groups.schedule_artifact_retention_days` 列（默认 30）；旧默认 AI 日报 / 周报模板升级；历史定时执行编号改为 `SCH-YYYYMMDD-XXXXXX`、同步重命名工作区并回填工作空间 `task_seq`。升级前请先备份 `data/puck.sqlite*`。
- **不要提交** `.env`、`data/`、`web/dist/`、`server/target/` 或任何凭据。`.gitignore` 已覆盖这些路径。
