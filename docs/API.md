# HTTP API 概览

- Base URL：`http://127.0.0.1:8000`（默认）
- 请求/响应均为 JSON（除非下载产物）；错误统一为非 2xx + `{"error": "..."}`
- 多数工作空间相关接口接受 `?group=<id|slug>`；省略时使用当前激活工作空间，`group=all` 在列表/统计接口中表示全部
- 无内置鉴权：仅在本机/可信网络使用，或放在认证反向代理后
- 实时刷新：`GET /api/events` 为 SSE（`hello` / `tick` 事件）；前端同时做兜底轮询

## 1. 平台与统计

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/healthz` | 轻量存活检查 |
| GET | `/api/health` | 版本、Runtime、执行器、当前工作空间/角色执行器、CLI 探测、公共 URL |
| GET | `/api/overview` | 任务计数、最近任务、动态、会话/运行统计、用量概览 |
| GET | `/api/usage` | Token/成本统计（时间、角色、执行器、创建人、任务、模型等过滤） |
| GET | `/api/storage/usage` | 工作区磁盘占用/归档回收状态 |
| GET | `/api/todos` | 待签收 / 待确认 / 待处理聚合 |
| GET | `/api/events` | SSE tick |

## 2. 任务

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/tasks` | 任务列表（`?archived=1` 已归档、`?includeArchived=1` 含归档、`?status=` 等）；任务卡片含 `activeRun`（运行中 run 的角色 / 执行器 / 模型 / 思考强度 / MCP / Skills / 工具数 / 思考字数 / 上下文等） |
| POST | `/api/tasks` | 创建任务：`{"prompt": "...", "title"?: "...", "workflow"?: "auto\|standard\|dev\|review\|doc\|answer\|diagnose", "repoIds"?: [...], "projectId"?: "..."}`；可带 `?group=` |
| GET | `/api/running` | 执行中总览（`?group=`；`group=all` 全部工作空间）：`{tasks[], total, scheduleRuns[], scheduleTotal, now}`。`tasks` 为普通执行中任务卡片（`queued/building/reviewing/testing`，不含定时执行），`scheduleRuns` 为 `running` 状态的定时执行；详见下 |
| GET | `/api/tasks/{id}` | 任务详情（运行、会话、输入、事件、产物、阶段、项目、验证等） |
| POST | `/api/tasks/{id}/actions` | 人工动作（见下） |
| POST | `/api/tasks/{id}/archive` | 归档（不可撤销，终态只读） |
| POST | `/api/tasks/{id}/project` | 设置项目 `{"projectId": "..."}`（空值取消归属） |
| POST | `/api/tasks/{id}/workflow` | 修改工作流 `{"workflow": "dev"}`（会取消运行、重置阶段并重启） |
| POST | `/api/tasks/{id}/deploy-confirm` | 部署门确认：`{"url": "...", "commits": [{"repo": "...", "commit": "..."}], "accountNote"?: "...", "note"?: "..."}` |
| GET | `/api/tasks/{id}/stages` | 阶段计划/尝试/决策视图 |
| POST | `/api/tasks/{id}/subagent` | 触发一次 subagent |
| GET | `/api/tasks/{id}/artifacts/{aid}` | 读取/下载产物：文本类返回 JSON（含 `content`）；图片内联返回；`?download=1` 以附件下载；`?raw=1` 以扩展名对应的 MIME 内联返回原始字节（PDF/Word/Excel/PPT/HTML/CSV/TSV/JSON/图片等，供浏览器端预览器读取） |
| GET | `/api/runs/{id}/trace` | 运行 trace（run + `run_events`） |

### 任务动作 `POST /api/tasks/{id}/actions`

请求体：`{"action": "...", ...}`：

| action | 参数 | 说明 |
| --- | --- | --- |
| `signoff` | — | 签收（仅 `awaiting_signoff`） |
| `return` | `reason` | 退回修改；已签收任务会重新打开 |
| `reopen` | `reason` | 已签收任务重新打开迭代 |
| `answer` | `text` | 回答待确认问题 / 回复人工门 / E2E 豁免等 |
| `retry` | `note`? | 失败/停止后重试（已签收也可重新打开） |
| `stop` | — | 停止任务 |
| `retitle` | — | 重新生成任务标题 |
| `archive` | — | 等价于 `/archive`（推荐用专用接口） |

