#!/usr/bin/env bash
# Format and re-stage the Rust files passed by Lefthook, skipping any missing from the working tree.
set -euo pipefail

files=()
for f in "$@"; do [ -f "$f" ] && files+=("$f"); done
[ ${#files[@]} -eq 0 ] && exit 0

rustfmt --edition 2024 --config skip_children=true "${files[@]}"
git add "${files[@]}"
