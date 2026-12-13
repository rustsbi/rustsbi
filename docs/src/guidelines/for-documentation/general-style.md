# General Style

### Prefer semantic line breaks (`semantic-line-breaks`) {#semantic-line-breaks}

For prose in Markdown and doc comments,
insert line breaks at semantic boundaries
so each line carries one coherent idea.
At minimum, break at sentence boundaries.
For longer sentences, also consider breaking at clause boundaries.

Semantic line breaks make diffs smaller,
reviews easier,
and merge conflicts less noisy.

As an exception,
RFC documents that are mostly read-only
can use regular paragraph wrapping.

### State specification versions and implementation status (`spec-version-and-status`) {#spec-version-and-status}

Name the SBI, RISC-V ISA, or extension version that defines a documented
behavior. State relevant XLEN, privilege, extension, platform, or configuration
requirements when they affect whether the behavior is available. Distinguish a
specification requirement from the implementation's current support.

### Keep examples executable or label them as sketches (`verify-code-examples`) {#verify-code-examples}

Keep code examples consistent with the current API and toolchain. Compile or run
examples when the repository provides a suitable validation path. Mark shortened
examples as excerpts and pseudocode as a sketch, then state which omitted context
is required to use it. Keep safety, ABI, register, and synchronization
conditions visible when they affect correctness.

### Keep links and generated documentation in sync (`maintain-doc-links`) {#maintain-doc-links}

Prefer repository-relative links for material maintained in this repository.
Pin external links when they support a normative or implementation-specific
claim, and identify moving links as navigation when a pinned revision is not
needed. Update the documentation source and its generated output through the
repository's normal documentation build.
