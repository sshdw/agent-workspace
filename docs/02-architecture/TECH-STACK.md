# Technology stack

- Status **Proposed**, pending owner approval and independent review
- Evidence date 2026-11-27
- Decision record [ADR-0001](ADR/ADR-0001-TECH-STACK.md)
- Scope [Concept §§41–43 and 52](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-001 and DEC-004–010](../../DECISION-LOG.md), and [Stage 0 preflight](../00-governance/STAGE-0-PREFLIGHT.md)

The approved baseline is Rust for the Hub and local tools, React and TypeScript for the SPA, PostgreSQL for canonical state and durable events, and content-addressed local filesystem storage for artifacts. DEC-010 requires REST/OpenAPI, SSE, stdio MCP, and HTTP MCP. The versions and feature selections here are proposals backed by the [isolated compatibility spike](../../verification/tech-stack/README.md).

## Toolchains

| Use | Proposed pin | Evidence |
| --- | --- | --- |
| Rust 2024 edition and Cargo | Rust **1.97.1**, Cargo **1.97.1** | Windows `x86_64-pc-windows-msvc` build and runtime observed. Highest declared MSRV in the selected target's active dependency tree is **1.94.0** from the SQLx family. A build on 1.94.0 is `NOT_RUN`. [Rust 1.97.1](https://blog.rust-lang.org/2026/07/16/Rust-1.97.1/) |
| SPA toolchain | Node **24.16.0** LTS and npm **11.13.0** | Exact local toolchain used with `npm ci --strict-peer-deps --engine-strict`. npm and Cargo lockfiles pin the spike's resolutions. [Node 24.16.0](https://nodejs.org/en/blog/release/v24.16.0), [npm 11.13.0](https://registry.npmjs.org/npm/11.13.0) |
| TypeScript | **5.9.3** | Generated types type-checked with this compiler. The generator requires TypeScript 5.x, and a strict npm dry run with 7.0.2 returned `ERESOLVE`. [TypeScript manifest](https://registry.npmjs.org/typescript/5.9.3), [generator manifest](https://registry.npmjs.org/openapi-typescript/7.13.0) |

Use each verified toolchain as the starting pin and update it through a reviewed lockfile change with fresh verification. Versioned manifests are the source for declared prerequisites. The PoC records the builds that actually ran.

## Rust

| Role | Proposed direct dependencies and configuration | Observed evidence or limitation |
| --- | --- | --- |
| Runtime and edge | [Tokio 1.54.1](https://crates.io/api/v1/crates/tokio/1.54.1) and [Axum 0.8.9](https://crates.io/api/v1/crates/axum/0.8.9), with Axum defaults disabled and `http1,json,tokio` enabled. [Serde 1.0.229](https://crates.io/api/v1/crates/serde/1.0.229) with derive and [serde_json 1.0.154](https://crates.io/api/v1/crates/serde_json/1.0.154) for DTOs. | A loopback HTTP server returned typed JSON, the SSE response, and the MCP endpoint. |
| Database | [SQLx 0.9.1](https://crates.io/api/v1/crates/sqlx/0.9.1) with defaults disabled, `runtime-tokio,postgres,migrate,tls-rustls-ring-webpki` enabled. Use the [SQLx Migrator](https://docs.rs/sqlx/0.9.1/sqlx/migrate/struct.Migrator.html) and versioned SQL files. | PostgreSQL pool, SQL queries, migrations, transactions, and `PgListener` compile. The Windows run skipped the live test. The normal Cargo feature tree excludes SQLite and MySQL. |
| OpenAPI | [Utoipa 6.0.0](https://crates.io/api/v1/crates/utoipa/6.0.0) with macros for the probe schema. Use the approved versioned API contract as the source of truth. | Exported an OpenAPI 3.1.0 fixture from Rust and consumed it with the pinned TypeScript generator. Production schema ownership and drift checks belong in TBD-05. |
| SSE | Axum `Sse` over a [futures-util 0.3.34](https://crates.io/api/v1/crates/futures-util/0.3.34) stream. | Loopback client observed `text/event-stream`, an event ID after `Last-Event-ID`, and HTTP 400 for an invalid cursor. Durable replay, deduplication, and reconnect are contract and integration work. |
| MCP | [rmcp 3.12.0](https://crates.io/api/v1/crates/rmcp/3.12.0) with defaults disabled and `macros,server,transport-io,transport-streamable-http-server` enabled. The same SDK client is used in the test suite. | `tools/list` worked using a child stdio process with MCP 2025-11-25 and using Streamable HTTP with 2025-11-25 initialize and 2026-07-28 discover. These are SDK-to-SDK checks. [Pinned SDK](https://github.com/modelcontextprotocol/rust-sdk/tree/e81f92432dd8411ee5f021707e998c4a08e68b12/crates/rmcp), [2025-11-25 transport](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports), [2026-07-28 specification](https://modelcontextprotocol.io/specification/2026-07-28) |
| CLI | [Clap 4.6.10](https://crates.io/api/v1/crates/clap/4.6.10) with derive. | Parsed and ran the schema, HTTP, stdio, and outbound TLS fixture subcommands. The public CLI command and exit contracts remain pending. |
| Outbound HTTP and TLS | [reqwest 0.13.5](https://crates.io/api/v1/crates/reqwest/0.13.5) with defaults disabled and `json,rustls-no-provider` enabled. [rustls 0.23.46](https://crates.io/api/v1/crates/rustls/0.23.46) with defaults disabled and `ring,std,tls12` enabled. Install the Ring provider once at startup. The test-only MCP reqwest transport uses `reqwest-tls-no-provider`. | Normal feature tree shows Ring and no AWS-LC, native-tls, or OpenSSL. Outbound HTTPS to the Rust project returned HTTP 200. PostgreSQL TLS and deployment certificate trust are `NOT_RUN`. |
| Credential primitives | [Argon2 0.6.0](https://crates.io/api/v1/crates/argon2/0.6.0), [cookie 0.18.3](https://crates.io/api/v1/crates/cookie/0.18.3), [getrandom 0.4.3](https://crates.io/api/v1/crates/getrandom/0.4.3), [sha2 0.11.2](https://crates.io/api/v1/crates/sha2/0.11.2), [subtle 2.6.1](https://crates.io/api/v1/crates/subtle/2.6.1). | Hashed, verified, and rejected passwords, checked independent salts, generated token material, compared fixed-size digests, and rendered secure cookie attributes. Production parameters, token handling, revocation, CSRF, and optional login/OIDC remain TBD-04. |

| Declared minimum Rust version | Direct packages in Cargo metadata |
| --- | --- |
| 1.94.0 | SQLx |
| 1.88 | rmcp, sha2, Utoipa |
| 1.85 | Argon2, Clap, getrandom, reqwest, Tokio |
| 1.80 | Axum |
| 1.71 | futures-util, rustls, serde_json |
| 1.56 | cookie, Serde |
| Unspecified | subtle |

Use Axum at the Hub edge and keep permissions, task transitions, and other domain rules in the shared domain layer. Put HTTP and MCP auth at their respective server boundaries. Remote MCP needs a separately approved authorization and Origin policy, with real client testing before compatibility claims. Local Runner process control and supported native targets require dedicated tests.

SQLx 0.9.1 exposes `tls-rustls-ring-webpki` as a separately named feature alongside the Tokio runtime. Reqwest 0.13.5's `rustls` feature enables AWS-LC, while the spike supplies Ring via `rustls-no-provider` and an explicit provider. Keep these feature combinations coupled when reviewing upgrades. [SQLx flags](https://docs.rs/crate/sqlx/0.9.1/features), [reqwest flags](https://docs.rs/crate/reqwest/0.13.5/features), [rustls CryptoProvider](https://docs.rs/rustls/0.23.46/rustls/crypto/struct.CryptoProvider.html)

## Human UI

| Role | Proposed pin | Observed evidence or limitation |
| --- | --- | --- |
| View and bundler | [React 19.3.1](https://registry.npmjs.org/react/19.3.1), [React DOM 19.3.1](https://registry.npmjs.org/react-dom/19.3.1), [Vite 8.4.0](https://registry.npmjs.org/vite/8.4.0), [React types 19.3.3](https://registry.npmjs.org/@types%2Freact/19.3.3), [React DOM types 19.3.0](https://registry.npmjs.org/@types%2Freact-dom/19.3.0) | Exact package installation, strict TypeScript and SPA bundle succeeded. Vite declares Node `^20.19.0 || >=22.12.0`. |
| Navigation | [React Router 8.5.3](https://registry.npmjs.org/react-router/8.5.3), using browser routing | Declares Node `>=22.22.0` and React/DOM `>=19.2.7`. Both routes compiled. Browser navigation and deep links are `NOT_RUN`. |
| Query and local state | [TanStack Query 5.108.4](https://registry.npmjs.org/@tanstack%2Freact-query/5.108.4) for server state, React state for local presentation | Typed query hook compiled with cancellation and pending/error handling. Cache reconciliation on SSE reconnect remains integration work. |
| Task graph | [React Flow 13.0.3](https://registry.npmjs.org/@xyflow%2Freact/13.0.3) | Node/edge fixture and library stylesheet bundled. Graph layout, interaction, accessibility, and representative graph size are `NOT_RUN`. Use server-authoritative graph rules. |
| API generation and client | [openapi-typescript 7.13.0](https://registry.npmjs.org/openapi-typescript/7.13.0) and [openapi-fetch 0.17.0](https://registry.npmjs.org/openapi-fetch/0.17.0) | Generated types from the Rust fixture and used the client against a live Axum process. Runtime observed HTTP 200 JSON and HTTP 404 rejection. |

The all-in-one fixture emitted a 544.11 kB minified JavaScript chunk. Vite reported its size warning and warnings about upstream module directives. Measure separate graph and primary-route costs before confirming a product UI budget. UI primitives, graph layout algorithms, and optional runtime validators can be selected with the UI and API contracts.

## PostgreSQL and deployment evidence

Propose **PostgreSQL 18.7** for the Stage 0 verification container. Registry metadata confirms the major, patch, and Debian Bookworm image variant. The configured Linux/amd64 package version is `18.7-1.pgdg12+5`. Keep the pinned image reviewed as new PostgreSQL patches become available. [PostgreSQL 18.7 release notes](https://www.postgresql.org/docs/release/18.7/), [official tag metadata](https://hub.docker.com/v2/repositories/library/postgres/tags/18.7-bookworm)

| Object | Digest |
| --- | --- |
| `postgres:18.7-bookworm` image index | `sha256:e742a2668255221388004f3a42b6150a2103f5054ab3a4a93ae9e4f01e551c35` |
| Linux/amd64 child manifest | `sha256:e7213419f07ddec4185ba84d357ab644cf19c52e7ef95ac59ff37cb6c8e1c763` |

The approved isolated Ubuntu service job uses the index digest and runs the SQLx fixture against a disposable database. Registry retrieval verified the Linux/amd64 child and configuration blob with HTTP 200. The Windows environment has neither Docker nor `psql` on PATH. The isolated Ubuntu 24.04 workflow passed on commit `81af70b1dbab94eec18d4f8128362a927760fe59`. The log reports `server_version_num=180007` and one passing SQLx test covering migration rerun, commit and rollback visibility, and transactional `LISTEN/NOTIFY`. The other three Rust tests were filtered in this job. The live check was `NOT_RUN` on Windows. [Hosted run and logs](https://github.com/sshdw/agent-workspace/actions/runs/46048402072)

Product concurrency, fencing, restart, snapshot replay, backup/restore, production topology, reverse proxy, and TLS settings remain Stage 0 contract and deployment work.

## Provenance and approval gates

The direct dependency sources are the exact crate and npm releases linked above. The spike uses these releases as dependencies. Its fixtures are Workspace-authored. [Cargo.lock](../../verification/tech-stack/rust/Cargo.lock) and [package-lock.json](../../verification/tech-stack/web/package-lock.json) preserve the resolved versions and source checksums or integrity values.

The owner approved Apache-2.0 for Agent Workspace. The resolved direct Rust archives had `LICENSE` or named license files in the archive roots. The installed direct npm packages had `LICENSE`, `LICENSE.md`, or `LICENSE.txt` in the package roots. TypeScript also ships `ThirdPartyNoticeText.txt`. Review the resolved graph and applicable third-party notices before distribution, including the MIT transition terms in rmcp's pinned license. [Project license](../../LICENSE), [rmcp archive license](https://docs.rs/crate/rmcp/3.12.0/source/LICENSE), [reference implementations](../04-integrations/REFERENCE-IMPLEMENTATIONS.md)

Owner approval of ADR-0001 is required to adopt these pins. TBD-02 through TBD-05 retain their schema, security, deployment, and wire-contract acceptance criteria. Native Linux and macOS local-client builds, real browser execution, independent MCP clients, product security checks, and release compatibility are `NOT_RUN`.
