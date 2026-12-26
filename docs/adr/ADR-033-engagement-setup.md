# ADR-033: Engagement Setup

**Status:** Accepted

## Context

Every engagement starts from rules someone else wrote: a bug-bounty program page or a
signed contract. A mistake while copying them can send traffic to a system nobody
authorized. A wildcard such as `*.example.com` can also lead to a server that belongs to
another company.

## Decision

A program and a customer contract use the same setup, which ends in one
[policy](ADR-014-declarative-versioned-policy.md) that a person approves.

### 1. Import the rules

- The person pastes the page or uploads a scope file. The platform holds no login for a
  bug-bounty platform.
- The import produces a draft. Each rule shows the sentence it came from. A model may
  help only if the engagement [allows one](ADR-032-ai-model-access.md).
- A rule that is missing or unclear, such as whether automation is allowed, is a question
  for the person. Until it is answered, the strict answer applies.
- The source text, its digest, and the date are stored.
- A confirmation lasts 7 days (starting value). After that no run starts until the person
  imports the rules again and accepts the differences.

### 2. Prove the permission

| Engagement | Required before the first run |
|---|---|
| Bug-bounty program | The program's address and the stored copy of its rules |
| Customer, public system | A signed authorization, and proof of control: a DNS record or a file on the site |
| Customer, internal system | A signed authorization that lists the address ranges |
| System hosted by a third party | Also that party's permission, or its published testing rules |

The authorization names the signer, scope, dates, and an emergency contact.

### 3. Check who owns what is discovered

Discovery first uses sources that send nothing to the target, such as certificate logs
and DNS. Each new name gets one result:

| Result | When | Effect |
|---|---|---|
| In scope | It matches the scope, and its DNS chain and address belong to a known owner | Can be tested |
| Unclear | It points to another company, a shared service, or an unknown owner | Waits for a person |
| Out of scope | It matches an exclusion or no rule | Never contacted |

An asset that a program rewards but does not list is a suggestion, never an automatic
addition.

### 4. Findings the program does not accept

The import also lists what the program refuses, such as missing headers. A matching
finding is labelled "not accepted" and kept out of the review queue. It is never deleted,
and a person can restore it, for example when it is part of a more serious problem.

### 5. During the test

- The customer gets a stop control that can only stop work.
- A confirmed critical finding, or signs that someone else already broke in, is reported
  to the emergency contact at once, not at the end.

## Consequences

- Setup takes a person some minutes. That time prevents the most serious mistake: testing
  the wrong system.
- Proof of control shows access to a domain, not legal authority. The signed
  authorization covers that.

## Alternatives considered

- **Reading scope through a platform's API:** better when one person follows many
  programs. It needs a token that can only read, because the platform must never be able
  to submit.

## References

- [ADR-021: Approval Levels](ADR-021-approval-modes.md)
- [ADR-022: Authorization Attestation](ADR-022-authorization-attestation.md)
- [ADR-030: Egress Gateway](ADR-030-egress-gateway.md)
