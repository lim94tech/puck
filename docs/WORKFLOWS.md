# 工作流与阶段引擎

Puck 的“工作流”不是一段描述文字，而是会被编译为**可执行阶段计划**（`task_stages` / `stage_attempts` / `decision_requests`）并由阶段引擎驱动。任务创建时会快照当时的工作流配置，之后的编辑只影响新任务，不会改变在途任务。

## 1. 任务状态

| 状态 | 含义 |
| --- | --- |
| `queued` | 已创建，等待开始 |
| `building` / `reviewing` / `testing` | 正在由 Builder / Reviewer / Tester 执行 |
| `needs_input` | 等待用户确认或补充信息（决策/人工门/Builder 提问） |
| `awaiting_signoff` | 交付完成，等待用户签收 |
| `done` | 已签收 |
| `failed` | 执行失败（可重试/补充要求） |
| `cancelled` | 已停止 |
| `archived` | 已归档，只读终态，不可再执行/修改 |

已签收/已停止任务超过工作空间保留期（默认 7 天，可配置）自动归档；归档会停止在途运行、关闭未答问题、保留交付物与过程记录，并清理 `repos/` 以释放磁盘空间。

## 2. 内置工作流

| ID | 默认阶段 | 说明 |
| --- | --- | --- |
| `standard` | Builder 产出 → Reviewer 审核 → Tester 验收 | 通用完整交付 |
| `dev` | 需求对齐（Builder）→ 需求确认（你）→ 方案（Builder）→ 方案审核（Reviewer）→ 方案确认（你，仅在 PLAN 有待确认项时停）→ 实现（Builder）→ Code Review（Reviewer）→ Tester 验收 | 功能/修复/重构；需求对齐单 `REQUIREMENTS.md` 是验收基线 |
| `review` | Reviewer 评审/巡检（仅只读） | CR、代码评审、运维巡检；产出 `review-report.md` |
| `doc` | Builder 产出/执行 → Reviewer 审核/复核 | 文档/方案/报告，或真实运维/平台操作（要求实际执行并回读证据） |
| `answer` | Builder | 快速问答/调研；产出 `answer.md` |
| `diagnose` | Builder 定位（只读）→ Reviewer 复核 → 是否跟进修复（你）→ [需要修复] Builder 实现 → Reviewer → Tester；[无需修复] 直接结案 | 故障/根因分析；产出 `diagnosis.md` + `diagnosis.json` |

`auto` 是识别入口而不是阶段模板：创建任务时如果未显式指定工作流，主 Agent 会先做语义分类（`answer / review / diagnose / doc / dev / standard`），分类失败时回退到项目默认工作流，最后回退到关键词规则。规则与回退可在「工作流 → 自动识别」编辑并「试匹配」。

### 需求对齐与方案门禁（dev）

- `REQUIREMENTS.md` 要求固定章节：目标复述、逐仓库交付面、关键行为场景（含反例/否定边界）、AC 编号、默认假设、这次不做、需要你确认；平台会校验格式，未通过时退回 Builder 修改，不打扰用户。
- 用户在「需求确认（你）」明确确认后，才能进入方案与实现；确认答复注入后续 Builder。
- `PLAN.md` 的「待确认项」非空时，`方案确认（你）` 会停下等待；写「无」或没有该小节则自动通过。
- Reviewer / Tester 以 `REQUIREMENTS.md` 的 AC / 场景表作为需求基线；Tester 的 E2E 报告需按 AC 覆盖并绑定真实证据。

## 3. Stage Engine

- `compile_stage_plan_mode` 把工作流 `stages` 编译为阶段计划；人工门、Agent 阶段、返工/交付节点会在编译期处理，门禁关闭时剔除或补全 Reviewer/Tester。
- **门禁判定**：
  - Reviewer/Tester 的显式结论以最后一条独立成行的 `VERDICT: PASS|FAIL` 为准；缺失时 fail closed（按未通过处理）。
  - Tester 存在 `puck.verify.json` 时，以 `verification/report.json` 与实跑证据门禁为准（报告优先于自由文本）。
  - `review`（仅 Reviewer）的 verdict 是评审报告结论，不触发 Builder 返工。
- **返工**：Reviewer/Tester FAIL 会在轮次预算内退回最近的 Builder 阶段；同一阶段新 attempt；达到上限后升级为人工决策（可继续加轮或停止）。
- **人工门/提问**：Builder `NEEDS_USER`、诊断结论门、需求确认门、方案确认门、通用人工门、部署门、E2E 阻塞都会落 `decision_requests`，在工作台待办/任务详情展示并可回复。
- **运行中插话**：Builder/Reviewer/Tester 运行期间用户追加的补充会通过 `interrupt_resume` 软取消当前轮并在同一 Agent Session 继续，记录为新的 attempt/run。
- **中止与恢复**：服务重启会把未完成的 run 标记失败、取消 Runtime 中残留 run，并保留任务/阶段/输入；等待确认的输入可以继续。

