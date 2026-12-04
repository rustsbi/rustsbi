# Agent automation

Three workflows run a coding agent ([pi](https://pi.dev), a DeepSeek model)
inside GitHub Actions and write the result back to GitHub. They reuse the
repository's own tooling: the deterministic checks and review passes come from
the `rustsbi-code-review` skill under `.agents/skills`, the
rules from `docs/src/guidelines`, and every workflow can be run by hand from
the Actions tab.

| Workflow | Trigger | Writes | Needs |
|---|---|---|---|
| CI / Agent / Review | Actions tab (pull request number), or a comment `@<bot> review` on a pull request | one Markdown comment in the pull request conversation | `DEEPSEEK_API_KEY`, optional `AGENT_BOT_TOKEN` |
| CI / Agent / Issue | a failed run of CI / Library or CI / Firmware on `main`, or the Actions tab (run id) | one issue per workflow and failed-job set, a comment when it fails again | `DEEPSEEK_API_KEY`, optional `AGENT_ISSUE_TOKEN` |
| CI / Agent / Patch | Actions tab (issue number) | a branch, a draft pull request | `DEEPSEEK_API_KEY`, `AGENT_PATCH_TOKEN` |

## Review

Start manual reviews from `main`. The workflow builds both CLIs and loads the
review prompts and guidelines from the same `main` commit that started the
run. It checks the PR head against the merge base with the PR's target branch.

The checks job runs convention, build, lint and test on the affected packages
without model or bot credentials. A separate job downloads the check reports
and verifies that the PR still matches the checked snapshot. If the gate allows
review, pi reads the check results and the PR diff and writes Markdown. The
workflow defaults to a combined pass and can also run one pass per persona.

- The pass runs pi in print mode with only read tools, no skills, extensions or
  context files, so the reviewed code is data and nothing in the checkout can
  redirect it.
- When the checks block review, the workflow posts the Markdown checks report.
  If the model fails to generate a review, the comment still gives the check
  verdict. The workflow keeps the JSON reports in its artifacts.
- The workflow posts the assembled Markdown in the pull request conversation.
  Locations, individual severities, and proposed fixes appear in the body. The
  workflow posts no inline comments and does not tally severities or deduplicate
  findings.
- Re-running replaces the conversation comment for the same head.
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

## Patch

Given an issue number, pi edits a checkout of `main` with edit, write and
bash tools, following the coding guidelines, the CHANGELOG rule and the commit
convention spelled out in `.github/agent/prompts/patch-draft.md`. Then:

1. the change must be non-empty and must not contain the model credential;
2. `cargo fmt --all`, then the skill's deterministic checks on the changed
   files (convention, build, lint, test); their verdict goes into the pull
   request body whatever it is;
3. a separate step, which is the only one holding `AGENT_PATCH_TOKEN`, commits
   as the token's account with a Signed-off-by, pushes `agent/issue-<n>` and opens
   a draft pull request with `Closes #<n>`. A later run for the same issue
   force-pushes the branch and updates the pull request.

The pull request stays a draft; merging it is a maintainer's decision and the
normal CI, DCO and review apply to it like to any other.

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
4. **Patch author.** `AGENT_PATCH_TOKEN`: *Contents: read and write*,
   *Pull requests: read and write* for the account that authors the commits.
   Keep this token separate from the review token; it is the only one that can
   write to the repository, and it is never exposed to the model's step.

Tokens are read by `gh` and by `git push` only; workflows check out
with `persist-credentials: false`. The comment and failed-run triggers
run in the context of the default branch, so secrets are available even when
the pull request comes from a fork.

## Scripts

- `.github/actions/setup-pi` installs a pinned pi into the runner.
- The standalone `rustsbi-agent-ci` CLI under `.github/scripts/agent-ci` formats
  inputs and writes results to GitHub. The review workflow checks formatting,
  Clippy, and tests.
