# Changelog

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
