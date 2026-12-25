#!/usr/bin/env bash
# Clean up the current worktree. Use --all for global cleanup or
# --ports-only to explicitly clear the configured dev ports.
# On Windows it only ever stops this checkout's dev server, sidecar and web
# server, found by the port they hold, whatever the option.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
QUIET=0
PORTS_ONLY=0
ALL=0
for arg in "$@"; do
  case "$arg" in
    --quiet) QUIET=1 ;;
    --ports-only) PORTS_ONLY=1 ;;
    --all) ALL=1 ;;
    *) echo "Unknown cleanup option: $arg" >&2; exit 2 ;;
  esac
done

log() {
  if [ "$QUIET" -eq 0 ]; then
    echo "$@"
  fi
}

WINDOWS=0
case "$(uname -s)" in MINGW* | MSYS*) WINDOWS=1 ;; esac

# Prints the PID that stops the dev process $1, or nothing when it is none of this checkout's.
# The path of the program or script it runs names the checkout. A release claude-view.exe is not
# a dev process: it is the user's own app.
windows_dev_process() {
  local path pid
  # shellcheck disable=SC2016
  { read -r path && read -r pid; } < <(OWNER="$1" powershell.exe -NoProfile -Command '
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    $owner = Get-CimInstance Win32_Process -Filter "ProcessId=$env:OWNER"
    $script = "[\\/]vite\.js|[\\/]sidecar[\\/]src[\\/]index\.ts"
    if ($owner.ExecutablePath -match "\\debug\\claude-view\.exe$") { $owner.ExecutablePath }
    elseif ($owner.CommandLine -match "`"([^`"]+(?:$script))`"|(\S+(?:$script))(?:\s|$)") { "$($Matches[1])$($Matches[2])" }
    else { exit }

    # The watcher of the sidecar would start it again.
    $parent = Get-CimInstance Win32_Process -Filter "ProcessId=$($owner.ParentProcessId)"
    if ($parent.CommandLine -match "--watch .*[\\/]sidecar[\\/]src[\\/]index\.ts") { $parent.ProcessId } else { $owner.ProcessId }
  ' | tr -d '\r') || return 0
  path="$(cygpath -u "$path")"
  if [ "$(git -C "${path%/*}" rev-parse --show-toplevel 2>/dev/null)" = "$(git -C "$ROOT" rev-parse --show-toplevel)" ]; then
    echo "$pid"
  elif [ "${path##*/}" = claude-view.exe ]; then
    echo "  • left PID $pid running: $path is not in this checkout" >&2
  fi
}

belongs_to_worktree() {
  local cwd owner
  if [ "$WINDOWS" -eq 1 ]; then
    [ -n "$(windows_dev_process "$1" 2>/dev/null)" ]
    return
  fi
  cwd="$(lsof -a -p "$1" -d cwd -Fn 2>/dev/null | sed -n 's/^n//p' || true)"
  case "$cwd" in
    "$ROOT"|"$ROOT/"*) ;;
    *) return 1 ;;
  esac
  # A linked worktree can itself live under ROOT (for example .worktrees/*).
  owner="$(git -C "$cwd" rev-parse --show-toplevel 2>/dev/null)" || return 1
  [ "$owner" = "$ROOT" ]
}

port_holders() {
  if [ "$WINDOWS" -eq 1 ]; then
    # A listener's remote port is 0. The state column is translated, so it is not read.
    netstat -ano | tr -d '\r' |
      awk -v port=":$1\$" '$1 == "TCP" && $2 ~ port && $3 ~ /:0$/ { print $5 }' | sort -u
    return
  fi
  lsof -nP -ti "tcp:$1" -sTCP:LISTEN 2>/dev/null || true
}

kill_owned() {
  local pid="$1"
  if [ "$WINDOWS" -eq 1 ]; then
    pid="$(windows_dev_process "$pid")"
    if [ -n "$pid" ] && taskkill //T //F //PID "$pid" >/dev/null; then
      log "  • stopped PID $pid ($2)"
      killed_any=1
    fi
    return
  fi
  if [ "$pid" = "$$" ] || [ "$pid" = "$PPID" ]; then return; fi
  if [ "$ALL" -eq 0 ] && [ "$PORTS_ONLY" -eq 0 ] && ! belongs_to_worktree "$pid"; then
    return
  fi
  if kill -KILL "$pid" 2>/dev/null; then
    log "  • stopped PID $pid ($2)"
    killed_any=1
  fi
}

PORTS=("${CLAUDE_VIEW_PORT:-47892}" "${VITE_PORT:-5173}" "${SIDECAR_PORT:-3001}" 6006)
PATTERNS=(
  'sidecar/(src/index.ts|dist/index.js)'
  'node .*--import tsx.*src/index.ts'
  'claude-view-server'
  '/(debug|release|claude-view-(dev|e2e-build)-[^/]+)/claude-view( |$)'
  'claude-view.*storybook dev'
  'claude-view.*esbuild.*--ping'
  'claude-view.*astro preview'
  'claude-view.*turbo.*preview'
)
killed_any=0

if [ "$PORTS_ONLY" -eq 0 ]; then
  for pattern in "${PATTERNS[@]}"; do
    for pid in $(pgrep -f "$pattern" 2>/dev/null || true); do
      kill_owned "$pid" 'dev process'
    done
  done
fi

for port in "${PORTS[@]}"; do
  for pid in $(port_holders "$port"); do
    kill_owned "$pid" "port :$port"
  done
done

if [ "$killed_any" -eq 0 ]; then
  log "  • nothing to clean up"
else
  sleep 0.2
fi

for port in "${PORTS[@]}"; do
  for pid in $(port_holders "$port"); do
    if [ "$ALL" -eq 1 ] || [ "$PORTS_ONLY" -eq 1 ] || belongs_to_worktree "$pid"; then
      echo "✗ port :$port still held by PID $pid after cleanup" >&2
      exit 1
    fi
  done
done
