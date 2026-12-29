#!/usr/bin/env bash
# Start Puck: Platform (Rust axum) + Runtime (Rust execution plane).
# Usage: bash scripts/start.sh
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"
# Load local configuration for both processes (shell-compatible KEY=VALUE; see .env.example).
if [ -f .env ]; then set -a; . ./.env; set +a; fi
export PATH="$HOME/.cargo/bin:$PATH"
DATA_DIR="${PUCK_DATA_DIR:-$ROOT/data}"
RUNTIME_URL="${PUCK_RUNTIME_URL:-http://127.0.0.1:8011}"
mkdir -p "$DATA_DIR/logs"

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
if [ "$RUNTIME_URL" = "local" ] || [ "$RUNTIME_URL" = "embedded" ]; then
  echo "· PUCK_RUNTIME_URL=$RUNTIME_URL → execution is embedded in puck-server; skipping puck-runtime"
else
  if [ -f "$DATA_DIR/runtime.pid" ] && kill -0 "$(cat "$DATA_DIR/runtime.pid")" 2>/dev/null; then
    echo "· puck-runtime (execution plane) already running (pid $(cat "$DATA_DIR/runtime.pid"))"
  else
    (PUCK_PLATFORM_URL="http://127.0.0.1:${PORT:-8000}" PUCK_RUNTIME_PORT="${PUCK_RUNTIME_PORT:-8011}" nohup "$ROOT/server/target/release/puck-runtime" > "$DATA_DIR/logs/runtime.log" 2>&1 & echo $! > "$DATA_DIR/runtime.pid")
    sleep 1
    if ! kill -0 "$(cat "$DATA_DIR/runtime.pid")" 2>/dev/null; then echo "puck-runtime failed to start"; tail -20 "$DATA_DIR/logs/runtime.log"; exit 1; fi
    echo "· puck-runtime started (pid $(cat "$DATA_DIR/runtime.pid"))"
  fi
fi

# 2) Platform / control plane (Rust): API, DB, routing, pipeline, workbench.
if [ -f "$DATA_DIR/server.pid" ] && kill -0 "$(cat "$DATA_DIR/server.pid")" 2>/dev/null; then
  echo "· puck-server (platform) already running (pid $(cat "$DATA_DIR/server.pid"))"
else
  (PUCK_RUNTIME_URL="$RUNTIME_URL" nohup "$ROOT/server/target/release/puck-server" > "$DATA_DIR/logs/server.out" 2>&1 & echo $! > "$DATA_DIR/server.pid")
  sleep 2
  if ! kill -0 "$(cat "$DATA_DIR/server.pid")" 2>/dev/null; then echo "puck-server failed to start"; tail -20 "$DATA_DIR/logs/server.out"; exit 1; fi
  echo "· puck-server (platform) started (pid $(cat "$DATA_DIR/server.pid"))"
fi

sleep 1
echo "UI:      http://127.0.0.1:${PORT:-8000}"
echo "Health:  http://127.0.0.1:${PORT:-8000}/api/health"
if [ "$RUNTIME_URL" = "local" ] || [ "$RUNTIME_URL" = "embedded" ]; then
  echo "Runtime: embedded in puck-server (PUCK_RUNTIME_URL=$RUNTIME_URL)"
else
  echo "Runtime: http://127.0.0.1:${PUCK_RUNTIME_PORT:-8011}/healthz  (execution plane; platform=${RUNTIME_URL})"
fi
