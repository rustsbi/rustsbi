# Agent automation

Two workflows run a coding agent ([pi](https://pi.dev), a DeepSeek model)
inside GitHub Actions and write the result back to GitHub. They reuse the
repository's own tooling: the deterministic checks and review passes come from
the `rustsbi-code-review` skill under `.agents/skills`, the
rules from `docs/src/guidelines`, and every workflow can be run by hand from
the Actions tab.

| Workflow | Trigger | Writes | Needs |
|---|---|---|---|
| CI / Agent / Review | Actions tab (pull request number), or a comment `@<bot> review` on a pull request | one summary comment and one review with inline comments | `DEEPSEEK_API_KEY`, optional `AGENT_BOT_TOKEN` |
| CI / Agent / Issue | a failed run of CI / Library or CI / Firmware on `main`, or the Actions tab (run id) | one issue per workflow and failed-job set, a comment when it fails again | `DEEPSEEK_API_KEY`, optional `AGENT_ISSUE_TOKEN` |

## Review

The workflow checks out the pull request head (the commits the author pushed,
not the merge commit), fetches the base branch, and runs the skill pipeline:
`checks` (convention, build, lint and test on the affected packages), then
`run-fanout --agent pi` with `RCR_MODEL=deepseek/<model>`, `assemble`, and
finally `rustsbi-agent-ci review`.

- The pass runs pi in print mode with only read tools, no skills, extensions or
  context files, so the reviewed code is data and nothing in the checkout can
  redirect it.
- When the checks block the review (compile failure, timeout, dirty tree), the
  workflow says so in the summary comment and attaches the checks report.
- Every inline comment anchors to a changed line of the head: the exact line
  when it is in a hunk, otherwise the nearest changed line in the same file;
  comments that cannot anchor are listed in the summary comment only.
- Re-running replaces the summary comment and re-creates the inline comments
  for the same head, so a pull request carries one set per head.
- Text written by the model is posted with HTML comments stripped and
  `@mentions` turned into code spans.

The comment trigger accepts the author of the comment being an owner, member or
collaborator of the repository, with a body that starts with
`@<login> review`. The login is the repository variable
`AGENT_BOT_LOGIN` (default `rustsbi-agent`). Only that trigger phrase is
acted on; everything else in the comment is ignored.

## Issue

A failed core run is analyzed by pi with read tools at the commit the run used,
from the failed steps' log. The model returns a title, a summary, a confirmed
cause and a proposed fix; the workflow opens `[Bug]: <title>` with the labels it
proposed (only those that exist) and the log tail, or comments on the existing
issue for the same workflow and failed-job set. The analysis is a proposal;
the issue body says so.

## Setup

1. **Model credential.** Add `DEEPSEEK_API_KEY` under Settings > Secrets and
   variables > Actions. The model is chosen per run (`deepseek-chat` by default,
   `deepseek-reasoner` as a choice) and pi's version is pinned in the
   workflows.
2. **Review account.** Create a dedicated GitHub account (or a GitHub App) for
   the agent and grant it the least that the job needs with a fine-grained
   personal access token: repository access to this repository only, with
   *Pull requests: read and write* and *Contents: read*. Store it as
   `AGENT_BOT_TOKEN` and set `AGENT_BOT_LOGIN` to the account's login.
   Without the secret the review is posted as `github-actions[bot]`.
3. **Issue account** (optional). `AGENT_ISSUE_TOKEN`: *Issues: read and write*,
   *Contents: read*, *Actions: read* (the workflow reads the failed run).

Tokens are read by `gh` and by `git push` only; workflows check out
with `persist-credentials: false`. The comment and failed-run triggers
run in the context of the default branch, so secrets are available even when
the pull request comes from a fork.

## Scripts

- `.github/actions/setup-pi` installs a pinned pi into the runner.
- The standalone `rustsbi-agent-ci` CLI under `.github/scripts/agent-ci` formats
  inputs and writes results to GitHub. The review workflow checks formatting,
  Clippy, and tests.