### 执行中与运行元数据

`GET /api/running` 返回：

```json
{
  "tasks": [ /* 普通执行中任务卡片，含 activeRun */ ],
  "total": 1,
  "scheduleRuns": [ /* running 的定时执行，含 executionRuns */ ],
  "scheduleTotal": 1,
  "now": 1767000000000
}
```

- 普通任务的 `activeRun` 与定时执行的 `executionRuns[]` 使用同一组轻量元数据字段：`id`、`role`、`status`、`executor`、`model`、`reasoning`、`mcpServers[]`、`skills[]`、`toolCalls`、`thoughtChars`、`tokens`、`metaCaptured`、`started_at`、`ended_at`、`input_kind`、`context_used`、`context_window`、`context_pct`、`stop_reason`、`error`。
- `metaCaptured` 表示该 run 是否记录了执行环境（`reasoning/mcpServers/skills`）；上线前的历史 run 为 `false`，工作台显示「未记录」。
- 完整思考 / 工具链仍通过 `GET /api/runs/{id}/trace` 懒加载；`#/running` 与定时任务执行记录用同一 trace 抽屉展示。

## 3. 工作空间、角色与能力

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET / POST | `/api/groups` | 列表 / 创建工作空间 |
| PUT | `/api/groups/{id}` | 更新名称、描述、slug、`autoArchiveDays`、`scheduleArtifactRetentionDays` 等 |
| POST | `/api/groups/{id}/activate` | 切换当前工作空间 |
| GET / POST / DELETE | `/api/groups/{id}/logo` | Logo 读取/上传/删除（≤4MB） |
| GET | `/api/capabilities` | 角色、执行器、MCP、Skills、仓库、项目、Runtime 路径等汇总 |
| GET | `/api/roles` | 角色配置列表 |
| PUT | `/api/roles/{role}` | 更新角色：`instructions` / `executor` / `model` / `reasoning` |
| POST | `/api/roles/{role}/reset` | 恢复默认角色指令/配置 |
| GET / POST | `/api/mcp` | MCP 列表（脱敏）/ 新建 |
| PUT / DELETE | `/api/mcp/{id}` | 更新 / 删除 MCP |
| POST | `/api/mcp/import-runtime` | 从运行时配置导入 MCP |
| POST | `/api/mcp/test` | 测试未保存的 MCP 配置 |
| POST | `/api/mcp/{id}/test` | 测试已保存 MCP |
| GET / POST | `/api/browser-logins` | 当前登录用户的网站登录凭据列表（脱敏）/ 新建 |
| PUT / DELETE | `/api/browser-logins/{id}` | 更新 / 删除网站登录凭据（密码留空=不修改） |
| GET / POST | `/api/skills` | Skills 列表 / 新建 |
| GET / PUT / DELETE | `/api/skills/{id}` | Skill 详情 / 更新 / 删除 |
| POST | `/api/skills/sync-runtime` | 从 Runtime 目录导入/同步 Skills |
| GET / POST | `/api/repos` | 代码库列表 / 新建 |
| PUT / DELETE | `/api/repos/{id}` | 更新 / 删除代码库 |
| GET / POST | `/api/projects` | 项目列表 / 新建 |
| PUT / DELETE | `/api/projects/{id}` | 更新 / 删除项目 |

`scheduleArtifactRetentionDays`（也接受 snake_case `schedule_artifact_retention_days`）：定时任务产物保留天数，整数 `0–3650`，默认 `30`；`0` 表示不自动清理。`GET /api/groups` 返回该字段；越界或非法值返回 400。该设置只影响定时任务产物，普通任务产物不受影响。

