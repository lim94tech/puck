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

## License

By contributing, you agree that your contributions are licensed under the MIT License (see [LICENSE](LICENSE)) and that you have the right to submit them.
