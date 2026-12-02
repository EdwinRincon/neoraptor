---
paths:
  - "src/**/*.rs"
  - "crates/**/*.rs"
  - "tests/**/*.rs"
---

# Rust TDD workflow

Before implementing a new Rust behavior, invariant, public API, or error path, propose the design and tests first.

## Required proposal

Provide, in this order:

1. **Behavior**: one sentence describing the invariant or behavior.
2. **Public API**: exact types, functions, parameters, return types, error variants, and doc comments.
3. **Invariants**: what must always be true, what must never happen, invalid inputs, and boundary behavior.
4. **Tests**: exact test names and assertions, one test per meaningful behavior or boundary.
5. **Implementation**: the minimal change required to make the tests pass.
6. **Scope**: files to modify, acceptance criteria, and explicit out-of-scope work.

Wait for explicit approval before creating or modifying implementation code.

## Test rules

- Test observable public behavior and documented invariants.
- Prefer focused tests over broad coverage.
- Use one test per meaningful behavior, boundary, or rejection path.
- Use explicit typed inputs when argument order or meaning matters.
- Use `matches!` for error variants when full structural equality is not part of the contract.
- Use checked arithmetic for quantities that can overflow.
- Do not test private fields directly.
- Do not add tests that only verify Rust language behavior or derived trait behavior.
- Do not add test-only production APIs.

## Rust design rules

- Keep each change small, compileable, and testable.
- Prefer explicit constructor arguments over defaults, globals, statics, or implicit context.
- Do not add speculative generics, traits, enums, fields, or abstractions.
- Do not add dependencies unless the user explicitly approves them.
- Preserve immutable invariants where possible; avoid setters unless mutation is required by the domain.
- Model recoverable failures with explicit `Result` and typed errors.
- Keep error variants specific enough to identify the failed invariant.
- Do not use equality checks as authorization, integrity, or security checks.

## Verification

After implementation, run:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --workspace
```

Report files changed, public API changes, tests added, exact test results, and any deviation from the approved scope.