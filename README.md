# MEEPO

**M**ulti-worker **E**xecution **E**ngine for **P**roject-isolated **O**rchestration.

Meepo connects instant-messaging conversations (currently Feishu) and external triggers to distributed, self-hosted agent workers. The control-plane server owns spaces, curated memory, session transcripts, tickets, and schedules; workers execute agents and tools inside isolated per-task directories; the web console manages configuration and observes live execution.

For full architecture and behavioral specifications, start at [`specs/README.md`](specs/README.md).

## Local setup

Requires [rustup](https://rustup.rs/) (the compiler pinned in `rust-toolchain.toml` installs itself on first use), Node.js 22+ and pnpm 11+ (the console, Moon and the spec checks). `cargo install cargo-deny --locked` enables the dependency audit (`cargo deny check`). SQLite is embedded; no external database server or container is required.

```bash
pnpm install
pnpm check      # Rust fmt + clippy + tests, console lint/typecheck, spec hygiene, generated-contract freshness
pnpm build      # builds the console bundle (apps/meepo-console/dist)
```

The Rust workspace under `crates/` holds the server and the worker (`meepo-server`, `meepo-worker` and the crates they are built from); `apps/meepo-console` is the web console. The wire contracts are defined once in `meepo-protocol`; after changing one, run `pnpm gen:types` and commit `packages/protocol/src/generated/`. `apps/meepo-server`, `apps/meepo-worker` and `packages/sdk` are the frozen TypeScript predecessors, kept as a behavioral reference until cutover (see [Moving from the TypeScript stack](#moving-from-the-typescript-stack)).

## Run it

### 1. Start the server

```bash
export MEEPO_SECRET_KEY=$(openssl rand -hex 32)   # keep it with the database backups
export MEEPO_ADMIN_TOKEN=<admin-token>
MEEPO_CONSOLE_DIST=apps/meepo-console/dist cargo run --release -p meepo-server
```

| Variable                             | Meaning                                                                                                                                       |
| ------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- |
| `MEEPO_SECRET_KEY` (required)        | 64 hex characters; encrypts provider and channel secrets stored in the database                                                               |
| `MEEPO_DB`                           | SQLite file (default `meepo.db`)                                                                                                              |
| `MEEPO_LISTEN`                       | `host:port` to listen on (default `127.0.0.1:8080`); expose it only behind a trusted network or an authenticating reverse proxy               |
| `MEEPO_ADMIN_TOKEN`                  | Bearer token that identifies the platform admin                                                                                               |
| `MEEPO_ALLOW_INSECURE_HEADER_AUTH=1` | Trust `x-meepo-user-id` / `x-meepo-user-name` as the caller's identity (default user `dev-user`); trusted networks and local development only |
| `MEEPO_ADMIN_USER_IDS`               | Comma-separated user ids that are global admins (they manage **Models** and **Channels**, never private spaces)                               |
| `MEEPO_CONSOLE_DIST`                 | Built console directory, served at `/`                                                                                                        |
| `MEEPO_FEISHU_BASE_URL`              | Another Feishu/Lark OpenAPI host (a Lark tenant, or a fake for tests)                                                                         |

Losing or changing `MEEPO_SECRET_KEY` makes the stored keys unreadable: affected runs fail with `credentials_unreadable`. Replace header authentication with verified edge SSO before exposing the server to untrusted networks.

Everything else is configured through the console, or its REST API with `Authorization: Bearer <admin-token>`. Keys are sent once and are never returned or logged:

```bash
# A provider holds the endpoint and the key; `kind` is openai, openai_resp, anthropic or gemini.
curl -X PUT $SERVER/api/providers -H "Authorization: Bearer $ADMIN" -H 'content-type: application/json' \
  -d '{"id":"anthropic","name":"Anthropic","kind":"anthropic","baseUrl":"https://api.anthropic.com","apiKey":"..."}'
# A model entry holds the capabilities; omitted ones are suggested from the model name.
curl -X PUT $SERVER/api/models -H "Authorization: Bearer $ADMIN" -H 'content-type: application/json' \
  -d '{"id":"sonnet","providerId":"anthropic","model":"claude-sonnet-4-5","imageInput":true}'
```

The first model registered is the default for spaces that choose none (`PUT /api/spaces/{id}/model` picks one, optionally with a `thinkingLevel`). A space without a model fails its runs with `no_model_configured`.

### 2. Create a space and enroll a worker

Open the console (`http://127.0.0.1:8080`), create a space (the creator becomes its `owner`), and issue an enrollment token from the space detail page. Token plaintext is displayed once.

```bash
MEEPO_SERVER_URL=ws://127.0.0.1:8080 MEEPO_WORKER_TOKEN=<issued-token> cargo run --release -p meepo-worker
```

The first enrolled worker to register for an unbound space becomes its default `boundWorkerId`. Each worker generates its stable identity at `<dataDir>/worker-id`; preserve that file across restarts, because an enrollment token binds permanently to the first worker id that uses it. Explicitly rebinding a space interrupts active main sessions and migrates their queued turns to the new worker, while existing thread sessions remain pinned to their original worker.

### 3. Connect Feishu

As a global admin, register a Feishu channel in **Channels** with its `appId`, `appSecret`, and target `spaceId`; the server picks it up within 10 seconds. Bind allowed group `chat_id`s from the space detail page or channel editor. An empty private-chat `allowedOpenIds` list admits any user able to message the bot. The server dials out to Feishu, so it needs no public URL.

In the Feishu Developer Console:

1. Enable the Bot capability.
2. Grant message receive/read/send/reply, image resource download, and CardKit create/update permissions, plus contact read (`contact:user.base:readonly`) so speakers appear by display name instead of `open_id`, then publish a version.
3. Configure event delivery via **Long Connection** (WebSocket) for `im.message.receive_v1` and card action callback `card.action.trigger`. Run exactly one long-connection consumer per Feishu app: Feishu delivers each event to only one of several connections, so a second consumer (another bot gateway on the same app) makes Meepo lose events at random.

In a bound group, mentioning `@bot` in the main stream opens a dedicated thread session; subsequent replies inside an engaged thread require no mention, while replying to a main-stream message with `@bot` continues the group's main session. `/new` resets a private-chat or group-main session (group `/new` requires `@bot`). Use the streaming card's **停止** button or the console's **Stop** action to interrupt an active run.

## Worker configuration

A worker reads its configuration from the environment and from `~/.meepo/worker.toml` (override the path with `MEEPO_WORKER_CONFIG`; `.json` is also supported). The environment wins over the file. Protect files containing MCP credentials with mode `0600`.

```toml
serverUrl = "ws://127.0.0.1:8080"
enrollmentToken = "<issued-token>"
dataDir = "/home/you/.meepo/worker"
skillsDir = "~/.agents/skills"
maxSlots = 4
tags = ["linux", "dev"]
sessionTtlMs = 3600000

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

| Environment variable                                                                 | File key                                                       | Default             |
| ------------------------------------------------------------------------------------ | -------------------------------------------------------------- | ------------------- |
| `MEEPO_SERVER_URL` (required)                                                        | `serverUrl`                                                    | -                   |
| `MEEPO_WORKER_TOKEN` (required)                                                      | `enrollmentToken`                                              | -                   |
| `MEEPO_WORKER_DIR`                                                                   | `dataDir`                                                      | `meepo-worker-data` |
| `MEEPO_SKILLS_DIR`                                                                   | `skillsDir` (a leading `~` is expanded)                        | `<dataDir>/skills`  |
| `MEEPO_MAX_SLOTS` (`1-128`)                                                          | `maxSlots`                                                     | `4`                 |
| `MEEPO_TAGS` (comma-separated)                                                       | `tags`                                                         | none                |
| `MEEPO_SESSION_TTL_MS` (at least `1000`)                                             | `sessionTtlMs`                                                 | one hour            |
| `MEEPO_THINKING_LEVEL` (`low`, `high`, `max`)                                        | `[modelDefaults] thinkingLevel`                                | the model's own     |
| `MEEPO_PROJECT_INSTRUCTION_FILE_BYTES` / `_TOTAL_BYTES` (project `AGENTS.md` limits) | `projectInstructionFileBytes` / `projectInstructionTotalBytes` | `16384` / `32768`   |

`MEEPO_MODEL=echo` swaps the model for a model-free echo, for smoke tests.

- **Hot reload**: Editing `mcp` or `modelDefaults` reloads atomically for subsequent tickets and cold-started sessions; failed reloads retain the previous generation. Warm sessions keep their existing model and MCP tool leases until evicted or closed. Connection, identity, paths, tags, TTL, and slot capacity require a worker restart.
- **Local environment and retention**: Cold starts read skill frontmatter from the skills directory (default `<dataDir>/skills`, so personal `~/.agents` skills are not shared with chats unless you point it there). Task directories live at `<dataDir>/sessions/<sessionId>` and `<dataDir>/tickets/<ticketId>/attempt-N`; they are never reclaimed automatically, except that a session's directory (with its downloaded images under `attachments/`) is deleted when the session is closed. Each session's conversation journal (the exact context sent to the model, including reasoning) is appended under `<dataDir>/journals/<sessionId>.jsonl` and is not reclaimed automatically; keep it with the data directory when moving a worker. A session that moves to another worker, or whose journal is lost, continues with the context rebuilt from the server transcript. Oversized tool outputs are saved locally under `<taskDir>/.tool-output/` (`0600`) with a bounded preview sent to the model and server journal.

## Console and HTTP APIs

The console is organised around the current space: **Overview**, **Conversations**, **Tickets**, **Schedules**, **Memory**, **Workers**, and **Settings**, plus platform-level **All spaces** and **All workers**, and **Models** and **Channels** for global admins. A first-run checklist on Overview walks through connecting a worker and a chat. See [`specs/features/console.md`](specs/features/console.md). The examples below use header authentication (`MEEPO_ALLOW_INSECURE_HEADER_AUTH=1`); in the console user menu, set **User** to a name listed in `MEEPO_ADMIN_USER_IDS` to act as an admin.

```bash
# Open a console/API main session
curl -X POST http://127.0.0.1:8080/api/sessions \
  -H 'content-type: application/json' -H 'x-meepo-user-id: aaron' \
  -d '{"spaceId":"<space-id>"}'

# Enqueue a session turn
curl -X POST http://127.0.0.1:8080/api/sessions/<session-id>/turns \
  -H 'content-type: application/json' -H 'x-meepo-user-id: aaron' \
  -d '{"prompt":"Summarize open work","delivery":"wait"}'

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
pnpm --filter meepo-console dev           # console with hot reload
cargo test -p meepo-e2e                   # end-to-end and fault-injection tests over real sockets
pnpm check                                # everything CI runs
```

`scripts/smoke-real.mjs` drives a running server and a release worker through five turns (plain reply, file tools, shell timezone, image input, journal continuity) for every registered model. Real-deployment regression cases are listed in [`specs/testing/regression-catalog.md`](specs/testing/regression-catalog.md).

- **Single control-plane instance**: Embedded SQLite and per-channel Feishu WebSocket connections assume a single `meepo-server` process. Back up SQLite with the SQLite backup API, or after stopping the server (copying WAL files safely).
- **Upgrades**: SQLite schema migrations apply automatically on startup without wiping data; always back up the database before upgrading. Server and worker must speak the same wire protocol version; a mismatched worker is rejected at registration, so upgrade both together.
- **Security boundaries**: Channel secrets and tenant tokens never leave `meepo-server` (Feishu images are proxied through the server's authorized media endpoint). Model API keys are encrypted at rest on the server and injected over the worker WebSocket per dispatch: use `wss://` (TLS) whenever workers connect across network boundaries, and enroll only workers whose host operators are trusted with the space's model credentials.

### Moving from the TypeScript stack

The Rust stack starts on a fresh data directory and database; sessions, transcripts and journals are not migrated. Only configuration and memory can be copied, with `scripts/import-from-ts.mjs`:

1. Back up the old database and tag the last TypeScript build (`git tag legacy-ts-final`); the tag stays until the stability period after the cutover ends.
2. Run the whole regression catalog against a staging deployment that uses a **separate Feishu test app**: one Feishu application delivers its events to one long connection, so the old and the new stack must never hold the same application at the same time.
3. Stop the old stack. Start the Rust server and workers on the new data directory with `MEEPO_SECRET_KEY` and `MEEPO_ADMIN_TOKEN`.
4. Copy configuration and memory. Both servers must allow header identity (`MEEPO_ALLOW_INSECURE_HEADER_AUTH=1`) for the duration, on a trusted network, because private spaces are visible to their members only. Put the secrets the old API never returns into a file:

   ```bash
   # secrets.json: { "providers": { "<providerId>": "<apiKey>" }, "channels": { "<channelId>": "<appSecret>" } }
   node scripts/import-from-ts.mjs --from http://old:8780 --from-admin-token <old-admin-token> \
     --to http://new:8080 --to-admin-token <new-admin-token> --users alice,bob \
     --secrets secrets.json --map-out space-map.json --dry-run   # drop --dry-run to write
   ```

   It imports providers, models, global instructions, each listed user's own spaces (settings, model, members), their memory entries, and channels whose secret is given. It stops before writing anything when a provider's key is missing. Enrollment and webhook tokens are stored only as hashes: issue new ones and restart the workers with them. Then restart the new server without header identity.

5. Smoke-test on the real Feishu application. To roll back, stop the new stack first, then start the old one on its old data directory; data created on the new stack does not flow back.
6. After the stability period, delete `apps/meepo-server`, `apps/meepo-worker` and `packages/sdk` in one commit, and switch `packages/core` and `packages/protocol` to the generated types.

## License

MIT
