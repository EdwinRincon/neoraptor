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

## Branches and pull requests

- **One branch per task**, started from an up-to-date `master`: `git fetch origin`, then `git switch --no-track -c <type>/<task> origin/master`. Never commit on `master`.
- `<type>` is the Conventional Commits type of the main change (`feat`, `fix`, `docs`, `refactor`, `test`, `build`, `ci`, `chore`). `<task>` says what changes, such as `feat/run-creation`.
- **Before the first edit and before each commit**, run `git status -sb` and check that the branch name still describes the work. If it does not, create the right branch first and tell the user.
- **Before starting a new task**, check `git log --oneline origin/master..HEAD`. If an earlier task is there unmerged, propose its pull request first. If the new task needs that work, branch from it and use that branch as the pull request's base.
- CI runs only on pull requests and `master`. When the user asks for a push, propose opening a draft pull request with it, so CI checks the work early.
- Commit, push, and merge only when the user asks. Merge after CI passes, with a merge commit. Then delete the branch locally and on GitHub.
- Commit messages: `type(scope): subject` in the imperative, at most 50 characters, then a body that says what changed and why. Put unrelated changes in separate commits.

<!-- lean-ctx -->
## lean-ctx

Prefer lean-ctx MCP tools over native equivalents for token savings.
Full rules: @LEAN-CTX.md
<!-- /lean-ctx -->
