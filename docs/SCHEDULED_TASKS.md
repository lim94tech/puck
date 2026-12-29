# 定时任务（Scheduled Tasks）

平台级定时自动化：到点自动执行任务或汇总待跟进事项，结果进入工作台的**执行记录**，不生成任务卡片。

> 开源自托管版不包含外部聊天平台或内部工单集成。任务模式的交付物保存在任务工作区，可在执行记录中直接预览/下载；提醒模式的结果保存在执行记录中，不会向外部系统推送。

## 1. 触发规则

统一按 **Asia/Shanghai** 计算，支持：

| 规则 | 说明 |
| --- | --- |
| 每天 `daily` | 每天固定时间触发（含周末与节假日） |
| 每个工作日 `workdays` | 跳过法定节假日与周末；国务院调休补班日按工作日处理 |
| 每周固定日 `weekly` | 每周指定星期（1=周一 … 7=周日） |
| 每周最后一个工作日 `weekly_last_workday` | 按节假日日历取本周最后一个工作日；整周放假时跳到下一周 |
| 自定义 Cron `cron` | 5 字段（分 时 日 月 周），支持 `*`、列表、范围、步长、`0/7=周日`；按字面星期，不套节假日日历 |

节假日数据来自全局 `holiday_calendar`（国务院通知 / holiday-cn 回退），包含放假日 `dates` 与调休补班日 `workdays`；可在「设置 / 节假日」或 `POST /api/holidays/refresh` 刷新。

## 2. 执行模式

### 2.1 任务模式（`task`）

到点创建一个内部执行任务：

- 固定标题（来自 `title_template`，不会被 AI 标题改写）；
- 固定输出模板（`output_template`）与变量渲染；
- 可选统计窗口数据注入（Puck 任务与交付物、当前待办、平台运行统计）；
- 走现有工作流与产物流程；可用工作流仅 `answer`（快速问答/调研）、`doc`（文档/方案）、`standard`（标准交付）、`review`（评审/巡检）——定时任务需要自动完成，`auto` 与带人工门的流程不开放；
- 交付后**自动签收**（无手动签收步骤）；
- 内部任务**不出现在**待办、任务、已归档、产物库、概览、项目计数、Session 运行时与主 Agent 上下文中；结果与交付物只出现在定时任务的执行记录里；
- 执行记录中可展开查看 Markdown 结果与交付物（预览 / 下载）。

### 2.2 提醒模式（`reminder`）

不调用模型，确定性汇总当前需要人工跟进的平台事项：

1. 待你签收（`awaiting_signoff`）
2. 待你确认 / 回复（`needs_input` 或存在 open decision）
3. 失败待处理（`failed`）
4. 运行中卡住（`queued/building/reviewing/testing` 超过 `staleHours` 无更新）

结果写入执行记录。没有事项时：默认不记录提醒内容（运行状态仍为已完成并记录「没有需要跟进的事项，本次不打扰」）；开启「没有待跟进事项时也发一条确认」则记录一条空提醒。

### 2.3 运行记录

每次运行（含跳过）都有独立记录：

- 计划时间、自动/手动、状态、耗时、结果/错误、任务状态、交付物；
- 页面默认**每页 8 条**分页，底部显示「共 N 条 · 每页 8 条 · 第 X / Y 页」与上一页/下一页/页码（超过 7 页自动省略）；
- 支持按状态筛选：全部 / 已完成 / 失败 / 已跳过 / 已停止 / 等待确认 / 运行中（附数量）；
- 点击单条展开结果、错误与交付物；切换任务重置为第 1 页、全部状态；
- 失败、停止与 `needs_input` 都会同步到执行记录状态；`needs_input` 的记录可通过「去处理」打开内部任务详情。

## 3. 内置模板

| 模板 | 默认规则 | 说明 |
| --- | --- | --- |
| **AI 行业资讯日报** | 每天 09:00 | 汇总过去 24 小时全球 AI 行业资讯，固定日报模板（需要执行器具备联网检索能力；不可用时回退公开 RSS/新闻页） |
| **个人工作周报** | 每周最后一个工作日 16:00 | 汇总过去 7 天平台任务/交付物/待办/运行统计，固定七段模板 |
| **待跟进提醒** | 每个工作日 09:30（默认暂停） | 平台提醒模式；无事项不打扰 |
| **自定义任务** | 每天 09:00 | 自由指令；支持每天、工作日、每周、最后工作日与 Cron |

模板只在新建时预填，保存后可独立修改规则、指令、输出模板、工作空间、项目与工作流。

### 模板变量

`{{date}}`、`{{weekday}}`、`{{now}}`、`{{window_start}}`、`{{window_end}}`、`{{window_label}}`、`{{week_start}}`、`{{week_end}}`、`{{week_label}}`、`{{schedule_name}}`、`{{owner_name}}`、`{{scope_label}}`、`{{data}}`。

