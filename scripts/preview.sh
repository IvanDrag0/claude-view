#!/usr/bin/env bash
# Builds and runs the release server for `bun preview`, with the shared service settings.
# Example: node tools/bash.mts scripts/preview.sh
set -euo pipefail

cd "$(dirname "$0")/.."

unset CLAUDECODE CLAUDE_CODE_SSE_PORT CLAUDE_CODE_ENTRYPOINT
export RUST_LOG=warn,claude_view_server=info,claude_view_core=info
export SUPABASE_URL="${SUPABASE_URL:-https://iebjyftoadahqptmfcio.supabase.co}"
export SHARE_WORKER_URL=https://api-share.claudeview.ai
export SHARE_VIEWER_URL=https://share.claudeview.ai
exec scripts/cq run -p claude-view-server --release
