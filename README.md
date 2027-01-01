# NEORAPTOR

NEORAPTOR is a governed security-assessment platform in early development. Its
aim is to let teams run authorized assessments where scope is enforced in code
and every action leaves reviewable evidence. See
[product direction](docs/product.md).

**It cannot run an assessment yet.** What exists is the domain model (`crates/domain`),
the first part of the PostgreSQL persistence layer (`crates/db`), the setup of the
host's network fence and input firewall (`deploy/host`), and the broker's startup as a
library (`crates/broker`). There is no API, broker program, worker, or client. Verified
results are in [status](docs/plan/STATUS.md).

## Build and test

You need Rust 1.95.0, which `rust-toolchain.toml` selects, and a running Docker
daemon: the database tests start disposable PostgreSQL containers. The host tests
(`crates/host-tests`) need Linux with `nftables`, `iproute2`, `ping`, `python3`, and
unprivileged user namespaces, but not root.

```sh
cargo test --workspace --locked
```

To run the domain tests without Docker:

```sh
cargo test -p neoraptor --locked
```

With [`just`](https://github.com/casey/just), `just lint` checks formatting,
Clippy, and dependencies (needs `cargo-deny`), and `just ci` adds the build check
and tests. [CI](.github/workflows/ci.yml) runs similar checks on pull requests and on
pushes to `master` and `feat/` branches.

## Documentation

Each subject has one owning document. Change it there and link to it from
elsewhere. Documentation changes go in the same commit as the code they
describe.

| Document | Read it to learn | For |
|---|---|---|
| [Product direction](docs/product.md) | Who this is for and why | Everyone |
| [Milestones](docs/plan/INDEX.md) | What each stage permits and requires | Planning |
| [Status](docs/plan/STATUS.md) | What works today, with evidence, and what is next | Everyone |
| [Architecture](docs/architecture.md) | Components, trust boundaries, data flow | New engineers |
| [Domain model](docs/domain-model.md) | Concepts, events and their owners, run lifecycle | Engineers |
| [M1 protocol](docs/m1-protocol.md) | Exact transaction, broker, artifact, and recovery rules | Implementers |
| [Security](docs/security.md) | Trust model, authorization checks, worker confinement | Engineers, security reviewers |
| [Runtime](docs/runtime.md) | Startup, overload, cancellation, shutdown | Engineers |
| [Frontend contract](docs/frontend.md) | Client state and synchronization | Frontend and API engineers |
| [Frontend design](docs/frontend-design.md) | Screens and controls | Designers, frontend engineers |
| [Observability](docs/observability.md) | What to show and what never to log | Engineers |
| [Testing](docs/testing.md) | Coverage required for each gate | Engineers |
| [Decisions](docs/adr/README.md) | Why the design is the way it is | Engineers |
| [Schema overview](crates/db/schema.dbml) | Tables and relationships | Engineers |

To report a vulnerability, see [SECURITY.md](SECURITY.md).
