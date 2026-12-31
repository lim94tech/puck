# Puck

**Puck is an AI delivery-team workbench on top of coding-agent CLIs.** Give it a goal; Puck runs a real **Builder → Reviewer → Tester** pipeline through the coding agents installed on your machine, produces inspectable files in an isolated workspace, and keeps every thought, tool call, token count, artifact and verification report visible in the web UI.

[中文](README.md) · [Documentation](docs/README.md) · [MIT License](LICENSE)

> This is the **open-source, self-hosted edition** of Puck. It keeps the generic multi-agent delivery workbench, stage engine, four CLI executors, MCP/Skills, repositories & projects, E2E verification, artifact library, usage/pricing, feedback and archiving. It does **not** include any company-internal chat platform, internal ticket/release-audit system, or internal service integrations.
>
> **GitHub sync policy:** whenever the upstream Puck repository (internal, full-featured edition) changes, the generic part of that change must be ported to this open-source repository and pushed to GitHub `main` in the same work session — with open-source adaptation (remove internal-only integrations, internal links and internal data), passing tests and CI. A change that only lands upstream and is not synced here is considered incomplete. See [CONTRIBUTING.md](CONTRIBUTING.md) and the “Upstream sync / release flow” section in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Highlights

- **Multi-role delivery pipeline** — independent Builder / Reviewer / Tester agent sessions, explicit `VERDICT: PASS/FAIL` gates, automatic rework, human confirmation gates, return / retry / stop.
- **Editable workflows** — six built-ins (`standard`, `dev`, `review`, `doc`, `answer`, `diagnose`), a stage-flow designer, gate toggles, rework budgets, configurable auto-classification rules and a match preview. Auto-classification is semantic-first; a failed semantic classification is retried once before falling back to project defaults and keyword rules. Investigation fallback phrases now cover “什么情况 / 怎么回事 / 排查问题 / 帮我排查” etc. (bare “排查” stays excluded).
- **Running** — the sidebar “任务 → 执行中” entry (`#/running`) lists in-flight regular tasks and scheduled runs, showing the current role, CLI, model, reasoning effort, MCP servers, Skills, tool count and thought size, with one-click access to the execution trace. Run environment metadata is persisted when a run is created; historical runs without metadata show “未记录”.
- **Scheduled tasks** — `#/schedules`: daily / workdays / weekly / last workday of week / 5-field cron (Asia/Shanghai, statutory holidays with make-up workdays); task mode runs an internal auto-signed task (no task card / no todo), reminder mode summarizes pending follow-ups; four presets (AI news digest, weekly report, follow-up reminder, custom). The AI news digest uses six editorial sections + official-source-first sourcing + S/A/B heat with evidence + a hard time box and source/link validation; the personal weekly report uses the fixed email format 【值班问题】【本周工作】【下周计划】. Scheduled executions use their own `SCH-YYYYMMDD-XXXXXX` execution code without consuming the workspace task sequence; execution records expose per-run role / CLI / model / reasoning / MCP / Skills / tools / thought statistics and can open the execution trace directly; legacy default digest/weekly templates migrate automatically. Master-detail UI with full-page editor, paginated execution records (8 per page) and status filters.
- **Real stage engine** — compiled stage plans persisted in `task_stages` / `stage_attempts` / `decision_requests`; requirement alignment and confirmation, plan confirmation, diagnosis gate, deploy gate, E2E waiver and in-run steering (`interrupt_resume`).
- **Four coding-agent executors** — DSH ACP, opencode ACP, pi RPC and Codex CLI; per-role executor, model and reasoning effort; platform MCP servers and Skills injected into all four.
- **MCP & Skills** — per-workspace HTTP/stdio MCP registry with connection tests and secret redaction, multi-file Skills, runtime import/materialization, optional auto-seeded `playwright-mcp` / `drawio-mcp`.
- **Personal website login credentials** — open “个人管理” (`#/me`) from the sidebar user card to register site accounts. Credentials are scoped per user (not shared across workspaces), stored encrypted at rest (AES-256-GCM), and materialized into a 0600 `--secrets` file for Playwright MCP. The agent fills login forms with placeholder names; real values never enter the model context or logs. CAPTCHA / SMS / MFA hand-offs stop and ask the user instead of bypassing.
- **Projects, repositories & E2E** — register Git repos/local paths, project auto-assignment, `local` and `deploy` E2E modes, `puck.verify.json` + `./puck-verify up/status/logs/test/report/down`, host-process or Docker Compose isolation, Playwright browser checks and an evidence-bound `verification/report.json` gate.
- **Deliverable contracts** — Builder stages can require `git_branch`; the engine verifies the real branch, commits ahead of base, changed files, code/doc split and whether the remote is pushed.
- **Multi-format artifact previews** — shared by the artifact library, standalone reader (`#/preview/...`) and task detail: Markdown, JSON/YAML/TOML collapsible trees, images, draw.io, plus Word (`.docx`), Excel (`.xlsx`/`.xls`), PowerPoint (`.pptx`), PDF, HTML, CSV and TSV. Office/PDF parsers are lazy-loaded and binary payloads are fetched inline via `?raw=1`; the preview panel uses full width/height, task previews keep a single scroll surface and avoid polling re-renders, Word auto-fits the container, and `ResizeObserver` callbacks are scheduled with `requestAnimationFrame`.
- **Artifact library & cleanup** — two mutually exclusive tabs (regular-task artifacts / scheduled-task artifacts), with filters for task type (workflow), task status, artifact category, file kind, time range and keyword; single-file delete and conditional batch cleanup (dry-run preview of matches, estimated freed space and samples, then confirmation; failures listed). Scheduled artifacts are swept in the background using the per-workspace retention setting `scheduleArtifactRetentionDays` (default 30 days, `0` = never auto-delete); regular-task artifacts are only deleted manually. Deletion only touches regular files inside the task workspace.
- **Artifacts, traces & cost** — artifact library with preview/download, full run traces (thoughts, tools, commands, output; Skill steps in violet and MCP steps in green, filterable by step type), token usage, model pricing (including peak/off-peak CNY pricing) and recalculation.
- **Sessions & handoff** — Main / Task / per-role Agent sessions, context-threshold handoff and lineage.
- **Workspace lifecycle** — workspace isolation, task-code prefixes, logos, auto-archive, archived-workspace disk reclamation and a shared Git object cache.
- **Workbench navigation** — fixed sidebar top (brand / workspace switcher), independently scrolling menu and pinned footer (feedback / runtime status / user); stronger first-level group headings with icons, “新建任务” moved into the 任务 submenu; desktop (≥961px) can collapse to an 80px icon rail (workspace switcher keeps only the frameless standalone logo); mobile keeps a drawer; the settings group is named “空间设置”.
- **Platform & Runtime split** — run `puck-server` and `puck-runtime` as two services, or embed execution in one process with `PUCK_RUNTIME_URL=local`.

