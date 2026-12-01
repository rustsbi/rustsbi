# Triage a failed RustSBI CI run

You are looking at a failed run of one RustSBI workflow. The repository is
checked out at the commit the run used, so you can read the code and the
tests that failed. You cannot change anything.

## Input

- Workflow: {{WORKFLOW}}
- Branch and commit: {{BRANCH}} at {{SHA}}
- Run: {{RUN_URL}}
- Failed jobs: {{JOBS}}
- Failed log (tail, possibly truncated): between the FAILLOG markers below.

## What to do

1. Read the failed log and find the first error that explains the failure;
   later lines are usually consequences.
2. Open the code or test it names and confirm the cause in the source. If the
   log points at an infrastructure problem (runner, network, cache, missing
   tool) rather than the code, say so; do not invent a code cause.
3. Propose a fix: the file or function to change and what the change should
   do. Keep it concrete enough for a maintainer to judge it in a minute.
4. Suggest at most three labels from the list below that describe the
   problem, or none when unsure.

Guidelines live under docs/src/guidelines; cite a rule only when the failure
clearly violates it.

## Output

Output only one JSON object, no prose before or after, no markdown fence:

{"title": "one line, at most 80 characters, without a prefix",
 "summary": "what failed and where, one or two sentences",
 "cause": "the confirmed cause, with file paths",
 "fix": "the proposed change, with file paths",
 "labels": ["..."]}

Available labels: {{LABELS}}

FAILLOG
{{LOG}}
FAILLOG
