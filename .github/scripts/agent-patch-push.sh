#!/usr/bin/env bash
# Commit the drafted change and publish it as a draft pull request.
#
# Usage: agent-patch-push.sh <issue-number>
# Environment: GH_TOKEN (contents: write, pull-requests: write) for the
#   account that authors the commit; GITHUB_REPOSITORY.
set -euo pipefail

issue=$1
out="$RUNNER_TEMP/agent-patch"
branch="$(jq -r .branch "$out/meta.json")"
AGENT_CLI="$(bash "$(git rev-parse --show-toplevel)/.github/scripts/build-agent-ci.sh" --path)"
login="$(gh api user | jq -r .login)"
id="$(gh api user | jq -r .id)"
export GIT_AUTHOR_NAME="$login" GIT_AUTHOR_EMAIL="$id+$login@users.noreply.github.com"
export GIT_COMMITTER_NAME="$login" GIT_COMMITTER_EMAIL="$id+$login@users.noreply.github.com"

# The draft step edited a checkout of main; move the change onto the branch.
git checkout -q -B "$branch"
git add -A
printf '\nSigned-off-by: %s <%s>\n' "$login" "$GIT_AUTHOR_EMAIL" >> "$out/commit.txt"
git commit -q -F "$out/commit.txt"
git log -1 --format='committed %h %an <%ae>%n%B'
# The checkout kept no credentials; let git use GH_TOKEN for the push.
gh auth setup-git
git push --force-with-lease -u origin "$branch"

"$AGENT_CLI" patch \
  --issue "$out/issue.json" --meta "$out/meta.json" \
  --checks-report "$out/patch.md.checks.md" --out "$out/post.json"