## 4. 人工门一览

| 门 | 触发 | 行为 |
| --- | --- | --- |
| 需求确认 | `dev` 工作流，Builder 完成需求对齐单之后 | 展示 `REQUIREMENTS.md` 全文；明确确认后才继续 |
| 方案确认 | `dev` 的 `PLAN.md` 有待确认项 | 展示待确认项清单；没有则自动通过 |
| 是否跟进修复 | `diagnose` 完成定位/复核后 | 根据诊断状态给出选项：修复 / 无需修复直接结案 / 继续定位 |
| 部署门 | `deploy` E2E 模式下的 Tester 预验收之后 | 人填写测试环境 URL + 逐 repo commit + 测试账号/数据范围；Tester 随后对该环境做远程 E2E |
| 通用确认门 | 工作流画布中的 `kind=gate` 节点 | 展示问题/选项，回复后继续 |
| Builder 提问 | Builder 输出 `NEEDS_USER:` | 记录为决策请求，待用户回答 |
| E2E 阻塞 | Tester 报告 `BLOCKED` | 不下发 Builder 返工；等待修环境/豁免/停止 |

用户可通过任务详情的回复框或 `POST /api/tasks/{id}/actions` 的 `answer` 动作回复；`dev`/`standard` 等需要 E2E 的工作流支持在回复中明确「豁免 E2E」，记录人工豁免后按交付物本身验收。

## 5. 交付契约（git_branch）

Builder 阶段可以声明交付要求：在最终回复的 ```puck-deliverables JSON 块或工作区 `.puck/deliverables.json` 里提交证据。当前支持：

```json
{
  "git_branch": [
    {"repo": "demo-api", "branch": "feature/retry", "base": "main"}
  ]
}
```

- 引擎真实校验：分支存在、相对基线有提交且有文件改动（纯文档改动不算开发实现）、`head` 如填写需一致。
- 如仓库配置了 `origin` 远端，还会校验远端已 push 且 head 一致。
- 多仓库改动请提交数组；引擎还会扫描任务工作区 `repos/` 下其它位于非默认交付分支且确实领先的仓库并补入记录。
- 校验失败会在同阶段返工（最多约 3 次），仍失败则升级人工。
- 任务详情会展示已核验的分支/提交/改动统计；`deploy` 模式的部署门清单也来自这些记录。

## 6. 自动分类与规则

- **语义优先**：通过主 Agent 配置的执行器/模型调用分类器 prompt；返回 `{workflow, confidence, reason}`。单次分类失败（执行器报错、超时 / 无输出、输出无法解析为约定 JSON）会**自动重试一次**（共 2 次尝试，间隔约 0.8 秒；每次尝试都有超时上限并记录 `attempt` 日志），两次都失败才回退。
- **项目默认**：语义结果为通用 `standard` 或分类不可用时，使用项目 `defaultWorkflow`。
- **关键词兜底**：可配置有序规则（每条规则=关键词列表 → 工作流）与回退工作流；内置默认覆盖复核/代码评审、开发、问答、文档/方案/运维操作、标准交付并带只读守卫（例如“查一下工单状态”不会误判为写操作）。
- **排查类兜底（diagnose）**：在原有「根因 / 定位原因 / 排查一下 / 排查原因 / 查一下原因 / 问题定位 / 故障分析 / 只查不改」等关键词外，补充「排查问题 / 排查故障 / 排查异常 / 问题排查 / 排查下 / 帮我排查 / 帮忙排查 / 什么情况 / 怎么回事 / 什么原因 / 啥情况 / 咋回事 / 查一下为什么 / 查下为什么 / 看看为什么 / 看下为什么 / 查查原因」等表述；**裸「排查」仍不收录**（避免「写一个排查脚本」这类开发请求被误判为 `diagnose`）。命中开发动作等守卫条件时仍按 `dev` 等对应工作流处理；“解释一下为什么会有这个问题”仍为 `answer`、“帮我写一份复盘报告”仍为 `doc`。
- 显式选择的工作流永远优先；任务会记录 `workflow_source`（explicit/semantic/project-default/keyword-fallback）、`workflow_reason` 与置信度。

## 7. 扩展工作流

- 首选在工作台「工作流」页编辑：阶段节点（Agent / 人工门 / 返工 / 交付 / 产物）、角色、名称、说明、门禁、最大轮次、`requires`、触发条件；支持「恢复内置默认」。
- 代码层：内置定义在 `server/src/workflows.rs`，默认角色指令/阶段 prompt 在 `server/src/prompts.rs`；自动识别默认规则在 `prompts.rs` 的 `default_auto_workflow_config`。
- 快照机制：任务创建时保存 `workflow_config`；升级代码后只影响新任务，旧任务按快照执行。
