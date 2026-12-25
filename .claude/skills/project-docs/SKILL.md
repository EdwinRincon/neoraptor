---
name: project-docs
description: Create, update, or review project documentation. Use when editing docs/, README.md, ADRs, plans, status evidence, or crates/db/schema.dbml notes, and after a code change that makes any of them inaccurate.
---

Follow `.claude/rules/docs.md`. This skill is the procedure; that file is the rules.

## 1. Find the owner

The documentation table in `README.md` lists every document and its scope. Search
for the concept first. If it is already covered, edit it there.

| Change | Owner |
|---|---|
| Who it is for, and why | `docs/product.md` |
| What a milestone permits or requires | `docs/plan/INDEX.md` |
| What works, evidence, open items | `docs/plan/STATUS.md` |
| Current technical rules | The matching `docs/*.md` contract |
| Why a choice was made | `docs/adr/` |

Create a file only for a new ADR or when the user asks for one.

## 2. Check the facts

Read the code, migration, or command output behind each claim. Do not rely on an
older document or the conversation. For external facts, such as versions,
licenses, laws, or platform rules, use the primary source and link it.

## 3. Write

- Lead with what the reader needs. Give the reason for a decision, not a
  description of obvious code.
- Use short sentences, common words, and one idea per bullet. Use a table for
  comparisons.
- Cut any sentence that helps nobody complete a task or understand a decision.
- Before deleting text, check that each requirement in it exists in its owner.
  Move it there first if it does not.

**ADRs** use: Status, Context, Decision, Consequences, References.

- A consequence that names a problem also gives its solution, or says who resolves it
  and when.
- Add "Alternatives considered" only for an option that would be better than the
  decision in a specific situation this project may meet. Name that situation. If there
  is none, leave the section out.

In every ADR, Status is Proposed until the user accepts it. Do not put
implementation evidence in an ADR. A new or changed ADR also needs its row in
`docs/adr/README.md` and, if it binds a milestone, its entry under "Read before
starting" in `docs/plan/INDEX.md`.

## 4. Verify

```sh
python3 .claude/skills/project-docs/check_links.py
git diff --check
```

Fix every reported link or anchor. Then reread the diff and confirm that anything
not in the code is marked `Proposed`.

## 5. Report

List each changed document with one line on what changed. Name any requirement you
removed, and any claim you could not verify.
