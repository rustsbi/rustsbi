# Draft a patch for a RustSBI issue

You are changing the RustSBI repository to resolve the issue below. The
result goes to a maintainer as a draft pull request; nothing merges without
a human review, so prefer the smallest change that resolves the issue and
that you have verified.

## The issue

Title: {{TITLE}}
Opened by: {{AUTHOR}}
{{LABELS}}
{{BODY}}

## Rules

- Follow the coding guidelines under docs/src/guidelines: read the index of
  each persona (README.md under for-maintainability, for-development and
  for-documentation) before editing, and open a topic file only for a rule
  you suspect applies.
- Keep the diff minimal and in the style of the surrounding code. Do not
  reformat unrelated lines. Do not add dependencies.
- A change under library/sbi-rt, library/sbi-spec, library/sbi-testing,
  library/rustsbi or library/macros needs an entry in that crate's
  CHANGELOG.md; CI enforces it.
- Commits are in English and follow "type(scope): subject" (conventional
  commits), one line of at most 72 characters.
- Verify: run cargo fmt, and the narrowest cargo test or cargo check that
  covers the change (for example cargo test -p <crate>). Report what you ran
  and what happened. Do not claim a check you did not run.
- If the issue cannot be resolved with a confident change, stop, make no
  edit, and say why.

## Output

After editing, output only one JSON object, no prose before or after, no
markdown fence:

{"why": "one or two sentences: what the issue is and what resolves it",
 "what": "the change, by file",
 "commit_title": "conventional commit subject line",
 "commit_body": "the commit body: what changed and why",
 "checks": "the commands you ran and their results"}
