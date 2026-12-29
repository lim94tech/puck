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
| GET | `/api/tasks` | 任务列表（`?archived=1` 已归档、`?includeArchived=1` 含归档、`?status=` 等） |
| POST | `/api/tasks` | 创建任务：`{"prompt": "...", "title"?: "...", "workflow"?: "auto\|standard\|dev\|review\|doc\|answer\|diagnose", "repoIds"?: [...], "projectId"?: "..."}`；可带 `?group=` |
| GET | `/api/tasks/{id}` | 任务详情（运行、会话、输入、事件、产物、阶段、项目、验证等） |
| POST | `/api/tasks/{id}/actions` | 人工动作（见下） |
| POST | `/api/tasks/{id}/archive` | 归档（不可撤销，终态只读） |
| POST | `/api/tasks/{id}/project` | 设置项目 `{"projectId": "..."}`（空值取消归属） |
| POST | `/api/tasks/{id}/workflow` | 修改工作流 `{"workflow": "dev"}`（会取消运行、重置阶段并重启） |
| POST | `/api/tasks/{id}/deploy-confirm` | 部署门确认：`{"url": "...", "commits": [{"repo": "...", "commit": "..."}], "accountNote"?: "...", "note"?: "..."}` |
| GET | `/api/tasks/{id}/stages` | 阶段计划/尝试/决策视图 |
| POST | `/api/tasks/{id}/subagent` | 触发一次 subagent |
| GET | `/api/tasks/{id}/artifacts/{aid}` | 读取/下载产物（`?download=1`） |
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

## 3. 工作空间、角色与能力

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET / POST | `/api/groups` | 列表 / 创建工作空间 |
| PUT | `/api/groups/{id}` | 更新名称、描述、slug、自动归档天数等 |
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
| GET / POST | `/api/skills` | Skills 列表 / 新建 |
| GET / PUT / DELETE | `/api/skills/{id}` | Skill 详情 / 更新 / 删除 |
| POST | `/api/skills/sync-runtime` | 从 Runtime 目录导入/同步 Skills |
| GET / POST | `/api/repos` | 代码库列表 / 新建 |
| PUT / DELETE | `/api/repos/{id}` | 更新 / 删除代码库 |
| GET / POST | `/api/projects` | 项目列表 / 新建 |
| PUT / DELETE | `/api/projects/{id}` | 更新 / 删除项目 |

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
| GET | `/api/artifacts` | 产物列表（交付物 + 验收记录） |
| GET | `/api/pricing` | 模型价格表 |
| POST | `/api/pricing` | 新增/更新价格 |
| POST | `/api/pricing/delete` | 删除价格 |
| POST | `/api/pricing/refresh` | 从执行器目录/本地缓存导入价格 |
| POST | `/api/pricing/recalculate` | 按当前价格重算历史成本 |
| GET | `/api/holidays` | 节假日日历 |
| POST | `/api/holidays/refresh` | 刷新节假日 |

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
```

> 注意：开源版不包含外部聊天平台、内部工单/发布审计或内部交付契约相关接口；所有任务交互都在工作台 / 本 API 内完成。

## 9. 定时任务

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/schedules` | 列表：`{schedules[], templates[], groups[], stats{total,enabled,running,todayRuns,failed24h,nextRunAt,nextScheduleId,nextScheduleName}, now}`；每个 schedule 含 `recentRuns`（最近 5 条，含 `result` 与 `artifacts[]` 预览/下载链接） |
| POST | `/api/schedules` | 创建：`{"preset": "ai_news\|weekly_report\|follow_up\|custom", "name", "ruleKind", "timeOfDay", "weekday"?, "cronExpr"?, "groupId"?, "projectId"?, "workflow"?, "prompt"?, "outputTemplate"?, "titleTemplate"?, "options"?, "enabled"?}`；工作流仅 `answer/doc/standard/review` |
| PUT | `/api/schedules/{id}` | 更新（支持 `{"enabled": false}` 局部更新）；重新计算 `next_run_at` |
| DELETE | `/api/schedules/{id}` | 删除任务与运行记录（内部任务行保留、不再展示） |
| POST | `/api/schedules/{id}/run` | 立即运行；返回 `{run, task}`；重叠运行返回 400 |
| GET | `/api/schedules/{id}/runs?limit=8&offset=0&status=failed` | 分页执行记录：`limit` 1–100（默认 30）、`offset` 默认 0、`status` 支持 `done/failed/skipped/cancelled/waiting_input/running`（空或未知按全部）；返回 `{schedule, runs[], total, offset, limit, status, statusCounts{all,running,waiting_input,done,failed,skipped,cancelled}, now}` |
| POST | `/api/schedules/preview` | 无副作用预览：提醒模式返回 `digest/counts/empty`；任务模式返回渲染后的 `title/prompt/window*/dataIncluded/outputTemplate`；均返回 `nextRunAt/nextRunLabel` |

说明：

- 任务模式的内部执行任务（`tasks.schedule_id` 非空）不出现在 `/api/todos`、`/api/tasks`、`/api/artifacts`、`/api/overview`、`/api/sessions` 与工作空间任务计数中；结果与交付物通过定时任务执行记录读取（`artifacts[].previewUrl` / `downloadUrl`）。
- 用量统计 `/api/usage` 中，定时运行按「定时任务 + 任务名」聚合（`isSchedule: true`），任务筛选项不列内部任务。
- 执行记录为工作台内记录；开源版不向外部聊天系统推送。
- 完整说明见 [SCHEDULED_TASKS.md](SCHEDULED_TASKS.md)。
