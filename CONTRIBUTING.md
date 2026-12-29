# Contributing to Puck

Thanks for considering a contribution! Bug reports, docs, UI polish and focused PRs are all welcome.

## Before you start

- Search [existing issues](https://github.com/lim94tech/puck/issues) and pull requests first.
- For significant behavior/API/UI changes, open an issue to align on scope before writing a large patch.
- Security issues: **do not open a public issue**. Follow [SECURITY.md](SECURITY.md).

## Development setup

```bash
git clone https://github.com/lim94tech/puck.git
cd puck
cp .env.example .env
cd web && npm ci && npm run build && cd ..
cd server && cargo build && cd ..
bash scripts/start.sh   # or run the server manually
```

For frontend HMR:

```bash
# terminal 1: backend (after building the frontend at least once)
bash scripts/start.sh

# terminal 2:
cd web && npm run dev   # http://127.0.0.1:4318, proxies /api to :8000
```

See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) for architecture-oriented development notes.

## Upstream sync to GitHub (maintainers)

Puck has an internal, full-featured upstream repository and this public GitHub repository. **Every upstream change must be synced here and pushed to GitHub `main` in the same work session**, except for pure internal-only integrations (for example the internal chat platform or internal ticket/release-audit integrations) that cannot be published. A commit that only lands upstream and is not synced here is considered incomplete.

When syncing an upstream change:

1. **Port the generic part** into this repository's layout (`server/`, `web/`, `scripts/`, `docs/`). The usual mapping is upstream `product/server-rs/src/*` → `server/src/*` and `product/web-solid/*` → `web/*`; never copy internal reports or screenshots.
2. **Adapt for open source**: remove internal-only integrations, internal links, internal URLs/data, internal reports and internal task/report IDs; keep generic behavior, UI and tests; replace internal fixtures with synthetic examples; keep the default workspace as `default`.
3. **Update the docs** (`README.md`, `README.en.md`, `CHANGELOG.md`, `docs/**`) to match behavior, and call out schema/API/config changes.
4. **Run the full checks** listed below locally and make sure GitHub Actions CI passes.
5. **Commit and push** to `origin main` with a clear `sync:` message, then confirm local `main` matches `origin/main` and that the latest CI run is green.

The detailed mapping, adaptation rules, verification commands and checklist are in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) under “上游同步 / 发布流程”. External contributors do not need to perform this step — open a PR against this repository and maintainers will handle the upstream sync.

## Checks to run before a PR

```bash
# Backend
cd server
cargo test
cargo check

# Frontend
cd ../web
npm test
npm run build

# Optional: when changing E2E verification, run the isolated selftest
cd .. && python3 scripts/verify_selftest.py
```

If a change touches the built-in workflow/runtime seed data, existing unit tests usually point to the right expectations. Please add or update tests with the fix.

For maintainer syncs, also run the repository-hygiene check described in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md): no internal hostnames, internal URLs, employee data, internal task IDs, internal reports or credentials may appear in this repository.

## Code style

- Rust: follow `cargo fmt` / standard rustfmt and clippy-friendly idioms; keep modules focused.
- Frontend: SolidJS function components + signals; keep API calls in `src/lib/api.js` or page-local `useApi`; preserve the existing CSS token system (no new raw palette/radius unless necessary).
- UI copy is Chinese; docs are primarily Chinese with an English README. Keep new user-visible strings consistent with the existing tone.
- Avoid adding dependencies unless clearly necessary. No company-internal URLs, names, IDs, credentials or screenshots.

## Commit / PR guidelines

- Keep commits focused; explain **what** and **why** in the PR description.
- Link the issue when applicable and mention tests you ran.
- Breaking changes to API/DB/config: call them out explicitly and add a migration or a note in `CHANGELOG.md`.
- Screenshots are welcome for UI changes (use synthetic data only).
- Maintainers: every upstream change must be synced to this repository and pushed to GitHub `main` (see “Upstream sync to GitHub” above); include the open-source commit and CI result in the delivery note.

## License

By contributing, you agree that your contributions are licensed under the MIT License (see [LICENSE](LICENSE)) and that you have the right to submit them.
