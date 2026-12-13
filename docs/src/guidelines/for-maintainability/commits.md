# Commits

### Separate refactoring from features (`refactor-then-feature`) {#refactor-then-feature}

If a feature requires preparatory refactoring,
put the refactoring in its own commit(s)
before the feature commit.
This makes each commit easier to review and bisect.

Use a short Conventional Commit subject that names the affected area, such as
`docs(guidelines): clarify CSR access contracts`. Sign off each commit with a
`Signed-off-by` trailer as required by the project's DCO policy. When a change
affects a library covered by the changelog workflow, update that crate's
`CHANGELOG.md`.

In the pull request description, explain the architectural impact, list the
affected crates or documentation areas, link the relevant issue or design
record, and list the validation commands and their results.
