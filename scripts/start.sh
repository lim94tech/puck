#!/usr/bin/env bash
# Start Puck: Platform (Rust axum) + Runtime (Rust execution plane).
# Usage: bash scripts/start.sh
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
mkdir -p data/logs

# 0) Build the web UI if missing, then the Rust binaries if missing.
if [ ! -f web/dist/index.html ]; then
  echo "· building web UI (npm ci && npm run build)…"
  (cd web && (npm ci --no-audit --no-fund 2>/dev/null || npm install --no-audit --no-fund) && npm run build) || { echo "web build failed"; exit 1; }
fi
if [ ! -x server/target/release/puck-server ] || [ ! -x server/target/release/puck-runtime ]; then
  echo "· building Rust platform + runtime (cargo build --release)…"
  (cd server && cargo build --release) || { echo "rust build failed"; exit 1; }
fi

# 1) Runtime (execution plane): owns agent CLI processes (DSH ACP / opencode ACP / pi RPC / Codex CLI).
#    Platform delegates runs to it via PUCK_RUNTIME_URL; runtime heartbeats to the platform.
if [ -f data/runtime.pid ] && kill -0 "$(cat data/runtime.pid)" 2>/dev/null; then
  echo "· puck-runtime (execution plane) already running (pid $(cat data/runtime.pid))"
else
  (PUCK_PLATFORM_URL="http://127.0.0.1:${PORT:-8000}" PUCK_RUNTIME_PORT="${PUCK_RUNTIME_PORT:-8011}" nohup "$ROOT/server/target/release/puck-runtime" > data/logs/runtime.log 2>&1 & echo $! > data/runtime.pid)
  sleep 1
  if ! kill -0 "$(cat data/runtime.pid)" 2>/dev/null; then echo "puck-runtime failed to start"; tail -20 data/logs/runtime.log; exit 1; fi
  echo "· puck-runtime started (pid $(cat data/runtime.pid))"
fi

# 2) Platform / control plane (Rust): API, DB, routing, pipeline, workbench.
if [ -f data/server.pid ] && kill -0 "$(cat data/server.pid)" 2>/dev/null; then
  echo "· puck-server (platform) already running (pid $(cat data/server.pid))"
else
  (PUCK_RUNTIME_URL="${PUCK_RUNTIME_URL:-http://127.0.0.1:8011}" nohup "$ROOT/server/target/release/puck-server" > data/logs/server.out 2>&1 & echo $! > data/server.pid)
  sleep 2
  if ! kill -0 "$(cat data/server.pid)" 2>/dev/null; then echo "puck-server failed to start"; tail -20 data/logs/server.out; exit 1; fi
  echo "· puck-server (platform) started (pid $(cat data/server.pid))"
fi

sleep 1
echo "UI:      http://127.0.0.1:${PORT:-8000}"
echo "Health:  http://127.0.0.1:${PORT:-8000}/api/health"
echo "Runtime: http://127.0.0.1:${PUCK_RUNTIME_PORT:-8011}/healthz  (execution plane; platform=${PUCK_RUNTIME_URL:-http://127.0.0.1:8011})"
