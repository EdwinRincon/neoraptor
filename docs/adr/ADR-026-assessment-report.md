# ADR-026: Assessment Report

**Status:** Accepted

## Context

Every assessment ends in a document that a manager can act on and an engineer can
use to reproduce and fix each issue. If the report is written separately from the
evidence, the two drift apart and claims can no longer be checked. The report also
quotes text controlled by the target, so producing it must not run that text.

## Decision

### One record, four outputs

The report is one structured record with a versioned JSON Schema. Every output is
generated from it, and none is edited by hand.

| Output | Produced with | Used for |
|---|---|---|
| PDF | [Typst](https://github.com/typst/typst), as a Rust library | Delivery and archive |
| HTML | [Askama](https://github.com/askama-rs/askama) template; one file, no scripts | Reading and review in the client |
| Markdown | Fixed template, one finding per file | Text a human submits to a bug-bounty program |
| JSON | The record itself | Import into other tools |

From the same record the user can export the full report, the executive summary, one
finding, or a retest report.

### Structure

It follows the
[OWASP Web Security Testing Guide](https://owasp.org/www-project-web-security-testing-guide/stable/5-Reporting/README):

| Section | Content |
|---|---|
| Executive summary | One page: overall result, main risks, and what to fix first, without jargon |
| Engagement | Scope, exclusions, dates, way of working and level, who authorized it, and limitations |
| Findings summary | Count by severity and a table |
| Findings | One entry each, as below |
| Fix plan | Actions ordered by risk removed; one action can close several findings |
| Coverage | What was tested, what was not, and why |
| Retest | Result per finding: [fixed](#when-a-finding-is-fixed), not fixed, inconclusive with the reason, or not retested |
| Appendix | Method, severity scale, tool versions, evidence index, and anything [left on the target](ADR-029-finding-validation.md#cleaning-up) |

Each finding has an ID, title, severity, affected asset, description, impact, steps
to reproduce, attack path, evidence, fix, reviewer and verdict, and retest result.
Severity is a CVSS 4.0 vector with a written reason. When a program uses its own
scale, that value is shown beside it.

#### When a finding is fixed

A failed attack alone proves nothing: a firewall, a broken login, or a removed page also stops
it. "Fixed" needs all three:

1. The target and the login work.
2. A normal request to the same place still succeeds. If the feature was removed on purpose, a
   person confirms it.
3. The original proof now fails.

If a variant of the attack still works, the finding is not fixed.

**Formats for programs.** Each bug-bounty platform has a small Markdown template with its
field names, order, and severity scale, such as another CVSS version or a category list.
A template only arranges the record. A person confirms the converted severity, and
submits.

### Rules

- **No evidence, no finding.** Every factual claim links to a stored artifact or
  event. A finding without a link cannot be saved.
- **Only confirmed findings** appear in a final report
  ([human review](ADR-021-approval-modes.md)). A report with drafts is marked
  "Draft" on every page.
- **AI drafts text only.** It can write summaries, descriptions, and fixes from the
  record. It cannot add a finding, evidence, or a severity.
- **"Not tested" is stated.** No finding is not proof of safety.
- **Aliases become real names only at export**, because the customer needs them.
  Personal data and secrets in evidence stay masked
  ([ADR-025](ADR-025-run-learning-and-data-retention.md)).
- **Final means fixed.** A final report has a version and a SHA-256 digest. A change
  creates a new version. Signing follows
  [ADR-017](ADR-017-evidence-format.md).

### Safe generation

- Target text is passed to templates as data, never as template source. Askama
  escapes it; the Markdown output escapes markup and disables links.
- The PDF is built in a separate process with no network, a memory limit, and a
  60-second limit. It can read only the built-in template and fonts.
- An evidence excerpt is at most 4 KiB and links to the full artifact.

The PDF uses PDF/UA-1 (accessible) together with PDF/A-2a (archive), a pair
[Typst recommends](https://typst.app/docs/guides/accessibility/). Typst stops with
an error if the document breaks either rule.

### Acceptance tests

- A record whose every field contains Typst, HTML, and Markdown commands produces all
  four outputs with that text shown literally.
- The same record and template version give an identical PDF.
- The PDF passes veraPDF for both standards.
- 500 findings are produced within the time and memory limits.

## Consequences

- Findings, coverage, and retest results must be structured data from the start of
  M2.
- Typst adds many crates to the build. Keeping it in its own crate and process keeps
  them out of the control service.
- The Typst library API can change between releases, so its version is pinned and
  only that crate uses it.

## Alternatives considered

- **Headless Chromium for the PDF:** better if a customer must use its own HTML and
  CSS branding. It would run in the same isolated process, and the accessible and
  archive formats would have to be checked again.

## References

- [ADR-021: Approval Levels](ADR-021-approval-modes.md)
- [ADR-025: Run Learning and Data Retention](ADR-025-run-learning-and-data-retention.md)
- [Domain model](../domain-model.md)
