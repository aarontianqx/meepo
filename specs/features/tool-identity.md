# Tool accounts and execution identity

> **Scope**: Determines whose external account a managed command uses. [Session retrieval](session-retrieval.md) governs access to chat and execution history. Neither permission implies the other.

## 1. Principals and grants

A verified IM request carries an immutable principal derived from the application and sender IDs. Display names, message bodies, mentions, the last author in a Session and Console membership cannot select a principal. Different senders in one thread queue separately. Child agents share the Run's principal and can only narrow its command permissions. Tickets, retries and scheduled work inherit the original delegation even when the creator has no cross-chat retrieval privileges. Replacing a scheduled objective binds the replacement to its editor. Console and webhook work without an IM principal can use only eligible shared operations.

A Provider ID identifies one deployment installation and its upstream account namespace. Keep it stable. Use a fresh ID when changing upstreams, OAuth clients or the meaning of an account ID. A Connection belongs to one principal or to a Space's shared account pool. Its unique key is the owner, installation and verified external ID. Reconnecting the same account replaces its credentials wherever that Connection is granted. Display labels are never used for selection.

One grant per Space, owner and installation selects a Connection and whether arbitrary execution is allowed. Saving credentials alone does not grant access. Space owners and operators manage shared accounts and enable providers within deployment limits. Personal grants apply to all trusted Workers in that Space, including future enrollments. Users must trust the host operators. A child process can read and copy the credential it receives. A command shim supports correct account selection, not OS isolation. Use separate hosts or OS principals for mutually untrusted workloads.

## 2. Resolution and revocation

1. On entering running state, pin each selected grant ID. Prefer the personal binding. Only the absence of any personal binding permits a shared selection. A revoked or deleted personal binding leaves an explicit denial of shared fallback. A shared grant requires separate opt-ins for read and write. It never permits arbitrary execution.
2. On each managed launch, validate Worker, Run, dispatch epoch, lease, deadline, installed provider, Space policy, role and current grant ID. A changed grant cannot switch the running operation to a new identity. Authorization errors, expired credentials and insufficient permissions never select an alternate account. A new Run resolves current grants.
3. The Server verifies upstream account IDs before saving. It encrypts credential bundles with its secret key and binds ciphertext to the Connection ID. Refresh starts within 60 seconds of expiry. Concurrent refreshes serialize per Connection and recheck identity, credential revision and execution authority. The Server keeps client secrets and refresh tokens. Only access fields needed by the integration belong in Worker delivery.
4. Replacing credentials, switching accounts, revoking, deleting and disabling invalidate affected grants. The Worker checks active managed processes on connection and about every three seconds while online. It stops processes with invalid grants, including jobs promoted from the foreground. Disconnected processes reconcile on reconnect. Process environments do not refresh in place. Revoke issued credentials upstream for immediate invalidation outside Meepo.
5. The dashboard reports up to 60 recent access decisions for the current principal or the managed Space. Decisions identify the command, installation, Worker, operation, outcome and time. They do not include arguments, command output or credential values. A decision records authorization, not upstream success.

## 3. Login and continuation

Send `/auth` in an admitted conversation. Opening the link does not sign anyone in. A deliberate browser action consumes the ten-minute link and sends a five-minute challenge to the original chat. Approve only if the codes match. The original sender can approve or reject on the card, or send `/auth confirm CODE` to the same bot. In a group, follow normal mention rules. The initiating browser alone holds the proof needed to redeem the decision once. A one-hour session is scoped to the originating Space, with live channel admission checks. Login and OAuth state expire on Server restart. External OAuth uses a browser-bound, single-use ten-minute state and PKCE S256. It does not sign anyone into Meepo.

A missing grant can be incidental. Only when it actually blocks a request should the main agent call `meepo auth wait PROVIDER` after `AUTH_REQUIRED`, explain unfinished work and end the turn. One request can wait for one provider. A successful terminal Run releases its slot. The Server attempts one invitation and checks for the grant for 30 minutes from the miss. If the invitation is lost, use `/auth`. After approval, the Server atomically consumes the wait and queues one continuation in the same Session with the original principal and retrieval ceiling. Check previous results before repeating side effects. The continuation itself cannot arm another wait.

