---
name: project-docs
description: Create or update project documentation in docs/, README.md, or docs/adr/. Use when writing or editing Markdown documentation, README files, technical contracts, plans, status notes, or architecture decision records.
---

Read `.claude/rules/docs.md` before making any documentation change. Follow it exactly.

1. Identify the owning document before writing:
   - Product direction: `docs/product.md`
   - Milestones and gates: `docs/plan/INDEX.md`
   - Status and evidence: `docs/plan/STATUS.md`
   - Technical contracts: `docs/*.md`
   - Decisions: `docs/adr/`; maintain the index in `docs/adr/README.md`

2. Search existing documentation for coverage of the change. Update the existing section rather than creating a duplicate one.

3. Do not create a new documentation file unless the user explicitly asks for one. Exception: create a new ADR when recording a new decision that requires one.

4. Use exactly these states:
   - `Proposed`: design or plan exists; implementation does not.
   - `Implemented`: the relevant code exists.
   - `Tested`: a command was run and passed.

5. For status entries, record:
   - The exact verification command.
   - The observed result, including a passing summary or relevant output.
   - Replace stale evidence rather than appending duplicate entries.

6. For ADRs, follow the format of existing ADRs. When an ADR’s status or implementation state changes, update its corresponding row in `docs/adr/README.md`.

7. Before finishing:
   - Run `git diff --check` and resolve any reported whitespace errors.
   - Verify every changed relative link resolves to an existing file.
   - Confirm the documentation describes only implemented behavior, except content explicitly marked `Proposed`.

8. In the final message, list each changed documentation file and summarize its change in one line. Do not include line counts unless the user asks for them.