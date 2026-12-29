# 执行器（Coding Agent CLI）

Puck 不绑定单一模型或单一 Agent CLI。每个**角色**（主 Agent / Builder / Reviewer / Tester）可以独立选择执行器、模型与思考强度；每个任务阶段会按角色配置调用对应的 CLI。

| 执行器 ID | 命令 | 平台 MCP | 平台 Skills | 模型目录 / 切换 | 备注 |
| --- | --- | --- | --- | --- | --- |
| `dsh-acp` | `dsh --profile acp` | 原生 `mcpServers`（`session/new` + `resume`） | `DSH_AGENTS_HOME` 物化 Skills | ACP `configOptions.model` + `session/set_config_option` | 默认执行器 |
| `opencode-acp` | `opencode acp`（ACP） | `OPENCODE_CONFIG_CONTENT` 的 `mcp.servers` | 生成 Skills 索引指令 | ACP 模型选项 | 隔离 `XDG_CONFIG_HOME`，避免操作者插件污染 |
| `pi-rpc` | `pi --mode rpc` | 隔离 `--agent-dir` 下 `mcp.json` | `--skill <skills root>` | RPC `get_available_models` + `--provider/--model` | 支持 `get_available_thinking_levels` |
| `codex-cli` | `codex exec --json` | per-run `CODEX_HOME` profile 的 `mcp_servers` | 工作区 `.agents/skills` 原生发现 | `codex debug models` 或 `PUCK_CODEX_MODELS` + `--model/--effort` | 支持 `codex exec resume <thread_id>` 续接 |

## 1. 认证与安装

Puck **不保存**任何 Agent CLI 的登录凭据；每个 CLI 按自己的方式安装与认证：

- **DSH ACP**：安装 `dsh` 并按 DSH 文档完成登录/配置；确保 `dsh --version` 可在 Runtime 进程的 `PATH` 中执行。默认参数 `--profile acp`，可用 `DSH_ACP_ARGS` 覆盖（逗号分隔）。`DSH_BIN` 可指定可执行文件。
- **opencode ACP**：安装 `opencode` 并登录；确保 `opencode acp` 可用。Puck 在每次运行与模型探测时使用隔离的 `XDG_CONFIG_HOME`，不会继承操作者 `~/.config/opencode` 下的插件/配置。
- **pi RPC**：安装 `pi` 并配置 provider/模型；确保 `pi --mode rpc` 可用。Puck 以隔离 `--agent-dir` 启动，不污染操作者的全局 agent 配置。
- **Codex CLI**：安装 `codex` 并登录；`CODEX_HOME` 指向 Codex 配置/认证目录（默认 `~/.codex`）。可通过：
  - `CODEX_BIN` 指定可执行文件；
  - `PUCK_CODEX_MODELS` 显式声明模型列表（跳过 `codex debug models`）；
  - `PUCK_CODEX_MODEL` / `PUCK_CODEX_REASONING` 设默认模型/思考强度；
  - `PUCK_CODEX_REASONING_LEVELS` 自定义可选 reasoning 档位；
  - `PUCK_CODEX_CONTEXT_WINDOW` 覆盖上下文窗口显示值。
  - 认证与自定义 provider 由 `CODEX_HOME/config.toml` 管理；`env_key` 指向的环境变量（如 `DEEPSEEK_API_KEY`）由 CLI 读取。

> Runtime 进程需要能看到上述命令与凭据（PATH、HOME、环境变量）。用 supervisor/systemd 托管时，请显式设置 `PATH`、`HOME` 与所需密钥，并重启 Runtime 使其生效。

## 2. Runtime / Platform 分离

- `puck-server`（Platform）负责状态与编排，把运行请求 POST 到 `PUCK_RUNTIME_URL` 的 `/v1/execute`；Runtime 以 NDJSON 流回传 `trace` 事件和最终 `result`。
- `puck-runtime`（Execution Plane）启动时通过 `PUCK_PLATFORM_URL` 注册并每 8 秒心跳；`/api/runtimes` 查看在线状态、端点、版本与 CLI 探测结果。
- 默认 `scripts/start.sh` 启动两个进程。若设置 `PUCK_RUNTIME_URL=local`，Platform 进程内嵌执行（单进程开发模式），不再需要单独的 Runtime。
- Runtime 的 `PUCK_RUNTIME_PORT`（默认 8011）由 start 脚本与 Platform 的 `PUCK_RUNTIME_URL` 保持一致。
- 运行状态/版本/CLI 可用性随心跳写入 `runtimes` 表，`/api/health` 的 `runtime.clis` 可见。

## 3. 上下文、模型与思考强度

- 角色配置（`role_configs`）保存每个角色的 `instructions`、`executor`、`model`、`reasoning`。
- 工作台「智能体 → 子 Agent」页可编辑指令（支持 Markdown 预览/导入/导出）、执行器、模型与思考强度。
- 模型目录来自执行器的 ACP/RPC 目录或 Codex 探测；`GET /api/models?executor=<id>` 返回可用模型（Runtime 不可用时可能为空）。
- 同一个任务的不同角色可使用不同执行器（例如 Builder 用 DSH、Reviewer 用 opencode、Tester 用 Codex）。

## 4. MCP 与 Skills 注入

平台按工作空间管理启用中的 MCP 与 Skills：

- **MCP**：每工作空间维护 HTTP（`url` + `headers`）或 stdio（`command`/`args`/`env`）服务；启用项注入每个执行器。密钥在 API 返回时脱敏；`POST /api/mcp/{id}/test`（或 `/api/mcp/test`）按 `server/discover → initialize → tools/list` 探测并回报兼容性。
- **Skills**：每工作空间维护多文件 Skills（主 `SKILL.md` + 附加文件）；任务创建/准备时物化到工作区 `.agents/skills` 与 `.agents-home/skills`，并按执行器要求注入（DSH `DSH_AGENTS_HOME`、opencode instructions 索引、pi `--skill`、Codex 工作区发现）。
- **内置 MCP**：检测到 `playwright-mcp` / `drawio-mcp` 时自动为每个工作空间 seed `source='builtin'` 的 Playwright 与 draw.io MCP（仅可启停，不可改/删）；安装见 [CONFIGURATION.md](CONFIGURATION.md#4-runtime-侧-mcp--skills)。

## 5. 子 Agent（Subagent）

每个任务工作区会生成 `./puck-subagent`：

```bash
./puck-subagent --help
./puck-subagent --prompt "审查这个分支的兼容性风险" --role reviewer
./puck-subagent --prompt "..." --executor codex-cli --model <model> --reasoning high
```

- 启动独立 Agent 会话，复用角色配置/模型/思考强度与平台 MCP/Skills；返回最终文字。
- 多个 subagent 可后台并行并 `wait`；`PUCK_SUBAGENT_DEPTH` 禁止嵌套派发。
- `POST /api/tasks/{id}/subagent` 也可直接触发。

## 6. 故障排查

- `GET /api/runtimes`：Runtime 是否在线、最后心跳、端点。
- `GET /api/health`：`runtime.clis` 中的 `available/version/path/error` 表示 CLI 探测结果；`POST /api/runtimes/cli/refresh` 可立即重测。
- `GET /api/models?executor=<id>`：执行器模型目录是否可用。
- `data/logs/server.out`、`data/logs/runtime.log`（或托管日志）查看启动/ACP 握手错误。
- 若任务刚创建就失败：确认 Runtime 进程的 `PATH`/认证环境与手工执行 `dsh --version`、`opencode acp`、`pi --version`、`codex --version` 一致。