## 4. 工作流、会话与设置

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/workflows` | 工作流列表（含 `auto` 识别规则） |
| POST | `/api/workflows/auto/preview` | 试匹配：`{"prompt": "...", "semantic"?: true}` |
| PUT | `/api/workflows/{id}` | 更新工作流/自动规则；`id=auto` 保存识别规则 |
| POST | `/api/workflows/{id}/reset` | 恢复内置默认 |
| GET | `/api/sessions` | 主会话 / 任务会话 / Agent 会话 / handoff / 运行摘要 |
| GET | `/api/sessions/{id}` | 会话详情（handoff、运行、主会话链） |
| POST | `/api/main/rotate` | 手动轮替当前工作空间主 Session |
| GET / PUT | `/api/settings` | 读取/更新设置（策略、反馈目标等） |
| GET | `/api/models?executor=` | 执行器模型目录 |
| GET | `/api/runtimes` | Runtime 注册/心跳/CLI 探测 |
| POST | `/api/runtimes/cli/refresh` | 触发 CLI 探测刷新 |
| POST | `/api/runtimes/register` | Runtime 注册/心跳（Runtime 调用） |

## 5. 产物、用量与定价

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/artifacts` | 产物列表（交付物 + 验收记录，含普通任务与定时任务产物）：`{items[], total, byCategory, byKind, bySource, byWorkflow, byStatus, groupId}`；`?group=` / `group=all` 限定范围，详见下 |
| POST | `/api/artifacts/cleanup` | 条件批量清理（支持 `dryRun` 预演）：按来源与筛选条件匹配并删除产物文件与记录 |
| DELETE | `/api/artifacts/{id}` | 单份删除产物（文件 + 记录），返回释放空间 |
| GET | `/api/pricing` | 模型价格表 |
| POST | `/api/pricing` | 新增/更新价格 |
| POST | `/api/pricing/delete` | 删除价格 |
| POST | `/api/pricing/refresh` | 从执行器目录/本地缓存导入价格 |
| POST | `/api/pricing/recalculate` | 按当前价格重算历史成本 |
| GET | `/api/holidays` | 节假日日历 |
| POST | `/api/holidays/refresh` | 刷新节假日 |

### 产物列表、清理与保留

`GET /api/artifacts` 每个 item 除原有字段（`task_id`、`task_code`、`task_title`、`task_status`、`kind`、`category`、`size`、`preview_url`、`content_url`、`download_url` 等）外，新增：

- `source`：`task`（普通任务产物）或 `schedule`（定时任务产物）；`is_schedule` 为布尔值；`schedule_id`、`schedule_name` 标识来源定时任务；
- `workflow`、`workflow_label`：任务类型（工作流）；
- `task_status`、`task_status_label`、`task_created_at`：任务状态与创建时间；
- 统计：`bySource`、`byWorkflow`、`byStatus`（同时保留 `byCategory`、`byKind`）。

来源 / 任务类型 / 状态 / 时间 / 关键词筛选由工作台基于这些字段完成（普通任务产物与定时任务产物用互斥 tab 分开）；服务端批量清理接口接受同名过滤条件。

`POST /api/artifacts/cleanup` 请求体（均可省略，范围默认为当前工作空间）：

| 字段 | 说明 |
| --- | --- |
| `source` | `task` / `schedule` / `all`；清理弹窗固定为当前 tab 的来源，不跨类删除 |
| `category` | `deliverable` / `verification` / `all` |
| `workflow` | 工作流 id 或 `all` |
| `taskStatus`（别名 `status`） | 任务状态或 `all` |
| `kind` | 产物类型（`markdown`/`pdf`/`docx`/`xlsx`/`pptx`/`html`/`csv`/`tsv` 等）或 `all` |
| `q` | 关键词：匹配产物名 / 路径 / 任务编号 / 任务标题 / 发起人 / 定时任务名 |
| `createdAfter` / `createdBefore` | 产物创建时间（毫秒时间戳；`createdAfter` 含、`createdBefore` 不含） |
| `excludeActive` | `true` 时跳过执行中任务（`queued/building/reviewing/testing`） |
| `dryRun` | `true` 只统计不删除 |

来源 / 任务类型过滤说明：定时任务产物通过 `source=schedule` 选择（没有单独的 `schedule` 参数），普通任务产物用 `source=task`；`workflow` 按任务类型过滤；`taskStatus`（别名 `status`）按任务状态过滤。`GET /api/artifacts` 返回组内全部产物并在前端完成上述筛选；`POST /api/artifacts/cleanup` 在服务端按同一组条件匹配。

