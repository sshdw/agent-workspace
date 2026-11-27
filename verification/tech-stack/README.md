# Stage 0 stack compatibility spike

The fixtures exercise dependency integration for the [proposed technology stack](../../docs/02-architecture/TECH-STACK.md).

## Reproduce

Use Rust and Cargo 1.97.1, Node 24.16.0, and npm 11.13.0. Run these PowerShell commands from this directory. The local Cargo home and npm cache keep downloaded packages under ignored `target/` directories. The commands also work with a standard Cargo home if the environment assignment is omitted.

```powershell
$env:CARGO_HOME = Join-Path $PWD 'rust/target/cargo-home'
Push-Location rust
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo run --locked -- tls
cargo tree --locked -e features -i rustls
cargo tree --locked -e normal --prefix none
cargo metadata --locked --filter-platform x86_64-pc-windows-msvc --format-version 1
Pop-Location
Push-Location web
npm ci --strict-peer-deps --engine-strict --cache target/npm-cache
npm run build
npm test
Pop-Location
```

For an interactive check, run `cargo run --locked -- serve` in `rust/` and copy the printed loopback origin. With `AW_STACK_SPIKE_ORIGIN` set to that origin, run `npm run preview` in `web/` and open the printed preview address. The root route fetches the fixture over the configured same-origin proxy. The graph route uses two fixture nodes and an edge.

The hosted [PostgreSQL workflow](../../.github/workflows/stage-0-postgres-poc.yml) creates a disposable PostgreSQL 18.7 database called `aw_stack_spike` on an Ubuntu runner. Its SQLx check mutates this isolated database. The expected DSN is supplied through `AW_STACK_SPIKE_DATABASE_URL`. The workflow calls the following command in `rust/`.

```text
cargo +1.97.1 test --locked --test compatibility postgres_migration_transaction_and_notification -- --ignored --exact --nocapture
```

The fixture verifies the expected server version, applies and repeats the migration, rolls back one write and notification, then observes a committed write and its notification on another connection. Work on the product schema, concurrency, fencing, connection loss, restart, and restore uses its own test suites and acceptance criteria.

## Observed on 2026-11-27

| Check | Host | Exit and result |
| --- | --- | --- |
| `cargo fmt --check` and `cargo test --locked` | Windows MSVC x64, Rust and Cargo 1.97.1 | Both exit 0. Three tests passed. Live PostgreSQL test ignored. |
| `cargo clippy --locked --all-targets -- -D warnings` | Windows MSVC x64 | Exit 0. All spike targets checked with warnings treated as errors. |
| `cargo run --locked -- tls` | Windows MSVC x64 | Exit 0. Outbound rustls/Ring request to the Rust project returned `HTTPS 200 OK`. |
| `cargo tree --locked -e features -i rustls`, `cargo tree --locked -e normal --prefix none`, and `cargo metadata --locked --filter-platform x86_64-pc-windows-msvc --format-version 1` | Windows MSVC x64 | Exit 0. Ring is the active provider. Additional SQLx backend packages can appear in lockfile metadata. The normal dependency tree contains only the PostgreSQL backend. |
| `npm ci --strict-peer-deps --engine-strict --cache target/npm-cache` | Windows x64, Node 24.16.0 and npm 11.13.0 | Exit 0. Installed 81 packages. npm reported zero known vulnerabilities at install time. |
| `npm run build` | Windows x64 | Exit 0. Exported the Rust fixture, generated the browser types, ran strict `tsc`, and bundled the SPA. Vite printed bundle-size and module-directive warnings. |
| `npm test` | Windows x64 | Exit 0. One test passed, covering typed client success and HTTP 404 against the Axum process. |
| `npm install --dry-run --package-lock=false --strict-peer-deps --engine-strict typescript@7.0.2 --cache target/npm-cache` | Windows x64 | Exit 1, expected `ERESOLVE`. The pinned code generator requires `typescript@^5.x`. |
| PostgreSQL image metadata | Docker Hub and Docker Registry over HTTPS | HTTP 200. The tag's index and Linux/amd64 manifest match the [documented digests](../../docs/02-architecture/TECH-STACK.md#postgresql-and-deployment-evidence). The Linux/amd64 configuration reports `PG_MAJOR=18` and `PG_VERSION=18.7-1.pgdg12+5`. |
| Isolated PostgreSQL workflow | Ubuntu 24.04 GitHub Actions | Hosted run passed. The revision, server version, and exact result are in [technology stack evidence](../../docs/02-architecture/TECH-STACK.md#postgresql-and-deployment-evidence). Local Windows live DB runtime was `NOT_RUN`. |

Versioned package sources and licenses are linked from the [technology stack](../../docs/02-architecture/TECH-STACK.md). To repeat the PostgreSQL metadata check, read [Docker Hub tag metadata](https://hub.docker.com/v2/repositories/library/postgres/tags/18.7-bookworm), then use the public Docker Registry bearer-token flow for the `repository:library/postgres:pull` scope. Request the tag index with the OCI image-index media type, the Linux/amd64 digest with the OCI image-manifest media type, and its `config.digest` blob. Compare the response digest headers and the configuration's `PG_MAJOR` and `PG_VERSION` values. [Docker Registry authentication](https://docs.docker.com/reference/api/registry/auth/)
