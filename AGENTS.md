# Meepo -- Agent Guidelines

## Documentation Management Rule

To prevent diluting the context window with redundant or overly detailed business logic, Meepo documents are strictly split into three categories:

1. **`AGENTS.md` (This File)**: STRICTLY for high-level coding constraints, directory structures, and critical rules (the "laws" for the coding agent). Must be kept concise.
2. **`README.md`**: STRICTLY for human onboarding, local setup, and deployment instructions.
3. **`specs/` Directory**: STRICTLY for detailed architectural designs, business logic, module descriptions, and domain behaviors (`specs/README.md` defines the glossary, reading map, and full authoring standard — read it before editing `specs/`). It is further divided into specific domains:
   - `specs/architecture/`: Evergreen system-level designs. Keep up-to-date when architecture changes.
   - `specs/features/`: Evergreen functional domain behaviors. Keep up-to-date when features evolve.
   - `specs/testing/`: Evergreen catalog of end-to-end regression cases (what to verify on a real deployment after large changes, and the rules for adding cases). Unit-testable behavior does not belong there.
   - `specs/proposals/`: Maintain `ROADMAP.md` for open work and keep only active designs or useful reference notes. Before retiring a proposal, verify delivery, move durable decisions and tests to their owners, and carry forward unresolved items per `specs/README.md`.

Evergreen specs must remain self-contained and implementation-independent: specify logical schemas, endpoints, state machines, and limits directly (never substitute `"see crates/..."` for a contract), preserve design rationale, rewrite affected sections cleanly in place within the same task as any contract change (no patch postscripts, internal helper names, or migration numbers), and isolate stage limits under `Current Implementation Notes`. Write `AGENTS.md`, `README.md`, and evergreen `specs/` in English; `specs/proposals/` may be written in the developer's preferred language.

## Project Structure & Verification

