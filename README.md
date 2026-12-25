# Revaer

Revaer is a data-driven media orchestration platform that centralizes configuration, telemetry, and operational control in PostgreSQL. Its Rust workspace combines torrent orchestration, filesystem processing, and desired-state media transcoding in one service. Media profiles drive discovery, inspection, planning, execution, verification and safe replacement; profiles default to dry-run.

## Guiding Principles

-   **Single source of truth** – PostgreSQL 18 or newer holds everything. Revaer prepares an empty server on its [first start](docs/platform/first-start.md), or uses a ready database that `DATABASE_URL` names; all runtime configuration is stored in the database and hot-reloads across services.
-   **Composable crates** – Each domain area (configuration, API, engine, filesystem, telemetry) lives in its own crate with well-defined traits and DTOs.
-   **Observability first** – Telemetry, health, and structured events are wired in from the outset.
-   **Safe defaults** – Setup mode boots in a locked-down state until the operator unlocks the system through the API or CLI using a one-time token.

## Workspace Layout

```
revaer/
├─ Cargo.toml
├─ setup.sh
├─ pyproject.toml
├─ tools/                       # uv-managed rv CLI
├─ README.md
├─ docs/
│  ├─ adr/
│  └─ api/
├─ config/
│  └─ reference-config.md        # Documentation only; no runtime reads
└─ crates/
   ├─ revaer-app                 # Composition root binary crate
   ├─ revaer-api                 # Axum HTTP + SSE services
   ├─ revaer-cli                 # Terminal client
   ├─ revaer-config              # DB-backed settings service
   ├─ revaer-fsops               # Filesystem post-processing
   ├─ revaer-telemetry           # Tracing, metrics, health hooks
   ├─ revaer-torrent-core        # Engine-agnostic traits & DTOs
   └─ revaer-torrent-libt        # libtorrent adapter
```

## Getting Started

Run `./setup.sh` once to provision the uv-managed Python environment, pinned
native tools and local `rv` launcher. Then run `rv check` to verify the workspace.
See the [setup and architecture guide](tools/README.md) for installation options
and worktree behavior. The [tooling integration guide](tools/migration.md) explains
the current command surface and retained compatibility entry points.

For automation, use `uv run --locked -- rv <command>` after the shared setup
action. Local development and CI use the same task implementations.

## Local environment

Before starting a local database or development services, developers and agents copy `.env.template` to `.env` and supply `REVAER_LOCAL_DB_PASSWORD`. Keep `.env` private (`chmod 600 .env`) and never commit it or overwrite another developer’s file. Use uv’s dotenv quoting for password values containing spaces, `#`, or `$`. `rv` loads it through uv before constructing settings; exported environment values take precedence. Local PostgreSQL and generated local URLs share that password. Explicit external URLs and automatically generated disposable test-role credentials remain supported. Commands that do not use PostgreSQL need no password. Changing `.env` does not change an existing server’s password; update it through the normal administrator workflow. Authentication failures never authorize deleting or resetting existing data.

## Development Tasks

-   `rv fmt` – check Rust and Python formatting (`rv fmt-fix` applies formatting).
-   `rv lint` – run policy, Python static checks and Clippy with warnings as errors.
-   `rv test` – execute the full test suite (integration + unit).
-   `rv build` – build the workspace with all features enabled.
-   `rv udeps` – detect unused dependencies.
-   `rv audit` – audit Rust and locked Python dependencies for published advisories.
-   `rv deny` – enforce the license and advisory policy (`cargo-deny`).
-   `rv cov` – run source-based coverage with LLVM (requires `llvm-tools-preview`).
-   `rv sonar-compile-db` – build the native libtorrent shim and emit `coverage/compile_commands.json` for local SonarQube C-family analysis.
-   `rv ci` – execute all required quality gates locally.
-   `rv ui-e2e` – run Playwright API + UI E2E tests with temp databases and managed servers.

## UI E2E Testing

The Playwright suite lives under `tests/` and reads configuration from the private root `.env`. API checks (both auth modes) run before UI specs to catch backend failures first. Each run provisions a temp database.

1. Ensure ports `7070` and `8080` are free (the runner refuses occupied ports; stop any existing server first).
2. Copy `.env.template` to root `.env` once, restrict its permissions with `chmod 600 .env`, and supply `REVAER_LOCAL_DB_PASSWORD`. Preserve any existing `.env`. Adjust nonsecret settings and select the owned test service with `PG_CONTAINER` and its admin user as required.
3. Run `rv ui-e2e`.

## Native Libtorrent Integration Test

The native libtorrent integration test suite is opt-in to keep default runs deterministic.

-   Enable it with `REVAER_NATIVE_IT=1`; it skips otherwise.
-   Ensure Docker is reachable (set `DOCKER_HOST` if not on `/var/run/docker.sock`).
-   Run `REVAER_NATIVE_IT=1 rv ci` or `rv test-native` when the native path should be covered (e.g., feature matrices).
-   See `docs/platform/native-tests.md` for the full setup and CI matrix note.

## CLI Tips

-   `revaer --output json ls` emits JSON suitable for scripting workflows (table output remains the default).
-   `revaer config get` and `revaer config set --file changes.json` provide a CLI wrapper around the `/v1/config` API so you can script updates without crafting HTTP requests manually.

## Optional OpenTelemetry Export

Set `REVAER_ENABLE_OTEL=true` to attach the OTLP tracing exporter. The exporter is disabled by default; when the flag is present the app uses `REVAER_OTEL_SERVICE_NAME` (defaults to `revaer-app`) and sends traces to `REVAER_OTEL_EXPORTER` or the standard `OTEL_EXPORTER_OTLP_ENDPOINT` when provided. This keeps the instrumentation tree dormant unless you explicitly request it in environments that provide an OTLP collector.

### Required Tooling

`rv setup` installs the exact Cargo and browser tool versions selected by
[tools/versions.toml](tools/versions.toml) and the project lockfile. Re-run it when
those pins change. Use `rv setup --help` for profile and tool selections.

## Documentation

The documentation site is powered by [mdBook](https://rust-lang.github.io/mdBook/) and mirrors the automated docs pipeline for this repository.

1. Install the tools with `rv setup` (includes pinned mdBook and Mermaid).
2. Build and index the docs with `rv docs` (runs `docs-build` followed by `docs-index`).
3. Preview locally via `rv docs-serve`.

Pushes to `main` invoke the docs workflow to rebuild the book, refresh the LLM manifests under `docs/llm/`, and publish the static site to GitHub Pages.

## Design and Planning

The transcoding subsystem merged into `main` on 2026-10-15 in PR #31.
[MEDIA_TRANSCODING.md](MEDIA_TRANSCODING.md) describes its product contract;
it is not an instruction to repeat the original implementation sequence.
The [roadmap](docs/phase-one-roadmap.md) distinguishes implemented scope from
historical plans. A merge does not establish deployment or release status;
use the required checks and release workflow for the revision being shipped.