响应：

- `dryRun: true` → `{"ok": true, "dryRun": true, "matched": N, "ids": [...], "totalBytes": N}`；
- 实际删除 → `{"ok": failed.is_empty(), "matched": N, "deleted": N, "failed": [{"id","name","error"}], "freedBytes": N}`；逐份删除，失败项返回原因。
- `DELETE /api/artifacts/{id}` → `{"ok": true, "id": "...", "deleted": 1, "freedBytes": N}`；产物不存在或不属于当前工作空间返回 404；路径非法或目标不是普通文件时返回 400。

删除边界与自动保留：

- 只删除 `artifacts` 记录与**任务工作区内的普通文件**：拒绝绝对路径、`..`、符号链接与目录；工作区或文件已不存在时仍允许清理对应记录；工作区外的副本（已下载文件、已分享链接等）不受影响。
- 定时任务产物按工作空间 `scheduleArtifactRetentionDays` 自动清理（默认 30 天，`0`=不自动清理，范围 0–3650）；后台 sweeper 只匹配 `source=schedule`、创建时间早于截止点且任务非执行中的产物，普通任务产物不自动清理。清理间隔见 `PUCK_ARTIFACT_RETENTION_INTERVAL_MS`（[CONFIGURATION.md](CONFIGURATION.md)）。

## 6. 验证（E2E）

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/tasks/{id}/verify` | 当前验证状态、profile、activeEnv、runs、report、gate |
| POST | `/api/tasks/{id}/verify/env` | 启动验证环境 |
| GET | `/api/tasks/{id}/verify/env/{env_id}` | 环境详情 |
| POST | `/api/tasks/{id}/verify/env/{env_id}/stop` | 停止环境 |
| GET | `/api/tasks/{id}/verify/env/{env_id}/logs` | 服务日志（`?service=&tail=`） |
| POST | `/api/tasks/{id}/verify/run` | 执行 `./puck-verify test`（`{"envId": "..."}`） |
| GET | `/api/tasks/{id}/verify/run/{run_id}` | 运行状态 |
| GET | `/api/tasks/{id}/verify/run/{run_id}/log` | 运行日志 |

`puck-verify` CLI 即调用这些接口；细节见 [VERIFICATION.md](VERIFICATION.md)。

## 7. 反馈

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET / POST | `/api/feedback` | 列表 / 新建反馈 |
| PUT / DELETE | `/api/feedback/{id}` | 更新 / 删除反馈 |
| POST | `/api/feedback/{id}/to-task` | 转为迭代任务（落在设置中的目标工作空间/项目） |

## 8. 示例

```bash
# 健康检查
curl -sS http://127.0.0.1:8000/api/health

# 创建一个任务（显式 answer 工作流）
curl -sS -X POST http://127.0.0.1:8000/api/tasks \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"用三句话解释这个仓库的用途","workflow":"answer"}'

# 查看任务
curl -sS http://127.0.0.1:8000/api/tasks/PUCK-1

# 签收
curl -sS -X POST http://127.0.0.1:8000/api/tasks/PUCK-1/actions \
  -H 'Content-Type: application/json' -d '{"action":"signoff"}'

# 回答待确认问题
curl -sS -X POST http://127.0.0.1:8000/api/tasks/PUCK-1/actions \
  -H 'Content-Type: application/json' -d '{"action":"answer","text":"确认"}'

# 查看执行中（普通任务与定时任务）
curl -sS http://127.0.0.1:8000/api/running

# 产物清理预演（不删除）
curl -sS -X POST http://127.0.0.1:8000/api/artifacts/cleanup \
  -H 'Content-Type: application/json' \
  -d '{"source":"schedule","dryRun":true}'