Meepo is a Rust workspace (server and worker) plus a TypeScript console, managed by [Moon](https://moonrepo.dev/), Cargo and [pnpm](https://pnpm.io/) workspaces. Rust owns the domain and wire contracts. Keep browser-only behavior in the console.

```
meepo/
  apps/
    meepo-console/         # Management & observation console (Vite + React SPA)
  crates/
    meepo-protocol/        # Worker protocol, shared constants and JSON Schema export
    meepo-core/            # Entities, domain errors, injectable clock, model-facing time format (shared leaf)
    meepo-rpc/             # Symmetric JSON-RPC peer (request/response correlation) used by server and worker
    meepo-server-domain/   # Services, rules and consumer-defined ports (no axum, no SQLx)
    meepo-server-store/    # PostgreSQL adapter of the ports, transaction pool and schema checks
    meepo-server-http/     # Worker WebSocket hub, console REST and schema export, dispatch and leases
    meepo-feishu/          # Feishu channel: long connection, OpenAPI client, message routing, streaming cards
    meepo-server/          # Composition root and `meepo-server` binary
    meepo-agent/           # Agent loop, journal, model and tool contracts
    meepo-model-genai/     # The model contract on genai (the only crate that sees genai types)
    meepo-tools/           # Local workspace tools (read/write/edit/bash/grep/find/ls), AGENTS.md discovery and the output budget guard
    meepo-extensions/      # Shared MCP and WebAssembly installations, guest SDK and invocation limits
    meepo-mcp/             # MCP client: config, ref-counted connection generations, MCP tools
    meepo-worker/          # Worker daemon: connection supervisor, run executor, event channel
    meepo-e2e/             # End-to-end and fault-injection tests over real sockets (tests only)
  db/schema/               # PostgreSQL schema in dependency order
  specs/                   # Specification charter (specs/README.md), architecture, features, and proposals
```

- Run `pnpm format` and `pnpm check` (lint + typecheck + test for both languages, spec hygiene, generated-contract freshness) before finishing. `pnpm build` is only needed to produce the console bundle; the server serves it from `MEEPO_CONSOLE_DIST`.
- Rust: the compiler is pinned by `rust-toolchain.toml` (rustup installs it on first use); Moon runs `fmt --check`, `clippy -D warnings` and `cargo test` per crate through the same `lint`/`test` tasks, so `pnpm check` covers both languages. No `unwrap`/`expect` outside tests, no `unsafe`. Dependencies are vetted by `cargo deny check` (`deny.toml`). `.cargo/config.toml` sets `MEEPO_TEST_SECRET` for `cargo test`/`cargo run`; it exists so a test can prove the bash tool strips `MEEPO_*` variables.
- Generate the console contract with `pnpm gen:types` after changing Rust API types or shared limits. For intentional response changes, refresh the real-server fixtures with `MEEPO_UPDATE_CONTRACT=1 cargo test -p meepo-e2e --test rest_contract`. Commit the generated files under `apps/meepo-console/src/api/`. Never edit them by hand.
- `pnpm build` runs `pnpm dedupe` — discard incidental `pnpm-lock.yaml` metadata diffs when dependencies are unchanged.

## Coding Style & Guard Rails

### Architecture & Security Constraints

- **Server Owns Truth; Worker Owns Live State**: `meepo-server` is the SST for spaces, memory, canonical transcripts, tickets, schedules, and runs. Workers own live agents, task directories, MCP processes, uncommitted files, and each session's model-exact context journal (stateless across tickets, sticky for sessions); never run task commands or manage git repos on the server.
- **Hard Session Affinity**: `main` sessions follow `space.boundWorkerId` (offline queues and waits; explicit rebind interrupts and migrates them); `thread` sessions pin to their initial worker for life. Tickets are exempt and receive structured objective bundles (never raw chat logs) in fresh `<dataDir>/tickets/<id>/attempt-N` directories.
- **Slot & Prompt Discipline**: Respect Worker slots and prioritize interactive turns. Start in the task directory without assuming a repository or branch. Freeze session identity and timezone on first preparation. Keep the system prefix and resource checkpoints in the local journal, deliver changes on real inputs and tool results, and refresh the prefix only on committed compaction. Retrieve shared memory on demand.
- **Cross-Entity Atomicity**: commit every cross-entity transition (enqueue, claim, settle, reset, rebind, close) as one store transaction behind a single port method, and verify it with store tests against real PostgreSQL. Settling a terminal ticket cascades run fencing and the origin receipt in the same transaction; never replace it with a row-only write.
- **Auth & Secret Boundaries**: Read identity only from `Authenticator` request context (no account table); authorize existing resources against their **stored** `spaceId` and reject path/query/body `spaceId` conflicts (global administration includes Worker maintenance, never implicit access to Space content). Channel secrets and refresh tokens stay on the Server. Only enabled managed CLI adapters receive short-lived application tokens under a live Run lease. Worker media endpoints proxy attachments. Dispatched runs carry the model key only in the `run.dispatch` request, never in storage or logs, IM tool pills hide args/results, and worker tool RPCs require an unexpired `running` `runId` lease without mixing `sessionId` and `ticketId`.
- **History-Only Entries Ride in Prompts**: Imported chat history, other bots' messages and the bot's own posts are history-only transcript entries; they reach the model only inside the prompt of the session's next dispatched turn (delivered once, marked with that run) and never start a turn. Worker attachment downloads go through `POST /worker/media`, which needs the run's live lease and a registered attachment from the current input or a previously started turn in the same session.
- **Layering, Migrations & Protocol**: `transport → domain → store` one-way, enforced by the Cargo dependency graph; consumer-defined ports live in `meepo-server-domain` and are wired by constructor injection in `meepo-server`. Maintain the canonical PostgreSQL DDL under `db/schema/` and apply schema changes explicitly before startup; development peers require matching build IDs. Keep `/ws/worker` contracts in `meepo-protocol` and update both ends together.

### Public Repository Hygiene

This repository is public. Code, tests, specs (including `specs/proposals/`), commit messages, and CI files must not contain deployment or business specifics, even from debugging or acceptance runs:

- real names of bots/apps, chat groups, tenants, and other internal systems that ran alongside Meepo, including internal sibling projects used as design references (name the idea, not the project); real hostnames, IPs, domains, and local paths;
- unreleased or internal model aliases, internal provider names, and real IM message/chat/user IDs (run, ticket, and schedule UUIDs from real runs too);
- credentials of any kind (they belong in the database, env files, or the secret store, never in git).

Use neutral stand-ins instead (`TestBot`, `test-group`, `deploy-host`, `kimi-k3-example`, `om_xxxxxxxx`). Name the real thing only if the argument cannot be made without it, and then keep it out of git: in a local, untracked note. Record acceptance evidence as outcomes ("passed", "ticket cancelled") rather than raw IDs and log paths.

### Rust, TypeScript & Commits

- Rust: errors are typed (`thiserror`) below the binaries, one concept per module, comments only for non-obvious why.
- TypeScript (console only): strict TypeScript (`strict: true`), Prettier + `typescript-eslint`, named exports, no `any` outside justified serialization boundaries.
- Conventional Commits (`feat:`, `fix:`, `docs:`, `refactor:`, `chore:`). Do not commit directly unless explicitly instructed by the user.
