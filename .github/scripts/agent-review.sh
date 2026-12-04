#!/usr/bin/env bash
# Run the main branch's review tooling with the PR checkout as the working directory.
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
export RCR_SKILL_HOME="$root/.agents/skills/rustsbi-code-review"
export RCR_GUIDELINES_ROOT="$root/docs/src/guidelines"
out="$RUNNER_TEMP/agent-review"
checks="$out/review.md.checks.json"
mkdir -p "$out"

resolve_pr() {
  gh pr view "$1" --repo "$GITHUB_REPOSITORY" --json number,title,url,baseRefName,headRefOid > "$out/pr.json"
  local base_ref
  base_ref=$(jq -er .baseRefName "$out/pr.json")
  head_oid=$(jq -er .headRefOid "$out/pr.json")
  if [ "$(git rev-parse HEAD)" != "$head_oid" ]; then
    echo "::error::The checked-out commit is no longer the pull request head"
    exit 1
  fi
  # The PR can target a branch other than main, where the review policy lives.
  git fetch --no-tags origin "+refs/heads/$base_ref:refs/remotes/origin/$base_ref"
  base_oid=$(git merge-base "refs/remotes/origin/$base_ref" HEAD)
}

case "$1" in
  prepare)
    resolve_pr "$2"
    printf '%s %s\n' "$head_oid" "$base_oid" > "$out/target"
    exit 0
    ;;
  checks)
    read -r head_oid base_oid < "$out/target"
    status=0
    "$RCR_CLI" checks "diff $base_oid $out/review.md" "$out/review.md" || status=$?
    printf '%s\n' "$status" > "$out/checks-exit"
    exit "$status"
    ;;
  review)
    pr=$2
    mode=$3
    model=$4
    thinking=${5:-}
    ;;
  *) exit 2 ;;
esac

resolve_pr "$pr"
if [ "$(< "$out/target")" != "$head_oid $base_oid" ]; then
  echo "::error::The pull request changed after the checks ran"
  exit 1
fi

post() {
  # Model review can take several minutes. Check the head once more before writing.
  local current_head
  current_head=$(gh pr view "$pr" --repo "$GITHUB_REPOSITORY" --json headRefOid --jq .headRefOid)
  if [ "$current_head" != "$head_oid" ]; then
    echo "::error::The pull request head changed before publication"
    return 1
  fi
  "$AGENT_CLI" "$@" --pr "$out/pr.json" --checks "$checks" --out "$out/post.json"
  jq -r '.summary_comment_url' "$out/post.json"
}

checks_rc=2
if [ -f "$out/checks-exit" ]; then
  checks_rc=$(< "$out/checks-exit")
fi
if [ "$checks_rc" != 0 ] || ! jq -e '.schema == 1 and .review_allowed == true' "$checks" > /dev/null; then
  post blocked --report "$out/review.md.checks.md"
  exit 0 # The checks job already reports gate failures.
fi

prepare_model() {
  if [ -z "${DEEPSEEK_API_KEY:-}" ]; then
    echo "::error::DEEPSEEK_API_KEY is not set"
    return 1
  fi
  case "$mode" in combined|persona) ;; *) echo "::error::unknown review mode"; return 1 ;; esac
  [[ "$model" =~ ^[A-Za-z0-9][A-Za-z0-9._/-]*$ ]] || { echo "::error::unexpected model name"; return 1; }
  export RCR_MODEL="deepseek/$model"
  if [ -n "$thinking" ]; then
    export RCR_THINKING="$thinking"
  fi
  . "$root/.github/scripts/pi-endpoint.sh"
  pi_configure_endpoint
}

raw="diff $base_oid $out/review.md"
"$RCR_CLI" resolve-target --meta "$raw" > "$out/review.meta"
"$RCR_CLI" resolve-target "$raw" "$out/review.md"
fanout_args=(run-fanout "$out/review.md.input.md" "$out/review.md.review.md" --checks "$checks" --agent pi)
if [ "$mode" = "persona" ]; then
  fanout_args+=(--mode persona)
fi

# Keep the check verdict visible even if the model cannot produce a review.
model_rc=0
if prepare_model && env -u GH_TOKEN timeout --kill-after=10s 15m "$RCR_CLI" "${fanout_args[@]}"; then
  "$RCR_CLI" assemble "$out/review.meta" "$out/review.md.review.md" "$out/review.md"
  if ! "$RCR_CLI" usage "$out/review.md.review.md.usage.json" | tee "$out/usage.txt"; then
    echo "::warning::Model usage report is unavailable"
  fi
else
  model_rc=$?
  echo "::error::Model review did not complete (exit $model_rc)"
fi
post review --meta "$out/review.meta" --report "$out/review.md" --mode "$mode"
exit "$model_rc"
