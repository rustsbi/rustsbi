#!/usr/bin/env bash
# SPDX-License-Identifier: MulanPSL-2.0
# Build the workflow helper outside the source checkout and export its path.
set -euo pipefail

if [ -n "${AGENT_CLI:-}" ]; then
  if [ "${1:-}" = --path ]; then
    printf '%s\n' "$AGENT_CLI"
  fi
  exit 0
fi

scripts="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
target="$RUNNER_TEMP/agent-ci-bin"
bin="$target/release/rustsbi-agent-ci"
if [ ! -x "$bin" ]; then
  (cd "$scripts/agent-ci" && cargo build --release --locked --target-dir "$target") >&2
fi
if [ "${1:-}" = --path ]; then
  printf '%s\n' "$bin"
else
  printf 'AGENT_CLI=%s\n' "$bin" >> "$GITHUB_ENV"
fi
