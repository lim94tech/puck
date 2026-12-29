#!/usr/bin/env bash
cd "$(dirname "$0")/.."
bash scripts/stop.sh || true
sleep 1
bash scripts/start.sh
