#!/usr/bin/env bash
# Stop local Puck platform + runtime.
cd "$(dirname "$0")/.."
if [ -f .env ]; then set -a; . ./.env; set +a; fi
DATA_DIR="${PUCK_DATA_DIR:-$(pwd)/data}"
for f in "$DATA_DIR/server.pid" "$DATA_DIR/runtime.pid"; do
  if [ -f "$f" ]; then kill "$(cat "$f")" 2>/dev/null || true; rm -f "$f"; fi
done
echo "stopped (puck-server platform + puck-runtime)"
