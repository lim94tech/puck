#!/usr/bin/env bash
# Stop local Puck platform + runtime.
cd "$(dirname "$0")/.."
for f in data/server.pid data/runtime.pid; do
  if [ -f "$f" ]; then kill "$(cat "$f")" 2>/dev/null || true; rm -f "$f"; fi
done
echo "stopped (puck-server platform + puck-runtime)"
