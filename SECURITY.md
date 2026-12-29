# Security policy

## Supported versions

Security fixes are applied to the latest release on `main`. Please test against the current `main` before reporting.

## Reporting a vulnerability

Please **do not** disclose security issues in a public issue, discussion or PR.

Use GitHub's private vulnerability reporting:

1. Open the repository **Security** tab.
2. Choose **Report a vulnerability** (Private vulnerability reporting).
3. Describe reproduction steps, impact and affected versions.

If private reporting is unavailable, contact the maintainers privately via the contact options on the repository profile. We aim to acknowledge reports within a few days and coordinate a fix and disclosure timeline with you.

## Threat model and deployment guidance

Puck is a self-hosted agent orchestration tool that can start coding-agent CLIs and shell commands. Treat it as a **trusted operator tool**, not a multi-tenant public service.

- **No built-in authentication / authorization.** `puck-server` binds to `127.0.0.1` by default. If you set `PUCK_BIND_HOST=0.0.0.0`, place it behind an authenticated reverse proxy / network policy and restrict access to trusted users.
- **Agent execution is privileged.** Runtime runs the configured agent CLIs with your user's permissions. Agents can run commands and modify files in the task workspace. Use dedicated users/containers, least-privilege tokens, and isolated test data.
- **Prompt injection.** Repositories, issues, web pages and MCP tool output may contain instructions; an agent may follow them. Review MCP servers and skills before enabling them and use sandboxed environments for untrusted code.
- **MCP credentials.** MCP headers/env are stored in the local SQLite DB (secret values are masked in API responses). Protect `data/` and `.env` (e.g. `chmod 600`), and prefer environment-specific credentials.
- **E2E / deploy gates.** The deploy mode waits for a human to deploy. Do not point test tasks at production accounts or production data. `allowedHosts` is a safety aid, not a security boundary.
- **Shared workspaces.** Anyone who can reach the API can create tasks and read workspaces/artifacts. Do not expose the API to untrusted networks.
- **Secrets in logs.** Agent traces can include prompts/tool inputs. Review the data directory retention and log access before sharing traces or support bundles.
- **Artifact previews are untrusted content.** Previews render agent-produced files. HTML previews run in a `sandbox` iframe without `allow-same-origin`; Office/PDF viewers fetch raw bytes through `?raw=1` with inline MIME types (the same endpoint serves HTML/CSV/TSV/JSON inline for browser viewers). Do not embed raw artifact URLs into trusted pages or expose untrusted artifacts to other users, and review files before sharing them.
- **Artifact deletion scope.** Deleting or cleaning up artifacts removes the artifact record and the regular file inside the task workspace only; copies outside the workspace (downloads, shared links, external systems) are not revoked. Scheduled-task artifacts are auto-removed after the workspace retention period (`scheduleArtifactRetentionDays`, default 30 days; `0` disables auto-cleanup), while regular-task artifacts are deleted manually. Verify path handling if you change cleanup code.
- **Scheduled task prompts and external fetches.** Built-in templates (for example the AI news digest) ask the executor to fetch public sources under a prompt-level time box; this is not a security boundary. Run untrusted workloads in isolated environments and review custom prompts before enabling them.

## Repository hygiene

This repository contains no deployment secrets or company-internal configuration. Local `.env`, `data/` and `web/dist/`, `server/target/` are git-ignored. Before opening a PR, check that no tokens, private URLs, internal hostnames, employee names/IDs or real customer data are added in code, docs, tests, screenshots or fixtures.
