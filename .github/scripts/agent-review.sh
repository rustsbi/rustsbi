#!/usr/bin/env bash
# Run the rustsbi-code-review skill on a checked-out pull request head and post
# the result back to the pull request. Driven by the "CI / Agent / Review"
# workflow; the deterministic checks and the review passes come from the skill,
# this script only wires them to GitHub.
#
# Usage: agent-review.sh <pull-request-number> <mode> <model> [<thinking>]
#
# Environment:
#   GH_TOKEN, GITHUB_REPOSITORY   GitHub access; the token needs pull-requests: write
#   DEEPSEEK_API_KEY              model credential for pi
#   MODEL_BASE_URL             optional; routes pi's deepseek provider through
#                                 another endpoint
#   RCR_PI_BIN                    optional path to the pi binary
#   RCR_CLI                       optional path to a built rustsbi-review-cli
#   PI_VERSION                    optional, printed for the record
set -euo pipefail

pr=$1
mode=$2
model=$3
thinking=${4:-}

# The posting script comes from the workflow's own checkout, which may be newer
# than the pull request head checked out here.
root="${AGENT_WORKFLOW_ROOT:-$(git rev-parse --show-toplevel)}"
skill="$(git rev-parse --show-toplevel)/.agents/skills/rustsbi-code-review"
# The nested checkout of the workflow's scripts must not count as a dirty tree.
echo "agent-workflow/" >> "$(git rev-parse --show-toplevel)/.git/info/exclude"
out="$RUNNER_TEMP/agent-review"
rm -rf "$out"
mkdir -p "$out"

[ -n "${DEEPSEEK_API_KEY:-}" ] || { echo "::error::DEEPSEEK_API_KEY is not set"; exit 1; }
case "$mode" in combined|persona) ;; *) echo "::error::unknown mode: $mode"; exit 1 ;; esac
[[ "$model" =~ ^[A-Za-z0-9][A-Za-z0-9._/-]*$ ]] || { echo "::error::unexpected model name"; exit 1; }
export RCR_MODEL="deepseek/$model"
[ -n "$thinking" ] && export RCR_THINKING="$thinking"

# Route pi's deepseek provider through MODEL_BASE_URL when it is set.
. "$root/.github/scripts/pi-endpoint.sh"
pi_configure_endpoint || exit 1
AGENT_CLI="$(bash "$root/.github/scripts/build-agent-ci.sh" --path)"
export GH_TOKEN
export RCR_PI_BIN="${RCR_PI_BIN:-pi}"

# Resolve the CLI the same way the skill does: a caller-provided binary wins,
# otherwise build the release binary inside the skill checkout.
if [ -z "${RCR_CLI:-}" ]; then
  RCR_CLI="$skill/scripts/rustsbi-review-cli/target/release/rustsbi-review-cli"
  if [ ! -x "$RCR_CLI" ]; then
    cargo build --release --locked \
      --manifest-path "$skill/scripts/rustsbi-review-cli/Cargo.toml"
  fi
fi
echo "pi: $("$RCR_PI_BIN" --version 2>&1 | head -1); model: deepseek/$model; mode: $mode; thinking: ${thinking:-default}"

# 1. Target metadata. The workflow checked out refs/pull/N/head; the base is
#    the pull request's target branch, fetched here so the merge-base resolves.
gh pr view "$pr" --json number,title,url,baseRefName,headRefName,headRefOid,author \
  > "$out/pr.json"
base_ref="$(jq -r .baseRefName "$out/pr.json")"
head_oid="$(jq -r .headRefOid "$out/pr.json")"
git fetch --no-tags origin "+refs/heads/$base_ref:refs/remotes/origin/$base_ref"
[ "$(git rev-parse HEAD)" = "$head_oid" ] \
  || { echo "::error::checkout HEAD $(git rev-parse HEAD) is not the pull request head $head_oid"; exit 1; }
# The CLI derives its sidecars from the output path: review.md.checks.json,
# review.md.checks.md, review.md.input.md.
raw="diff origin/$base_ref $out/review.md"

# 2. Deterministic gate: convention, build, lint and test on the affected
#    packages. Exit 0 permits review, 1 blocks it, 2 means the checks did not
#    complete. The reports are posted either way.
set +e
"$RCR_CLI" checks "$raw" "$out/review.md"
checks_rc=$?
set -e
echo "checks: exit $checks_rc"
if [ "$checks_rc" -eq 1 ] || [ "$checks_rc" -eq 2 ]; then
  "$AGENT_CLI" blocked \
    --pr "$out/pr.json" --checks "$out/review.md.checks.json" --report "$out/review.md.checks.md" \
    --out "$out/post.json"
  exit "$checks_rc"
fi

# 3. Review input, one combined pass (or one pass per persona), assembled file.
"$RCR_CLI" resolve-target --meta "$raw" > "$out/review.meta"
"$RCR_CLI" resolve-target "$raw" "$out/review.md"
fanout_args=(run-fanout "$out/review.md.input.md" "$out/review.comments.json"
  --checks "$out/review.md.checks.json" --agent pi)
if [ "$mode" = "persona" ]; then
  fanout_args+=(--mode persona)
fi

# Bound the whole model phase so the workflow can still upload diagnostics.
model_timeout=15m
echo "Starting model review (timeout: $model_timeout)"
if timeout --kill-after=10s "$model_timeout" "$RCR_CLI" "${fanout_args[@]}"; then
  :
else
  status=$?
  case "$status" in
    124) echo "::error::Model review timed out after $model_timeout" >&2 ;;
    137) echo "::error::Model review was killed (timeout: $model_timeout)" >&2 ;;
  esac
  exit "$status"
fi
"$RCR_CLI" assemble "$out/review.meta" "$out/review.comments.json" "$out/review.md"
"$RCR_CLI" usage "$out/review.comments.json.usage.json" | tee "$out/usage.txt"

# 4. Post: a summary comment that is edited in place on every run, plus one
#    review carrying the comments that anchor to changed lines.
"$AGENT_CLI" review \
  --pr "$out/pr.json" --meta "$out/review.meta" --comments "$out/review.comments.json" \
  --report "$out/review.md" --checks "$out/review.md.checks.json" \
  --model "$model" --mode "$mode" --out "$out/post.json"
jq -r '.summary_comment_url, .review_url // empty' "$out/post.json"