## Architecture

```mermaid
flowchart LR
  U[SolidJS Workbench] -->|/api + /api/events| P[puck-server<br/>Platform · axum · SQLite]
  P -->|NDJSON /v1/execute| R[puck-runtime<br/>Execution Plane]
  R --> E1[DSH ACP]
  R --> E2[opencode ACP]
  R --> E3[pi RPC]
  R --> E4[Codex CLI]
  P --> DB[(data/puck.sqlite)]
  R --> W[data/workspaces/&lt;TASK&gt;]
```

- **Platform (`server/`, `puck-server`)** — tasks, workflows, stage engine, projects/repos, MCP/Skills, sessions, artifacts, usage, feedback, SQLite and static workbench hosting.
- **Runtime (`puck-runtime`)** — starts the actual agent CLI processes, streams thoughts/tool calls/commands/output and token usage back as NDJSON. The Platform talks to it over HTTP so it can be deployed separately.
- **Data** — `data/puck.sqlite` (WAL), `data/workspaces/<TASK>/`, `data/logs/`, `data/group-logos/`; all ignored by Git.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for details.

## Quick start

### Prerequisites

- Rust stable (2021 edition; built with 1.100)
- Node.js 20+ and npm
- Git
- At least one coding-agent CLI installed and authenticated:
  - DSH ACP: `dsh --profile acp`
  - opencode ACP: `opencode acp`
  - pi RPC: `pi --mode rpc`
  - Codex CLI: `codex exec --json`
- Optional: Python 3.9+ (for `scripts/verify_selftest.py`) and Docker (Compose-based E2E).

> Opening the workbench and managing settings does not require an installed CLI; executing tasks does.

### Run it

```bash
git clone https://github.com/lim94tech/puck.git
cd puck
cp .env.example .env          # adjust as needed; binds to 127.0.0.1:8000 by default
bash scripts/start.sh         # builds missing web assets / Rust binaries, then starts runtime + platform
```

Open <http://127.0.0.1:8000>; health check at <http://127.0.0.1:8000/api/health>.

Manual build / start:

```bash
cd web && npm ci && npm run build && cd ..
cd server && cargo build --release && cd ..
bash scripts/start.sh
bash scripts/restart.sh
bash scripts/stop.sh
```

> **Security note:** Puck ships **without built-in authentication** and is intended for local or trusted-network use. It binds to `127.0.0.1` by default. If you expose it, put it behind an authenticated reverse proxy and read [SECURITY.md](SECURITY.md).

### Smoke test

```bash
# service already running; read-only checks
PUCK_BASE=http://127.0.0.1:8000 node scripts/smoke.mjs
```

## Configuration

See [.env.example](.env.example) for the minimal setup (`PORT`, `PUCK_OWNER_NAME`, `PUCK_RUNTIME_URL`, `DSH_BIN`, …) and [docs/CONFIGURATION.md](docs/CONFIGURATION.md) for every environment variable, executor authentication, MCP/Skills and built-in MCP installation.

