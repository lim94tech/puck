#!/usr/bin/env bash
# Install/refresh the platform built-in MCP servers (Playwright + draw.io) for the
# agent Node runtime. Puck seeds these into every workspace on server startup; the
# server picks the binaries up from PATH (or PUCK_PLAYWRIGHT_MCP_BIN /
# PUCK_DRAWIO_MCP_BIN) and enables them automatically.
set -euo pipefail

PLAYWRIGHT_MCP_VERSION="${PLAYWRIGHT_MCP_VERSION:-0.0.88}"
DRAWIO_MCP_VERSION="${DRAWIO_MCP_VERSION:-1.15.4}"

if [[ -z "${PUCK_AGENT_NODE_BIN_DIR:-}" ]]; then
  if command -v node >/dev/null 2>&1; then
    PUCK_AGENT_NODE_BIN_DIR="$(dirname "$(command -v node)")"
  else
    echo "node/npm not found; set PUCK_AGENT_NODE_BIN_DIR to the directory containing npm" >&2
    exit 1
  fi
fi

NPM="$PUCK_AGENT_NODE_BIN_DIR/npm"
if [[ ! -x "$NPM" ]]; then
  echo "npm not found at $NPM; set PUCK_AGENT_NODE_BIN_DIR to the agent Node bin directory" >&2
  exit 1
fi
export PATH="$PUCK_AGENT_NODE_BIN_DIR:$PATH"

echo "Installing @playwright/mcp@$PLAYWRIGHT_MCP_VERSION and @drawio/mcp@$DRAWIO_MCP_VERSION via $NPM"
"$NPM" install -g --no-audit --no-fund \
  "@playwright/mcp@${PLAYWRIGHT_MCP_VERSION}" "@drawio/mcp@${DRAWIO_MCP_VERSION}"

# @playwright/mcp ships its own pinned Playwright; install the matching Chromium
# (chrome-for-testing) so headless runs do not depend on a system Google Chrome.
# On slow/blocked official CDNs set e.g.
#   PLAYWRIGHT_DOWNLOAD_HOST=https://cdn.npmmirror.com/binaries/playwright
echo "Installing Chromium for Playwright MCP (chrome-for-testing)…"
"$PUCK_AGENT_NODE_BIN_DIR/playwright-mcp" install-browser chrome-for-testing

echo "Built-in MCP binaries:"
echo "  playwright-mcp $("$PUCK_AGENT_NODE_BIN_DIR/playwright-mcp" --version 2>/dev/null || echo unknown) -> $PUCK_AGENT_NODE_BIN_DIR/playwright-mcp"
echo "  drawio-mcp     $("$PUCK_AGENT_NODE_BIN_DIR/drawio-mcp" --version 2>/dev/null || echo unknown) -> $PUCK_AGENT_NODE_BIN_DIR/drawio-mcp"
echo "Restart puck-server (and puck-runtime) afterward so startup seeding refreshes the built-in MCP rows."
