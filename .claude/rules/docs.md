---
paths:
  - "docs/**/*.md"
  - "README.md"
---

# Documentation rules

- Edit the existing owning document in place. Do not append session notes, changelogs, or "Update" sections.
- State each fact once. Link to the owning document rather than repeating it.
- Describe only behavior that exists in the codebase. Mark planned behavior as `Proposed`.
- Record implementation and verification evidence only in `docs/plan/STATUS.md`.
- For a status entry, include the exact verification command and its observed result. Replace stale evidence; do not append duplicate entries.
- Before finishing, run `git diff --check`. Verify that every changed relative link points to an existing file.