- Runtime data lives in `data/`; override with `PUCK_DATA_DIR`, `PUCK_WORKSPACE_ROOT`, `PUCK_WEB_DIST`.
- The default workspace is `default` with task prefix `PUCK` (`PUCK-1`, `PUCK-2`, …). Edit it or add workspaces in the workbench.
- Model prices are maintained in the workbench; executor-level defaults are seeded, and DeepSeek models support peak/off-peak pricing with a holiday calendar.
- Scheduled-artifact retention is configured in “空间设置 → 工作空间” (default 30 days, `0` = never auto-delete, range 0–3650). The background cleanup interval is `PUCK_ARTIFACT_RETENTION_INTERVAL_MS` (default 1 hour; first sweep roughly 15s after startup). Regular-task artifacts are manual-cleanup only. See [docs/CONFIGURATION.md](docs/CONFIGURATION.md).

## Built-in workflows

| Workflow | Stages | Best for |
| --- | --- | --- |
| `standard` | Builder → Reviewer → Tester | General delivery |
| `dev` | Requirement alignment → confirm (you) → plan → plan review → optional plan confirm → implement → code review → Tester | Features, fixes, refactors |
| `review` | Reviewer only (read-only review/inspection) | CR, code review, ops inspection |
| `doc` | Builder → Reviewer | Docs/plans/reports, or real ops actions with read-back evidence |
| `answer` | Builder | Quick Q&A, explanations, lightweight research |
| `diagnose` | Builder investigation → Reviewer verification → fix? (you) → optional fix branch | Incident / root-cause analysis |

`auto` classification is semantic-first (Main Agent): a failed semantic classification is retried once before falling back to the project default workflow and then keyword rules. Investigation fallback phrases cover “什么情况 / 怎么回事 / 排查问题” etc. (bare “排查” stays excluded). Each role has its own instructions, executor, model and reasoning effort. See [docs/WORKFLOWS.md](docs/WORKFLOWS.md).

## Executors

| ID | CLI | Notes |
| --- | --- | --- |
| `dsh-acp` | `dsh --profile acp` | DeepSeek Harness ACP; native platform MCP & Skills injection |
| `opencode-acp` | `opencode acp` | opencode ACP; MCP + Skills index via `OPENCODE_CONFIG_CONTENT` |
| `pi-rpc` | `pi --mode rpc` | pi RPC; isolated `--agent-dir` + `mcp.json`, `--skill` |
| `codex-cli` | `codex exec --json` | Codex CLI; per-run `CODEX_HOME` profile, MCP `mcp_servers`, workspace `.agents/skills` |

Each CLI manages its own authentication; Puck does not store credentials. See [docs/EXECUTORS.md](docs/EXECUTORS.md).

## End-to-end verification

Testers can verify real browser/API/CLI behavior rather than reading source only:

```bash
./puck-verify scan
./puck-verify up
./puck-verify test
./puck-verify report
./puck-verify down
```

`verification/report.json` binds acceptance criteria, checks and fresh evidence to the current `puck-verify test` run; the platform recomputes the gate and shows it in the task's Verify tab. `local` (host processes or Docker Compose) and `deploy` (human deploy + remote E2E) modes are supported. See [docs/VERIFICATION.md](docs/VERIFICATION.md).

## Repository layout

```text
puck/
├── server/                  # Rust: puck-server (Platform) + puck-runtime (Execution Plane)
├── web/                     # SolidJS + Vite workbench (builds to web/dist)
├── scripts/                 # start / stop / restart / smoke / verify_selftest / built-in MCP installer
├── docs/                    # architecture, configuration, workflows, executors, verification, development, API
├── .env.example
├── CONTRIBUTING.md
├── SECURITY.md
└── LICENSE
```

## Documentation

- [docs/README.md](docs/README.md) — documentation index
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — architecture, data model and module responsibilities
- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — environment variables, executor auth, MCP/Skills, built-in MCP
- [docs/WORKFLOWS.md](docs/WORKFLOWS.md) — workflows, stage engine, human gates, deliverable contracts
- [docs/SCHEDULED_TASKS.md](docs/SCHEDULED_TASKS.md) — scheduled tasks: rules, presets, execution records, API and limits (Chinese)
- [docs/EXECUTORS.md](docs/EXECUTORS.md) — the four CLI executors and capability differences
- [docs/VERIFICATION.md](docs/VERIFICATION.md) — E2E verification and the report gate
- [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) — local development, tests, debugging, upstream sync and release checklist
- [docs/API.md](docs/API.md) — HTTP API overview
- [web/README.md](web/README.md) — frontend guide
- [CONTRIBUTING.md](CONTRIBUTING.md) / [SECURITY.md](SECURITY.md) / [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)

## Sync & releases

This repository is the public GitHub release repository for Puck ([lim94tech/puck](https://github.com/lim94tech/puck), `main` branch).

- Every change in the upstream Puck repository (internal, full-featured edition) must be ported to this repository and pushed to GitHub `main` in the same work session, except for pure internal-only integrations. A change that only lands upstream and is not synced here is considered incomplete.
- Syncs must be adapted for open source: remove internal-only integrations, internal links/data and internal reports, keep generic behavior, UI and tests, then run backend/frontend tests and builds and pass GitHub Actions CI.
- The directory mapping, adaptation rules, verification commands and push/CI checklist live in the “Upstream sync / release flow” section of [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). External contributors can open a PR against this repository directly; see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE) © 2026 Puck contributors
