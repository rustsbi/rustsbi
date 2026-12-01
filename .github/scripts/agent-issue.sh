#!/usr/bin/env bash
# Turn a failed workflow run into an issue with a proposed fix.
#
# Usage: agent-issue.sh <run-id>
# Environment: GH_TOKEN (issues: write), DEEPSEEK_API_KEY, PI_MODEL,
#   PI_THINKING, RCR_PI_BIN; GITHUB_REPOSITORY.
set -euo pipefail

run_id=$1
out="$RUNNER_TEMP/agent-issue"
rm -rf "$out"
mkdir -p "$out"
# Scripts and prompts live in the workflow's own checkout, which may be newer
# than the tree the failed run used (the one checked out here for the model).
root="${AGENT_WORKFLOW_ROOT:-$(git rev-parse --show-toplevel)}"

[ -n "${DEEPSEEK_API_KEY:-}" ] || { echo "::error::DEEPSEEK_API_KEY is not set"; exit 1; }
gh run view "$run_id" --json databaseId,workflowName,headSha,headBranch,conclusion,url,jobs \
  > "$out/run.json"
conclusion="$(jq -r .conclusion "$out/run.json")"
if [ "$conclusion" != "failure" ]; then
  echo "::notice::run $run_id concluded $conclusion; nothing to triage"
  exit 0
fi
head_sha="$(jq -r .headSha "$out/run.json")"
if [ "$(git rev-parse HEAD)" != "$head_sha" ]; then
  git fetch --no-tags origin "$head_sha"
  git checkout -q "$head_sha"
fi
jq '{workflow_name: .workflowName, head_sha: .headSha, head_branch: .headBranch, url,
     jobs: [.jobs[] | select(.conclusion == "failure") | .name]}' "$out/run.json" > "$out/run.short.json"
jq -e '.jobs | length > 0' "$out/run.short.json" > /dev/null \
  || { echo "::error::run $run_id failed but has no failed job to analyze"; exit 1; }

# The failed steps' logs; the tail is what the model sees.
gh run view "$run_id" --log-failed > "$out/failed.log" 2>/dev/null || true
[ -s "$out/failed.log" ] || echo "(no failed-step log was returned for this run)" > "$out/failed.log"
tail -n 600 "$out/failed.log" | cut -c1-2000 > "$out/failed.tail.log"
gh label list --limit 200 --json name --jq '.[].name' | paste -sd, - > "$out/labels.txt"

AGENT_CLI="$(bash "$root/.github/scripts/build-agent-ci.sh" --path)"
"$AGENT_CLI" issue-prompt \
  --template "$root/.github/agent/prompts/issue-triage.md" \
  --run "$out/run.short.json" --log "$out/failed.tail.log" \
  --labels "$out/labels.txt" --out "$out/prompt.md"

PI_EVENTS="$out/pi-events.jsonl" "$root/.github/scripts/pi-run.sh" "$out/prompt.md" > "$out/analysis.md"
"$AGENT_CLI" issue \
  --run "$out/run.short.json" --analysis "$out/analysis.md" --log "$out/failed.tail.log" \
  --labels "$out/labels.txt" --out "$out/post.json"