A newer Run in the Session, Stop, closure, expiration, failure or cancellation prevents automatic resumption. The personal page can cancel all of the sender's pending requests in the Space. Background work and subagents cannot arm waits. Missing authorization must be reported to the caller.

## 4. Installation contract

The Server reads `MEEPO_IDENTITY_CONFIG` and each Worker reads its own `MEEPO_ADAPTERS_CONFIG` at startup. Both are optional TOML files. Deploy config edits with a restart. Space policy and account edits take effect live. Never commit installation secrets.

```toml
# Server
baseUrl = "https://assistant.example.com"
[providers.example]
name = "Example service"
verifyUrl = "https://api.example.com/me"
account = "/id"
label = "/name"
allowExec = false
spaces = []
```

The base URL is the origin serving the personal page. Use HTTPS for the page and all provider endpoints. HTTP is accepted only for loopback tests. An empty Space list allows all Spaces to opt in. Verification uses GET with a Bearer token or the token in a configured `header`. The account and label are JSON pointers to strings or numbers. Optional `fields` maps additional Worker field names to response pointers. The access token field is always `token`. An optional `plugin` instead supplies a Wasm `verify` export taking `{token}` and returning the verification document. Use the deployment's extension component format and restrict outbound HTTP to the verification service. Never echo the token in account metadata.

```toml
# Optional OAuth installation instead of manual token input
[providers.example.oauth]
clientId = "example-client"
secretEnv = "EXAMPLE_OAUTH_SECRET"
authorizeUrl = "https://id.example.com/authorize"
tokenUrl = "https://id.example.com/token"
scope = "profile"
json = false
```

Register the exact redirect `<baseUrl>/personal`. The token endpoint receives form fields or JSON when `json = true`. It returns `access_token`, integer `expires_in` in seconds and optionally a rotating `refresh_token`. Request the provider's offline scope if required. OAuth also supplies `client_id` to adapters. Shared connections use verified static tokens.

```toml
# Worker
[adapters.example-cli]
provider = "example"
program = "/opt/tools/example-cli"
env.EXAMPLE_TOKEN = "token"
constants.EXAMPLE_MODE = "user"
unset = ["EXAMPLE_DEFAULT_ACCOUNT"]
deny = [["login"], ["config"]]
local = [["--help"]]
read = [["profile", "show"]]
write = [["issue", "create"]]

# Optional, requires deployment, Space and personal consent
[executors.example]
EXAMPLE_TOKEN = "token"
```

The adapter name becomes a command in the Worker-managed PATH. The executable must be an absolute path to the real program. Map process environment names to verified fields, remove alternate credential sources with `unset` and reserve constants for non-secret values. Argument vectors match exact leading words. Deny wins, then write, local and read. Local commands bypass credential resolution and must be limited to offline operations. Unclassified commands fail closed. A Worker Wasm `plugin` with no HTTP permissions can classify `{args}` after deny rules and return `{operation}` with `read`, `write` or `local`. Use this for flags or subcommands whose effects cannot be decided from a prefix.

For a CLI supporting external user credentials, map the application ID and user access token together and require user-only operation. For example, an OAuth-backed `lark-cli` adapter can map `LARKSUITE_CLI_APP_ID` to `client_id` and `LARKSUITE_CLI_USER_ACCESS_TOKEN` to `token`, set `LARKSUITE_CLI_STRICT_MODE` to `user` and remove inherited app secrets and tenant tokens. Allow only reviewed subcommands. Test with a clean CLI profile. Do not use the channel's bot secret.

Arbitrary execution uses `meepo auth exec PROVIDER -- PROGRAM [ARG...]` and the separate executor mapping. It is disabled by default. Read-only roles cannot use it or managed writes. No managed launch may prompt for a token in chat.

## 5. Current Implementation Notes

Different bot applications have separate principal namespaces. There is no implicit cross-application linking. Personal browser state is tab-local. OAuth enrollment is personal only. Adapters apply to task shell command lookup. An unmanaged executable, an absolute path or another machine's environment is outside this mechanism.
