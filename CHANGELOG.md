# Changelog

## Unreleased — 定时任务与导航/页面重构（2026-12-29）

### Scheduled tasks (定时任务)

- New `#/schedules` page: platform-level scheduled automation with daily / workdays / weekly / last-workday-of-week / 5-field cron triggers in `Asia/Shanghai`, using the statutory holiday calendar plus make-up workdays (`holiday_calendar.workdays`).
- Two execution modes: `task` creates an internal auto-signed task (fixed title + rendered prompt + optional data injection) whose results and artifacts live in the schedule's execution record; `reminder` deterministically summarizes pending tasks (signoff / confirmation / failed / stuck) without calling a model.
- Four presets: AI industry news digest, personal weekly report, follow-up reminder and custom task. Weekly reports inject Puck tasks/deliverables, current todos and run statistics.
- Reliability: `(schedule_id, scheduled_for)` idempotency, catch-up windows, missed-run `skipped`, overlap protection, failure/stopped/needs-input state synced to execution records, automatic archive after workspace retention.
- Execution records: paginated (8 per page), status filters with counts, expandable Markdown result + artifact preview/download.
- New schema: `schedules`, `schedule_runs`; `tasks.schedule_id` / `schedule_run_id`; internal scheduled tasks are excluded from todos/tasks/archived/artifacts/overview/sessions/usage task options.
- No external chat or internal ticket integration: task and reminder results stay in the workbench.

### Navigation and workbench

- Sidebar reorganized into 总览 (standalone) + 任务 / 资源 / 统计 / 设置 groups; group headers collapse with persisted state and auto-expand when navigating into them.
- 智能体 merges 子 Agent and 工作流 into one entry with tabs (`/agents?tab=roles|workflows`); legacy `/workflows` and `/capabilities?tab=…` links still work.
- Settings sub-tabs moved to sidebar sub-items (工作空间 / 运行策略 / 执行器与 Runtime, `?tab=` driven); legacy `?tab=group` still maps to workspace.
- Scheduled-task page uses a master-detail layout (task list + selected task detail), single-line summary strip, full-page editor (`#/schedules/new`, `#/schedules/:id/edit`) and mobile list↔detail navigation.
- Scheduled artifact preview hides the internal task code and links back to the schedule execution record.

### Tests

- Rust: `36 lib + 257 bin = 293 passed` (adds schedule tests: work calendar/holidays, daily/workdays/weekly/last-workday/cron next-run, templates, windows, validation, digest, auto-signoff, pagination/status filter).
- Web: `npm test` and `npm run build` pass.

## 0.3.2 — Open-source edition (2026-12-29)

First public, self-hosted release of Puck.

### Highlights

- Full multi-agent workbench: tasks, six editable workflows, stage engine, human gates, diagnostics, E2E verification, artifacts, usage/pricing, feedback, archiving and workspace lifecycle.
- Four coding-agent executors (DSH ACP, opencode ACP, pi RPC, Codex CLI) with per-role model/reasoning configuration and platform MCP/Skills injection.
- Platform/Runtime split with a standalone `puck-runtime` execution plane.
- Git-branch deliverable verification (`git_branch`), including pushed-remote checks.
- Isolated E2E verification (`puck.verify.json` + `./puck-verify`) with evidence-bound report gates and local/deploy modes.

### Open-source cleanup

- Removed internal chat-platform, internal ticket/release-audit and internal service integrations, plus their modules, configuration, database tables and tests.
- Removed historical reports, research archives, internal screenshots, deployment notes and runtime data from the repository.
- Repackaged the tree as `server/` + `web/` + `scripts/` + `docs/`.
- Generalized default workspace/task prefixes, identities and test fixtures; no credentials, internal URLs, employee data or real customer data remain.
- Added MIT license, README (Chinese/English), architecture/configuration/workflows/executors/verification/development/API docs, contributing/security/conduct guides and CI.
