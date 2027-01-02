# MEEPO

**M**ulti-worker **E**xecution **E**ngine for **P**roject-isolated **O**rchestration.

Meepo connects instant-messaging conversations (currently Feishu) and external triggers to distributed, self-hosted agent workers. The control-plane server owns spaces, curated memory, session transcripts, tickets, and schedules; workers execute agents and tools inside isolated per-task directories; the web console manages configuration and observes live execution.

For full architecture and behavioral specifications, start at [`specs/README.md`](specs/README.md).

## Local setup

Requires [rustup](https://rustup.rs/) (the compiler pinned in `rust-toolchain.toml` installs itself on first use), Node.js 22+ and pnpm 11+ (the console, Moon and the spec checks). `cargo install cargo-deny --locked` enables the dependency audit (`cargo deny check`). The Server requires PostgreSQL 17 with a UTF-8 database. Workers need no database connection. `pnpm check` and `pnpm test` start a disposable local PostgreSQL container with Docker unless you supply `MEEPO_TEST_DATABASE_URL`. For direct Cargo tests, set that variable to a separate disposable database named `meepo_test` with schema creation privileges. Each case creates and drops a private schema.

```bash
pnpm install
pnpm check      # Rust fmt + clippy + tests, console lint/typecheck, spec hygiene, generated-contract freshness
pnpm build      # builds the console bundle (apps/meepo-console/dist)
```

The server and worker are Rust binaries. The React console in `apps/meepo-console` uses the REST types and limits generated from Rust. After changing the console contract, run `pnpm gen:types`. For deliberate response changes, also run `MEEPO_UPDATE_CONTRACT=1 cargo test -p meepo-e2e --test rest_contract`. Commit both generated files with the change.

## Run it

### 1. Start the server

Provision a dedicated empty database. Run `meepo-server db init` once as its schema administrator. This applies the SQL under [db/schema](db/schema/) in a single transaction. For local development the same account can run the Server.

```bash
createdb meepo
export MEEPO_DATABASE_URL=postgresql://localhost/meepo
cargo run -p meepo-server -- db init
```

For deployments, use a separate runtime role and inject its connection URL from a secret store. Grant database connect, schema usage, select/insert/update/delete on tables, select on views, sequence usage and function execution. Keep schema creation and ownership with the administrator. Apply equivalent default privileges for new objects. Use TLS with certificate verification across network boundaries. Run `meepo-server db check` with the runtime URL to check object availability and permissions. Startup performs the same checks without applying DDL.

```bash
export MEEPO_SECRET_KEY=$(openssl rand -hex 32)   # keep it with the database backups
export MEEPO_ADMIN_TOKEN=<admin-token>
MEEPO_CONSOLE_DIST=apps/meepo-console/dist cargo run --release -p meepo-server
```

| Variable                             | Meaning                                                                                                                                                      |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `MEEPO_SECRET_KEY` (required)        | 64 hex characters; encrypts provider and channel secrets stored in the database                                                                              |
| `MEEPO_DATABASE_URL`                 | Required PostgreSQL connection URL. Keep credentials out of logs and command arguments.                                                                      |
| `MEEPO_MEMORY_MAX_ENTRIES`           | Optional positive integer limiting active notes per Space. Omit for unlimited entries. Lowering the limit blocks new entries until space is available.       |
| `MEEPO_TURN_TIMEOUT_SECONDS`         | Positive seconds per interactive run. Omit for unlimited duration.                                                                                           |
| `MEEPO_INBOX_TTL_SECONDS`            | Positive seconds to retry incoming chat events before acceptance, default `86400`. Fixed on first receipt.                                                   |
| `MEEPO_TICKET_TIMEOUT_SECONDS`       | Positive seconds per running ticket attempt, default `7200`.                                                                                                 |
| `MEEPO_RECOVERY_SECONDS`             | Positive seconds to reserve a started task after lease expiry while its original worker reconnects, default `600`. Existing execution deadlines still apply. |
| `MEEPO_LISTEN`                       | `host:port` to listen on (default `127.0.0.1:8080`); expose it only behind a trusted network or an authenticating reverse proxy                              |
| `MEEPO_AUTHENTICATOR`                | Path to a pinned Console authentication component manifest. Mutually exclusive with admin-token and development-header login.                                |
| `MEEPO_ADMIN_TOKEN`                  | Bearer token that identifies the platform admin                                                                                                              |
| `MEEPO_ALLOW_INSECURE_HEADER_AUTH=1` | Trust `x-meepo-user-id` / `x-meepo-user-name` as the caller's identity (default user `dev-user`); trusted networks and local development only                |
| `MEEPO_ADMIN_USER_IDS`               | Comma-separated user ids that are global admins (they manage global registries and worker maintenance without access to private Space content)               |
| `MEEPO_CONSOLE_DIST`                 | Built console directory, served at `/`                                                                                                                       |
| `MEEPO_FEISHU_BASE_URL`              | Another Feishu/Lark OpenAPI host (a Lark tenant, or a fake for tests)                                                                                        |

Losing or changing `MEEPO_SECRET_KEY` makes the stored keys unreadable: affected runs fail with `credentials_unreadable`. Use verified login before exposing the Console to untrusted networks.

For federated login, prepare a TOML manifest with a stable deployment `issuer`, one `header`, the `component` filename relative to the manifest, its lowercase hex `sha256` and provider-specific `[settings]`. Only install components from a trusted build. Restrict direct access to the Server, replace incoming proof headers at the gateway and redact proofs from logs. See the [authentication contract](specs/architecture/control-plane-api.md#federated-login).

Set `MEEPO_AUTHENTICATOR` and unset both alternate login options. Sign in and use the ID from `GET /api/me` to set `MEEPO_ADMIN_USER_IDS` on the next start. Use the preverified principal ID for an existing installation. Gateway roles do not grant Space access. Test a second account without membership before enabling general access.

Everything else is configured through the console, or its REST API with `Authorization: Bearer <admin-token>`. Keys are sent once and are never returned or logged:

```bash
# A provider describes the endpoint; `kind` is openai, openai_resp, anthropic or gemini.
curl -X PUT $SERVER/api/providers -H "Authorization: Bearer $ADMIN" -H 'content-type: application/json' \
  -d '{"id":"anthropic","name":"Anthropic","kind":"anthropic","baseUrl":"https://api.anthropic.com"}'
# A model entry holds the capabilities; omitted ones are suggested from the model name.
curl -X PUT $SERVER/api/models -H "Authorization: Bearer $ADMIN" -H 'content-type: application/json' \
  -d '{"id":"sonnet","providerId":"anthropic","model":"claude-sonnet-4-5","imageInput":true}'
```

The first model registered is the default for spaces that choose none (`PUT /api/spaces/{id}/model` picks one, optionally with a `thinkingLevel`). A space without a model or its own provider key fails its runs with `no_model_configured`.

### 2. Create a space and enroll a worker

Open the console (`http://127.0.0.1:8080`), create a space as a platform administrator and select an owner. The owner defaults to the creator. As that owner, open **Models**, check the provider endpoint and save a model API key for this space. Issue an enrollment token from **Workers**. Token plaintext is displayed once.

```bash
MEEPO_SERVER_URL=ws://127.0.0.1:8080 MEEPO_WORKER_TOKEN=<issued-token> cargo run --release -p meepo-worker
```

The first enrolled worker to register for an unbound space becomes its default `boundWorkerId`. Each worker generates its stable identity at `<dataDir>/worker-id`; preserve that file across restarts, because an enrollment token binds permanently to the first worker id that uses it. Explicitly rebinding a space interrupts active main sessions and migrates their queued turns to the new worker, while existing thread sessions remain pinned to their original worker.

### 3. Connect Feishu

As a space owner, register a Feishu channel in **Settings → Chats** with its `appId` and `appSecret`; the server picks it up within 10 seconds. Bind trusted groups through **Settings → Chats** or the channel editor. Alternatively, after the Space owner links a verified Feishu sender to an owner or operator in **Settings → Members**, that person can mention the bot and send `/activate` in the target group. This enables all participants to use the assistant and its tools. An empty private-chat `allowedOpenIds` list admits any user able to message the bot. The server dials out to Feishu, so it needs no public URL.

When using a reverse proxy, route both `/worker/media` and `/worker/media/send` to the server and allow request bodies up to 10 MiB. Build the server and workers together from the same checkout or the same source archive. Development builds compare their revision and protocol fingerprint during connection setup. A mismatch appears in **All workers** and in the worker log.

For a planned upgrade, open **All workers → Maintenance** and select **Drain worker** on each affected machine. Wait for each worker to confirm it is idle. Replace the server and worker binaries, keep the worker data directories and start the new builds. Check connectivity and use **Lift pause** for each maintenance source. A Space pause only affects that Space. Stopping a worker process directly cancels its active tasks.

In the Feishu Developer Console:

1. Enable the Bot capability.
2. Grant message receive/read/send/reply, image and file resource upload/download, and CardKit create/update permissions, plus contact read (`contact:user.base:readonly`) so speakers appear by display name instead of `open_id`, then publish a version.
3. Configure event delivery via **Long Connection** (WebSocket) for `im.message.receive_v1` and card action callback `card.action.trigger`. Run exactly one long-connection consumer per Feishu app: Feishu delivers each event to only one of several connections, so a second consumer (another bot gateway on the same app) makes Meepo lose events at random.

In a bound group, mentioning `@bot` in the main stream opens a dedicated thread session; subsequent replies inside an engaged thread require no mention, while replying to a main-stream message with `@bot` continues the group's main session. `/new` resets a private-chat or group-main session (group `/new` requires `@bot`). The live card shows progress and **停止** before the answer arrives. Use `/info` or `/stop` in the same window even before a card appears. Mention the bot in the group main stream. The button and command stop current work and queued user inputs in that window. Console **Stop** targets one run.

To enable cross-group retrieval, have the user message the bot first. In **Settings → Members**, the Space owner can link that verified sender to an existing identity or create an ordinary member. This opens recorded history in all bound groups, including future bindings. Review the [sharing and retention rules](specs/features/session-retrieval.md) before adding members or groups. Webhook access is a separate opt-in for the current token.

## Worker configuration

A worker reads its configuration from the environment and from `~/.meepo/worker.toml` (override the path with `MEEPO_WORKER_CONFIG`; `.json` is also supported). The environment wins over the file. Protect files containing MCP credentials with mode `0600`.

```toml
serverUrl = "ws://127.0.0.1:8080"
enrollmentToken = "<issued-token>"
dataDir = "/home/you/.meepo/worker"
# Optional, first match wins. Omit to use ~/.agents/skills.
# skillDirs = ["~/team/skills", "~/.agents/skills"]
# instructionsFile = "~/.agents/AGENTS.md"  # "" disables local instructions
# trustedProjectRoots = ["~/projects"]      # optional project skill discovery
maxSlots = 4
tags = ["linux", "dev"]
thinkingPinTtlMs = 3600000

[processes]
foregroundSeconds = 60
timeoutSeconds = 86400
perSession = 10
perWorker = 64
outputBytes = 1048576
pageBytes = 32768
retentionSeconds = 86400
history = 128

[modelDefaults]
thinkingLevel = "high"

[mcp.local]
command = "node"
args = ["/absolute/path/to/mcp-server.mjs"]
timeoutSeconds = 30

[mcp.remote]
url = "https://your-mcp-server/mcp"
timeoutSeconds = 60
# [mcp.remote.headers]
# Authorization = "Bearer <private-token>"
```

| Environment variable                                                                 | File key                                                                      | Default                    |
| ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------- | -------------------------- |
| `MEEPO_SERVER_URL` (required)                                                        | `serverUrl`                                                                   | -                          |
| `MEEPO_WORKER_TOKEN` (required)                                                      | `enrollmentToken`                                                             | -                          |
| `MEEPO_WORKER_DIR`                                                                   | `dataDir`                                                                     | `meepo-worker-data`        |
| `MEEPO_SKILL_DIRS`                                                                   | `skillDirs` (ordered array, leading `~` expanded)                             | `~/.agents/skills`         |
| `MEEPO_INSTRUCTIONS_FILE`                                                            | `instructionsFile` (empty string disables)                                    | `~/.agents/AGENTS.md`      |
| —                                                                                    | `trustedProjectRoots` (array of directories)                                  | `[]`                       |
| `MEEPO_MAX_SLOTS` (`1-128`)                                                          | `maxSlots`                                                                    | `4`                        |
| `MEEPO_MAX_SUBAGENTS` (0–1024)                                                       | `maxSubagents`                                                                | 10 (0 disables delegation) |
| `MEEPO_MAX_MODEL_REQUESTS` (1–1024)                                                  | `maxModelRequests`                                                            | `maxSlots`                 |
| File only                                                                            | `subagentTools` (array of extra extension names allowed for general children) | `[]`                       |
| `MEEPO_TAGS` (comma-separated)                                                       | `tags`                                                                        | none                       |
| `MEEPO_THINKING_PIN_TTL_MS` (at least `1000`)                                        | `thinkingPinTtlMs`                                                            | one hour                   |
| `MEEPO_THINKING_LEVEL` (`low`, `high`, `max`)                                        | `[modelDefaults] thinkingLevel`                                               | the model's own            |
| `MEEPO_PROJECT_INSTRUCTION_FILE_BYTES` / `_TOTAL_BYTES` (project `AGENTS.md` limits) | `projectInstructionFileBytes` / `projectInstructionTotalBytes`                | `16384` / `32768`          |

`MEEPO_MODEL=echo` swaps the model for a model-free echo, for smoke tests.

- **Agent CLI**. The Worker supplies `meepo` automatically in task shells. No separate package, login, port or user skill installation is required. Check syntax outside a Run with `meepo-worker history --help`. Reads need a live execution. Give each Worker its own writable data directory. It prepares `bin/meepo` there on startup and uses a private Unix socket under `XDG_RUNTIME_DIR` or the data directory’s `run/` folder. Each execution receives a separate short-lived identity. Ask the agent to verify an earlier command result, or use `/skill meepo history`. See [history](specs/features/session-retrieval.md#5-history-cli).
- **Background commands**. Restart after changing the optional `[processes]` limits. Use **Workers → Maintenance** to check running commands before upgrading. A pause leaves existing commands running. Stop those no longer needed. Use the machine's service manager for applications that must survive a restart. See [command limits](specs/architecture/worker-data-plane.md#managed-commands).
- **Reload**. Tool changes and server instruction edits apply to the next Run. A warm session keeps its reasoning default until the thinking pin expires. This cache setting does not close conversations or stop commands. Restart the Worker after changing its identity, connection or configured source paths.
- **Skills**: By default the worker discovers skills under the running account's `~/.agents/skills`. The model sees visible names and short descriptions. Use `/skill <name> [args]` to request one directly. Set `skillDirs` to replace the default, or `[]` to disable personal skill discovery. The built-in `meepo` manual remains available. The first directory defining a skill name wins. The environment override uses the platform's search path separator (`:` on Unix, `;` on Windows). An empty override disables discovery. Restart the worker after changing directories. Unknown top-level configuration keys are rejected.
- **Sharing a Worker**. Review the account’s instructions and skills first. The model receives local instructions and loaded skill content. Set `instructionsFile = ""` and `skillDirs = []` for an account that should supply neither. Only enable project skills under directories you trust. These settings control discovery and leave ordinary filesystem access unchanged.
- **Local environment and retention**: Task directories live at `<dataDir>/sessions/<sessionId>` and `<dataDir>/tickets/<ticketId>/attempt-N`. Workers retain these directories, child data, downloaded originals and model-exact journals (including reasoning) indefinitely, even after close, reset, rebind or failure. Protect the entire data directory, monitor free space and include it in backups. Rebinding restores conversation context from the server transcript. Files stay on the original machine. Returning to a worker can move a conflicting environment under `<dataDir>/archives/`. Oversized tool outputs stay in `<taskDir>/.tool-output/` with bounded previews.
- **Worker extensions** default to `required = false` per MCP server or component. Set `required = true` in its installation table to block startup when it cannot load. Optional failures retry automatically. Check machine logs for local details and the Workers page for partial availability.

Restart the Worker after changing these concurrency or delegation settings. All subagent profiles can run shell commands with the Worker's permissions. Explore and Plan follow read-only instructions. Native web tools require explicit delegation. These settings do not sandbox the shell or block network traffic. Use a dedicated account or container for untrusted workloads. See [session subagents](specs/features/subagents.md).

## Optional event sources

Install the reviewed database routines from the plugin bundle with a provisioning role. Grant the Server role schema usage and execution of the declared routine. Keep the component and its TOML manifest on the Server. Set `MEEPO_EVENT_CONFIG` to the private manifest path and provide each source secret through its named environment variable. Restart the Server and check **Settings → Extensions** before enabling upstream delivery. Start with a test Space and a destination that cannot publish externally. See [Event sources](specs/features/event-sources.md) for the manifest, endpoint and delivery contract.

## Optional tools

Workers can read public pages by default with `fetch_url`. Set `fetch = false` under `[web]` to turn it off. Direct fetching ignores ambient proxy variables. Set `MEEPO_FETCH_PROXY` only for a trusted egress gateway enforcing public destinations. To keep selected extension schemas out of the initial tool list, set `deferred = ["lookup"]` on the MCP or WebAssembly installation, using original export names. The Worker provides `tool_search` and `tool_call` automatically when a deferred tool is available.

To offer a shared tool, start the server with `MEEPO_EXTENSIONS_CONFIG` pointing to a private TOML file. Installations are optional. Replace the example Space id and supply the authorization header in the server environment.

```toml
[mcp.catalog]
url = "https://tools.example.org/mcp"
authorizationEnv = "SEARCH_AUTHORIZATION"
spaces = ["space_a"]
exports = ["search"]
allowTickets = false

[mcp.catalog.aliases]
search = "web_search"
```

A Space owner chooses the implementation in **Settings → Extensions**. Replace the file atomically to reload. Use an empty manifest to remove all grants. For stdio set an absolute `command`, an absolute `cwd`, and explicit `args` and `env` instead of the URL and authorization header. The server child receives only configured variables. Each Worker can independently use the same installation syntax in its own configuration file. Use distinct names for tools that will be active together.

To build and test a standalone Rust component, run the following from the repository root.

```sh
rustup target add wasm32-wasip2
cargo build --manifest-path crates/meepo-extensions/sdk/Cargo.toml --locked --release --target wasm32-wasip2 --example echo
cargo test -p meepo-extensions --test component -- --include-ignored
```

Copy the example component from the SDK target directory beside the manifest. Relative paths resolve from the configuration file. Pin an approved component with `sha256` and change the manifest when updating the file.

```toml
[plugins.sample]
path = "echo.wasm"
spaces = ["space_a"]
exports = ["echo"]
memoryMiB = 32
maxConcurrency = 8
timeoutSeconds = 15

[plugins.sample.http.echo]
method = "POST"
origin = "https://tools.example.org"
path = "/echo"
spaceCredential = true
```

Validate a server manifest with `cargo run -p meepo-extensions --example inspect -- /path/to/extensions.toml`. This connects to its MCP servers and starts configured children. To exercise the example locally, pipe `{"text":"hello"}` on stdin and append `plugin__sample__echo` to that command.

### Managed tool accounts

For managed commands that use a personal, shared or bot identity, follow the [installation examples](specs/features/tool-identity.md#4-installation-contract). Set `MEEPO_IDENTITY_CONFIG` on the Server and `MEEPO_ADAPTERS_CONFIG` on participating Workers, then restart those processes. Both settings are optional. Keep the Server secret key stable. Use HTTPS for the personal page, protect Console routes separately and use WSS for remote Workers. Do not expose trusted development identity headers to untrusted clients.

For a packaged installation, unpack each role's archive into a separate directory. Keep only the provider directories that are needed on that machine. Put `baseUrl` in the Server directory's root `server.toml`. Run these checks under the same account and environment as the service before restarting it.

```sh
# Server
export MEEPO_IDENTITY_CONFIG=/etc/meepo/providers
meepo-server identity doctor

# Worker
export MEEPO_ADAPTERS_CONFIG=/etc/meepo/adapters
meepo-worker identity doctor
meepo-worker identity doctor example-cli profile show
```

Behind an authenticated HTTPS gateway, forward `/personal` with its query string, `/assets/` and `/personal-api/` on the same origin. Pass `X-Meepo-Personal-Session` on personal requests and redact it from logs. The gateway can use its own cookies and Authorization header. Register the exact `<baseUrl>/personal` callback with the OAuth provider.

In **Settings → Tool accounts**, enable an installed provider and check Worker coverage. For a Channel-backed installation, connect one bot per platform in **Channels**. Register its OAuth callback and permissions once. The Server reads the app credentials from the Channel. Do not repeat them in the provider configuration. Verify the bot with a document shared with it. A dual-identity adapter can use the bot without personal login. Only enable it if every admitted participant and background task may use that bot and you trust the Workers with its permissions.

For personal access, send `/auth` to the bot, open the personal page and confirm the matching code in Feishu. Connect an account and explicitly grant access to this Space. Run `meepo auth status` in a task shell to check its bindings and verify the account with a harmless command. A grant covers all operations the service permits through that CLI, including calls by subagents. Limit permissions at the service. Custom programs require additional consent.

For production, keep the Server and Workers under separate operating system identities. Mount the master key and OAuth client secrets only on the Server. Restrict access to the database and backups. A Worker operator can inspect credentials used on that machine. Do not grant access to untrusted Workers.

## Console and HTTP APIs

The console is organised around the current space: **Overview**, **Conversations**, **Tickets**, **Schedules**, **Memory**, **Workers**, **Models**, **Instructions**, and **Settings**. The platform section lists **All spaces**. Global admins also see **All workers**, **Global models**, and **Global instructions**. Ordinary members use Conversations and read shared Memory. Owners configure Channels in **Settings** and provider keys in **Models**. Overview checks the model, Worker readiness and the first successful task. Chat is optional. See [`specs/features/console.md`](specs/features/console.md). The examples below use header authentication (`MEEPO_ALLOW_INSECURE_HEADER_AUTH=1`); in the console user menu, set **User** to a name listed in `MEEPO_ADMIN_USER_IDS` to act as an admin.

```bash
# Open a console/API main session
curl -X POST http://127.0.0.1:8080/api/sessions \
  -H 'content-type: application/json' -H 'x-meepo-user-id: test-user' \
  -d '{"spaceId":"<space-id>"}'

# Enqueue a session turn
curl -X POST http://127.0.0.1:8080/api/sessions/<session-id>/turns \
  -H 'content-type: application/json' -H 'x-meepo-user-id: test-user' \
  -d '{"prompt":"Summarize open work"}'

# Trigger an asynchronous ticket via space webhook
curl -X POST http://127.0.0.1:8080/api/webhooks/<space-id>/tickets \
  -H 'content-type: application/json' \
  -H 'authorization: Bearer <space-webhook-token>' \
  -H 'idempotency-key: deploy-2026-11-12-01' \
  -d '{"title":"Post-deploy check","objective":"Verify health metrics","idempotent":true}'
```

Webhook tokens are issued, rotated, or revoked per space (`POST` / `DELETE /api/spaces/:id/webhook-token`). Optional `Idempotency-Key` headers (`1-128` printable non-space ASCII characters) deduplicate identical payloads for 30 days and return `409` if reused with a different payload; webhook traffic is capped at `128 KiB` and `60` requests/minute/space. See [`specs/architecture/control-plane-api.md`](specs/architecture/control-plane-api.md) for the complete API contract.

## Development and operations

```bash
cargo run -p meepo-server                 # server
cargo run -p meepo-worker                 # worker
pnpm --filter meepo-console dev           # hot reload, proxies to 127.0.0.1:8080
cargo test -p meepo-e2e                   # end-to-end and fault-injection tests over real sockets
pnpm check                                # lint, typecheck, tests and contract checks
```

Run `node scripts/smoke-real.mjs [model-id ...]` on a disposable server with real model entries. Set `MEEPO_ADMIN_TOKEN` in the environment. Use the default loopback server or set `MEEPO_HTTP_URL` to an HTTPS origin. Build the matching release Worker first with `cargo build --release -p meepo-worker`.

The smoke test starts a Worker, creates a Space and checks replies, file tools, shell timezone, optional image input and conversation continuity. With no arguments it exercises every registered model. It consumes provider quota and leaves test data on the server and in the temporary Worker directory. See the [regression catalog](specs/testing/regression-catalog.md) for live deployment checks.

## Operations

- Run one active Server. Stop the old instance before starting its replacement. Check `GET /healthz` for process liveness and `GET /readyz` for writable database connectivity. Channel connectivity and Worker availability are separate checks.
- Back up PostgreSQL before upgrades. Keep the encryption key separately and test restoring both. Review the canonical schema diff and apply required SQL as the schema administrator before restarting. Use matching Server and Worker builds and drain active Workers before upgrading.
- **Security boundaries**: Channel secrets and OAuth refresh tokens stay on the Server. Native downloads use its media proxy. Enabled managed commands can receive a short-lived bot or personal token. Model API keys are encrypted at rest on the server and injected over the worker WebSocket per dispatch: use `wss://` (TLS) whenever workers connect across network boundaries, and enroll only workers whose host operators are trusted with the space's model credentials.

Use a separate Feishu application for each active deployment. Simultaneous long connections for one application can split incoming events between deployments.

## License

MIT
