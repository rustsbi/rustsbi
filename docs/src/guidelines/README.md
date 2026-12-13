# Coding Guidelines

This chapter collects coding and collaboration conventions for the RustSBI project.
The guidelines apply to both implementation and review.
Each guideline has a stable `short-name` for review comments and tools.

The guidelines are organized around three project concerns:

| Concern | Review question | Guidelines |
|---|---|---|
| Firmware development | Does the change preserve SBI, ISA, hardware, and memory-safety contracts across Runtime and Prototyper? | [For Development](for-development/README.md) |
| Maintainability | Is the code understandable and consistent with RustSBI's module and crate boundaries? | [For Maintainability](for-maintainability/README.md) |
| Documentation | Can users and maintainers rely on the written guidance and examples? | [For Documentation](for-documentation/README.md) |

Runtime and Prototyper both execute in M-mode. Runtime owns the minimum mechanisms and checks needed to preserve machine-level safety invariants. Prototyper implements SBI semantics and platform policy through Runtime's typed interfaces. The boundary is a software authority boundary. Classify code by the guarantees it must uphold, including safe code that Runtime must trust to preserve an invariant.

## Sources

The following rules adapt general maintainability guidance from the
[Asterinas coding guidelines](https://asterinas.github.io/book/to-contribute/coding-guidelines/index.html):

- `for-maintainability/comments.md`: `explain-why`, `design-decisions`, and `comment-punctuation`.
- `for-maintainability/design.md`: `single-responsibility`, `information-hiding`, `open-closed`, `coupling-cohesion`, and `consistency`. The examples and responsibility criteria are rewritten for RustSBI Runtime and Prototyper.
- `for-maintainability/layout.md`: `top-down-reading`, `logical-paragraphs`, `block-expressions`, `minimize-nesting`, and `explain-variables`. The examples are RustSBI-specific.
- `for-maintainability/naming.md`: `descriptive-names`, `accurate-names`, and `bool-names`.
- `for-maintainability/rust-conventions.md`: `expect-dead-code`, `narrow-lint-suppression`, `rfc1574-summary`, and adapted callable-naming, attribute-order, crate-naming, and documentation rules.
- `for-maintainability/api-design.md`: `rust-type-invariants`, `enum-over-dyn`, `module-docs`, `narrow-visibility`, `encode-intent-in-vis`, `qualified-fn-imports`, `workspace-deps`, and `no-bool-args`. RustSBI examples replace source-project examples.
- `for-documentation/general-style.md`: `semantic-line-breaks`.
- `for-documentation/crate-docs.md`: `readme-as-crate-doc`.
- `for-maintainability/commits.md`: `refactor-then-feature`.

Rules in `for-development/`, rules in `for-documentation/general-style.md`
other than `semantic-line-breaks`, and the remaining rules in
`for-maintainability/` are RustSBI-specific guidance. They are based on the
current implementation, SBI and RISC-V specifications, RustSBI contribution
conventions, the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/),
[RFC 1574](https://rust-lang.github.io/rfcs/1574-more-api-documentation-conventions.html), or project review experience. Individual rules link to a
supporting source when a specific implementation or contract matters.

The Asterinas source is retained in the project notebook for attribution and
review. Its copyright and license terms are recorded with that source material.