# 以原始字节内联读取产物（PDF/Office/HTML 等预览器使用）
curl -sS 'http://127.0.0.1:8000/api/tasks/PUCK-1/artifacts/<artifact-id>?raw=1' -o preview.bin
```

> 注意：开源版不包含外部聊天平台、内部工单/发布审计或内部交付契约相关接口；所有任务交互都在工作台 / 本 API 内完成。

## 9. 定时任务

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/schedules` | 列表：`{schedules[], templates[], groups[], stats{total,enabled,running,todayRuns,failed24h,nextRunAt,nextScheduleId,nextScheduleName}, now}`；每个 schedule 含 `recentRuns`（最近 5 条，含 `result`、`artifacts[]` 预览/下载链接、`executionRuns[]`、`requesterName`、`scheduleName`） |
| POST | `/api/schedules` | 创建：`{"preset": "ai_news\|weekly_report\|follow_up\|custom", "name", "ruleKind", "timeOfDay", "weekday"?, "cronExpr"?, "groupId"?, "projectId"?, "workflow"?, "prompt"?, "outputTemplate"?, "titleTemplate"?, "options"?, "enabled"?}`；工作流仅 `answer/doc/standard/review` |
| PUT | `/api/schedules/{id}` | 更新（支持 `{"enabled": false}` 局部更新）；重新计算 `next_run_at` |
| DELETE | `/api/schedules/{id}` | 删除任务与运行记录（内部任务行保留、不再展示） |
| POST | `/api/schedules/{id}/run` | 立即运行；返回 `{run, task}`；重叠运行返回 400 |
| GET | `/api/schedules/{id}/runs?limit=8&offset=0&status=failed` | 分页执行记录：`limit` 1–100（默认 30）、`offset` 默认 0、`status` 支持 `done/failed/skipped/cancelled/waiting_input/running`（空或未知按全部）；返回 `{schedule, runs[], total, offset, limit, status, statusCounts{all,running,waiting_input,done,failed,skipped,cancelled}, now}`；每条 run 含 `executionRuns[]`、`requesterName`、`scheduleName`、`taskCode`（`SCH-*`）等 |
| POST | `/api/schedules/preview` | 无副作用预览：提醒模式返回 `digest/counts/empty`；任务模式返回渲染后的 `title/prompt/window*/dataIncluded/outputTemplate`；均返回 `nextRunAt/nextRunLabel` |

说明：

- 任务模式的内部执行任务（`tasks.schedule_id` 非空）不出现在 `/api/todos`、`/api/tasks`、`/api/overview`、`/api/sessions` 与工作空间任务计数中；其交付物仍出现在 `/api/artifacts`，以 `source=schedule` 归入产物库「定时任务产物」tab。
- **执行编号**：定时执行使用独立执行编号 `SCH-YYYYMMDD-XXXXXX`（6 位字母数字来自运行 ID 尾段，冲突追加 `-2` 等），不调用普通任务编号序列、不消耗工作空间 `task_seq`。`taskCode` 即该编号，产物读取 / 预览 / 下载路径使用 `tasks/{SCH-...}/artifacts/{aid}`。启动迁移会把历史上的定时任务编号改为 `SCH-*` 并回填 `task_seq`（幂等）。
- **执行过程**：每条 run 含 `executionRuns[]`，按开始时间排序，每项字段包括 `id`、`role`、`status`、`executor`、`model`、`reasoning`、`mcpServers[]`、`skills[]`、`toolCalls`、`thoughtChars`、`tokens`、`metaCaptured`、`started_at`、`ended_at`、`input_kind`、`context_used`、`context_window`、`context_pct`、`stop_reason`、`error`；另返回 `requesterName`（发起人）与 `scheduleName`（定时任务名）。执行记录页据此展示「执行过程」卡，并可打开 `GET /api/runs/{runId}/trace` 查看思考 / 工具链。
- 历史 run 若没有记录 `reasoning/mcpServers/skills`，`metaCaptured` 为 `false`，工作台显示「未记录」；思考 / 工具事件仍可查看。
- **产物保留**：定时任务产物按工作空间 `scheduleArtifactRetentionDays`（默认 30，`0`=不自动清理）由后台清理；普通任务产物仅手动清理。删除 / 清理接口见 [第 5 节](#5-产物用量与定价)。
- 用量统计 `/api/usage` 中，定时运行按「定时任务 + 任务名」聚合（`isSchedule: true`），任务筛选项不列内部任务。
- 执行记录为工作台内记录；开源版不向外部聊天系统推送。
- 完整说明见 [SCHEDULED_TASKS.md](SCHEDULED_TASKS.md)。
