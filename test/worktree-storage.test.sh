#!/usr/bin/env bash
# test/worktree-storage.test.sh - --remove-orphaned deletes an orphaned folder and keeps an active
# worktree. Runs in a temporary repository.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# Not mktemp's own form: on macOS it is a link, and Git prints the folder behind it.
WORK="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT

git init -q "$WORK"
git -C "$WORK" -c user.name=test -c user.email=test@example.com commit -q --allow-empty -m init
git -C "$WORK" worktree add -q "$WORK/.worktrees/active"
mkdir -p "$WORK/scripts" "$WORK/.worktrees/orphan"
cp "$ROOT/scripts/worktree-storage.sh" "$WORK/scripts/"

bash "$WORK/scripts/worktree-storage.sh" --remove-orphaned
[ -d "$WORK/.worktrees/active" ] || { echo "FAIL: deleted an active worktree"; exit 1; }
[ ! -e "$WORK/.worktrees/orphan" ] || { echo "FAIL: kept the orphaned folder"; exit 1; }
echo "PASS"
