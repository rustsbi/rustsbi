#!/usr/bin/env bash
# Draft a patch for one issue: pi (DeepSeek) edits the checkout, then the
# change is verified, formatted and written to a commit message file. The
# publish step (agent-patch-push.sh) commits and pushes with a token that this
# script never sees, so the model cannot leak it.
#
# Usage: agent-patch.sh <issue-number>
# Environment: GH_TOKEN (issues: read), DEEPSEEK_API_KEY, PI_MODEL, PI_THINKING,
#   RCR_PI_BIN, RCR_CLI (optional; built when missing).
set -euo pipefail

issue=$1
out="$RUNNER_TEMP/agent-patch"
rm -rf "$out"
mkdir -p "$out"
root="$(git rev-parse --show-toplevel)"
scripts="$root/.github/scripts"
skill="$root/.agents/skills/rustsbi-code-review"

[ -n "${DEEPSEEK_API_KEY:-}" ] || { echo "::error::DEEPSEEK_API_KEY is not set"; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "::error::the checkout is not clean"; exit 1; }
gh issue view "$issue" --json number,title,body,url,author,labels > "$out/issue.json"

AGENT_CLI="$(bash "$scripts/build-agent-ci.sh" --path)"
"$AGENT_CLI" patch-prompt --issue "$out/issue.json" \
  --template "$root/.github/agent/prompts/patch-draft.md" --out "$out/prompt.md"

PI_EVENTS="$out/pi-events.jsonl" "$scripts/pi-run.sh" "$out/prompt.md" read,edit,write,bash,grep,find \
  > "$out/answer.md"

# A change must exist, and it must not carry the model credential.
if [ -z "$(git status --porcelain)" ]; then
  echo "::error::the model produced no change; its answer: $(head -c 2000 "$out/answer.md")"
  exit 1
fi
cargo fmt --all
# Changed paths, NUL-separated so spaces and renames survive: tracked changes
# against HEAD plus untracked files, keeping only files that still exist.
changed_paths() {
  { git diff --name-only -z HEAD; git ls-files --others --exclude-standard -z; } \
    | while IFS= read -r -d '' p; do [ -e "$p" ] && printf '%s\0' "$p"; done
}
mapfile -d '' paths_arr < <(changed_paths)
if (( ${#paths_arr[@]} > 0 )); then
  if grep -aFl -- "$DEEPSEEK_API_KEY" "${paths_arr[@]}" > /dev/null; then
    echo "::error::the change contains the model credential; refusing to continue"
    exit 1
  fi
fi

# The review skill accepts double-quoted file arguments.
printf -v paths '"%s" ' "${paths_arr[@]}"

if [ -z "${RCR_CLI:-}" ]; then
  RCR_CLI="$skill/scripts/rustsbi-review-cli/target/release/rustsbi-review-cli"
  [ -x "$RCR_CLI" ] || cargo build --release --locked \
    --manifest-path "$skill/scripts/rustsbi-review-cli/Cargo.toml"
fi
set +e
# The raw args carry the output path as their last token (as the skill does).
"$RCR_CLI" checks "files $paths\"$out/patch.md\"" "$out/patch.md"
checks_rc=$?
set -e
echo "checks: exit $checks_rc"

"$AGENT_CLI" patch-meta --issue "$out/issue.json" --answer "$out/answer.md" \
  --checks "$out/patch.md.checks.json" --out "$out/meta.json" --commit "$out/commit.txt"
