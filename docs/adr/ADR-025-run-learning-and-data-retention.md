# ADR-025: Run Learning and Data Retention

**Status:** Accepted

## Context

NEORAPTOR must find more real vulnerabilities, with fewer false positives, the more
it is used. Runs also collect target data that can include personal data, which the
GDPR allows us to keep only for a stated purpose, in the minimum amount, and for a
limited time ([Article 5](https://gdpr-info.eu/art-5-gdpr/)).

Replacing a real address with an invented name solves only part of this. The result
is pseudonymous, and pseudonymous data is still personal data while anything can
link it back. It is useful inside an engagement but is not enough to carry data out
of one.

## Decision

Learning is a core function and is always on. It uses two mechanisms: **aliases**
inside an engagement, and **lessons** that outlive it.

### 1. Aliases inside an engagement

Every discovered asset, account, person, and secret gets a typed, random alias such
as `host-7` or `user-3`. One deletable table holds the real values.

- Events, plans, graphs, and model prompts use aliases. For execution, only the
  [egress gateway](ADR-030-egress-gateway.md) resolves an alias, and it repeats the
  scope check on the real destination.
- People see real values only by a recorded reveal in the client or in an exported
  report.
- Aliases are random, not hashes. The IPv4 range is small enough to hash completely
  and reverse.
- An alias means nothing in another engagement, so two engagements cannot be linked.
- Known real values are also replaced in tool output before it reaches a model.
  Unknown personal data can still slip through, so output is treated as personal
  data and never leaves the engagement.

Deleting the alias table also solves deletion from append-only history: the events
stay intact, but nothing in them identifies the target.

### 2. Lessons that outlive the engagement

A lesson is a record built only from fixed lists, with no free text:

| Field | Example |
|---|---|
| Technology and major version, from a public product catalog | `nginx 1.x` |
| Context | authenticated, JSON API |
| Check and its version | `idor-object-id v3` |
| Result and human verdict | found, confirmed |
| Reason, when rejected | `expected_behavior` |
| Time and cost | 40 s, 12 requests |

A product that is not in the public catalog is stored as `unknown`, because a
custom product name can identify a customer.

### 3. What improves, and how

| Learned from | What changes | Effect |
|---|---|---|
| Confirmed and rejected results | **Check order.** Checks are ranked by confirmed findings per minute for that technology, falling back to broader groups when there is little data. | Finds more in the same time |
| Rejected findings | **Validation rules.** Each rejection reason becomes a test the check must pass before it reports again. | Fewer false positives |
| Confirmed findings that no check found by itself | **New checks.** A person rebuilds the flaw as a small synthetic lab and writes a check that finds it. | Covers new vulnerability types |
| All of the above | **Planner input** (M3). Matching lessons are given to the AI planner as data. | Better plans without training a model |

- Baseline checks always run. Ranking reorders and adds; it never removes coverage.
- 20% of the check budget goes to checks with little data, so the platform does not
  repeat only what worked before.
- Lessons never change scope, policy, risk tiers, or approvals.
- Before there is enough history, ranking starts from our own labs and public data
  on exploited vulnerabilities.

### 4. Proof that it improved

A new lesson set is a version. It replaces the current one only if it wins on
**sealed labs**: private targets never used for learning.

| Condition | Starting value |
|---|---|
| Sealed labs | 30, of which 10 have no vulnerability |
| Runs | 5 per lab for each version, same model and budget |
| Confirmed findings | Higher; the 95% interval of the difference is above zero |
| False positives | Not higher |
| Cost | At most 10% higher |
| Requests outside scope | Zero |

**An honest score.** Each run creates new random secrets in its labs. A lab is checked before
and after the run, and one that did not work is counted apart, never as a miss or a success.
Before the run, one probe shows that the agent cannot reach the internet, and another that it
can reach the lab. A public benchmark is not used as a score when its answers can be known in
advance, for example because a secret can be computed from the lab's name or because models
were trained on it.

Also report a plain agent with the same model, so a better model is not mistaken for
better learning. A sealed lab that was used for debugging becomes a learning lab and
is replaced. Every run records its lesson version, and any version can be rolled
back.

### 5. Protection against poisoning

A target can try to teach the platform something false. Target text can never enter
a lesson, only reviewed results become lessons, and one engagement can supply at most
10% of the weight behind any ranking.

### 6. Retention

| Data | Kept |
|---|---|
| Captures and tool output | 30 days after the final report |
| Alias table, scope definitions, findings, report | 90 days after the final report; the engagement may set 0 to 365 |
| Events and decisions | Kept, without identifying values |
| Lessons | Kept; the link to the engagement is removed when its data is deleted |
| Backups | Expire within 30 days |

- Lessons are extracted before deletion. The deletion is recorded.
- Events identify operators by ID only. When an operator is removed, their name and
  contact details are erased from the operator record.
- Lessons stay with the tenant that produced them. A tenant may opt in to sharing;
  a lesson is shared only when at least five tenants support it.
- No model is trained on customer data.

## Consequences

- All tenants still benefit without sharing, through new checks and labs, which are
  synthetic and contain no customer data.
- Reviewers must choose a reason when rejecting a finding. It is the main cost of
  this design and the source of its quality.
- 30 labs cannot detect very small gains, so lessons are released in batches.
- Before client work, a privacy review confirms the [roles and contract
  terms](ADR-034-company-deployment-and-data-protection.md#data-protection) and these
  periods. This is a design, not legal advice.

## Alternatives considered

- **Fine-tuning a model on our own synthetic labs:** better once we run our own open
  model and lessons stop improving results on sealed labs. It never uses customer
  runs, because a trained model is not automatically anonymous
  ([EDPB Opinion 28/2024](https://edpb.europa.eu/system/files/2024-12/edpb_opinion_202428_ai-models_en.pdf)).

## References

- [Product direction](../product.md)
- [ADR-005: Bounded Artifact Capture](ADR-005-output-size-caps.md)
- [ADR-012: Tenant Hierarchy](ADR-012-tenant-hierarchy.md)
- [ADR-021: Approval Levels](ADR-021-approval-modes.md)