### 统计窗口

`last_24h`（过去 24 小时）、`last_7d`（过去 7 天）、`this_week`（本周一至触发时刻）、`last_calendar_week`（上一个自然周）、`none`。

## 4. 页面与操作

入口：侧栏「任务 → 定时任务」（`#/schedules`）。

- **主从布局**：顶部单行状态条（任务数、启用数、下次触发、今日已运行、近 24h 异常）；左侧任务列表（全部 / 启用 / 暂停筛选，规则、下次触发与运行状态）；右侧当前任务详情与执行记录。
- **任务详情**：名称、状态、方式标签、描述、启用开关；立即运行、编辑、删除；信息格展示下次触发、触发规则、统计窗口/巡检范围、工作空间/项目。
- **整页编辑**：`#/schedules/new`（可选 `?template=ai_news|weekly_report|follow_up|custom`）与 `#/schedules/:id/edit`，不使用弹窗。左侧分块表单（基础信息 / 触发规则 / 执行内容 / 状态），右侧固定摘要、预览生成指令/提醒内容与保存按钮；离开未保存会确认。
- **立即运行**：手动触发一次，不受补跑窗口限制；运行后自动展开新记录。
- **删除**：详情内二次确认；会一并删除运行记录。
- **移动端**：先显示任务列表，点选进入详情并带「返回任务列表」；390px 无横向溢出。

## 5. 可靠性与边界

- `(schedule_id, scheduled_for)` 唯一幂等；重复调度不会重复创建运行。
- 错过触发点有补跑窗口（日任务/工作日 4h、周任务 24h），超时记「已跳过」并推进下次触发。
- 同一任务存在运行中的执行时不重复创建（自动触发记跳过，手动提示稍后再试）。
- 服务启动后每 15 秒 tick 一次；`PUCK_SCHEDULES_DISABLED=1` 可关闭调度（种子与 API 仍可用）。
- 任务模式的内部任务仍参与工作空间自动归档（默认 7 天）；归档只回收 `repos/` 代码副本，交付物与执行记录保留。
- `Cron` 不套用法定节假日日历；只有 `workdays` / `weekly_last_workday` 会。
- 提醒模式不包含外部工单（如 DMesh）或聊天消息；仅覆盖平台任务状态。

## 6. 配置

可选环境变量（正常留空即可）：

| 变量 | 说明 |
| --- | --- |
| `PUCK_SCHEDULES_DISABLED=1` | 关闭调度循环（预置任务 seed 与 API 仍可用） |
| `PUCK_SCHEDULE_TICK_MS` | 调度 tick 间隔（毫秒，最小 500，默认 15000） |
| `PUCK_SCHEDULE_CATCHUP_MS` | 全局覆盖错过触发后的补跑窗口（毫秒；默认日任务/工作日 4h、周任务 24h） |

## 7. API

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/schedules` | 列表：`schedules[]`、`templates[]`、`groups[]`、`stats`；每个任务含 `recentRuns` 最近 5 条 |
| POST | `/api/schedules` | 创建（模板预填 + body 覆盖） |
| PUT | `/api/schedules/{id}` | 更新（支持 `{enabled}` 局部更新） |
| DELETE | `/api/schedules/{id}` | 删除任务与运行记录 |
| POST | `/api/schedules/{id}/run` | 立即运行（重叠返回 400） |
| GET | `/api/schedules/{id}/runs?limit=8&offset=0&status=failed` | 分页执行记录：`total/limit/offset/status/statusCounts` |
| POST | `/api/schedules/preview` | 无副作用预览：提醒摘要或渲染后的任务标题/指令/数据注入 |

详细参数与返回结构见 [API.md](API.md#9-定时任务)。

## 8. 数据表

- `schedules`：名称/说明、`preset`、`mode`、规则字段、`group_id`、`project_id`、`workflow`、`prompt`、`output_template`、`title_template`、`options`、`enabled`、`next_run_at`、`last_status`、`last_error`、`run_count`。
- `schedule_runs`：`schedule_id`、`scheduled_for`、`trigger`、`status`、`task_id`、`error`、`result`、`started_at`、`finished_at`；`UNIQUE(schedule_id, scheduled_for)`。
- `tasks` 增加 `schedule_id` / `schedule_run_id` 关联定时任务与运行。
- `holiday_calendar` 增加 `workdays`（调休补班日）。

## 9. 限制与后续方向

- 当前没有群聊/邮件/IM 推送；执行记录与工作台是唯一结果入口。
- 任务模式依赖已配置的 coding agent 执行器；资讯日报的联网检索取决于执行器能力。
- 周报数据来自平台自身（任务/交付物/待办/运行统计），不包含外部文档系统或工单系统。
- 后续可扩展：事件/条件触发（任务超时、失败、E2E 失败）、更多模板、通知渠道插件、按订阅人分发、独立执行器/重试策略。
