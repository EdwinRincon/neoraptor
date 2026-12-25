# Agent Instructions

## Project workflow

- Before work, read [product direction](docs/product.md), [milestones](docs/plan/INDEX.md), [status](docs/plan/STATUS.md), and the relevant technical contracts.
- Identify the current milestone and dependencies; select the smallest eligible task within the user's requested scope and state acceptance criteria.
- Honor the requested file and behavior boundaries. Never widen authorization to complete a milestone or treat future goals as current permissions.
- Distinguish proposed, implemented, and tested behavior. Make claims only from repository evidence; never infer completion from conversation memory.
- Validate only what can actually be validated, then update [status](docs/plan/STATUS.md) with evidence and unresolved blockers.
- Recommend the next eligible task. Do not autonomously skip gates or begin the next milestone.
- Before starting work in a milestone, read the decisions listed for it under [Read before starting](docs/plan/INDEX.md#roadmap-overview), and name in your proposal the ones that apply.
- Before adding an API endpoint or a screen that needs one, write and review its contract first ([ADR-019](docs/adr/ADR-019-api-first-integration-surface.md)).
- For docs under docs/, README.md, or ADRs, use the `project-docs` skill.
- For Rust implementation work, follow `.claude/rules/rust-tdd.md`.

## Commits and branches

- **Work on `master`**; a task does not need a pull request. Start from an up-to-date copy: `git fetch origin`, then `git merge --ff-only origin/master`.
- **Before each push**, run the checks in `.claude/rules/rust-tdd.md` and the link check in `.claude/rules/docs.md`, and push only if they pass. After it, check the CI run on `master`; a failure there comes before any other work.
- Use a branch, `<type>/<task>`, only for work that must not reach `master` yet, such as an experiment or a dependency upgrade that breaks the build. Merge it with a merge commit, then delete it locally and on GitHub.
- Commit and push only when the user asks. Never force-push `master`.
- Commit messages: `type(scope): subject` in the imperative, at most 50 characters, then a body that says what changed and why. Put unrelated changes in separate commits.

<!-- lean-ctx -->
## lean-ctx

Prefer lean-ctx MCP tools over native equivalents for token savings.
Full rules: @LEAN-CTX.md
<!-- /lean-ctx -->
