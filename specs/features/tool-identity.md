# Tool accounts and execution identity

> **Scope**: Determines whose external account a managed command uses. [Session retrieval](session-retrieval.md) governs access to chat and execution history. Neither permission implies the other.

## 1. Principals and grants

Each admitted IM sender resolves by the trusted platform and application issuer plus the sender ID. A new pair gets a fresh opaque principal. A preverified mapping can identify the same human through another issuer. A disabled pair remains reserved. Store the verification source, time and generation. A change of subject, issuer, principal or activation state renews that generation. Personal invitations, browser sessions, interactive requests, relays and scheduled delegations retain their original generation. Check it again before completing login, accessing a dashboard, changing grants, authorizing a managed process or reading message history. A new association cannot revive an older delegation.

A verified IM request carries the resolved principal. Display names, message bodies, mentions, the last author in a Session and Console membership cannot select a principal. Different senders in one thread queue separately. Subagents share the Run's principal. Roles limit tool availability and guide behavior. Every available managed command uses the same account rules across roles. Tickets, retries and scheduled work inherit the original delegation even when the creator has no cross-chat retrieval privileges. Replacing a scheduled objective binds the replacement to its editor. Verified Console work uses the same personal selection as linked chat work. Service work can use eligible shared accounts and enabled application identities.

Session mail preserves the initiating principal through relays. It conveys neither the sender's history permissions nor an interactive authorization prompt. Delegated work cannot switch to shared credentials on missing personal access. A team transfer removes personal delegation for subsequent firings. Application access remains a separate Space decision.

A Provider ID identifies one deployment installation and its upstream account namespace. Keep it stable. Use a fresh ID when changing upstreams, independently configured OAuth clients or the meaning of an account ID. A Connection belongs to one principal or to a Space's shared account pool. A new connection has its own ID even when another connection has the same verified external ID. Token submission and OAuth initiation accept an optional `replace` connection ID. For OAuth, bind that choice to the single-use challenge. Replacement requires the same owner, installation and verified account. It rotates only the grants pointing to that connection, across all Spaces that use it. A stale or mismatched selection fails without altering any grant. Display labels are never used for selection.

One grant per Space, owner and installation selects a Connection and whether arbitrary execution is allowed. Saving credentials alone does not grant access. Space owners manage shared accounts and enable providers within deployment limits. Personal grants apply to all trusted Workers in that Space, including future enrollments. Users must trust the host operators. A child process can read and copy the credential it receives. A command shim supports correct account selection, not OS isolation. Use separate hosts or OS principals for mutually untrusted workloads.

### Channel applications

A Channel-backed provider uses the Space’s single application for the declared platform. Enabling it authorizes bot access for all admitted participants, including non-members, and background work in that Space. A request on another platform can use that bot without changing the original delivery destination. The upstream service decides what the bot can access, which may include resources outside the requesting chat. This does not create a personal identity or extend native retrieval grants.

A task retains its origin, not a copy of app credentials. At Run start pin the current Channel and application ID per platform. For each application launch verify the lease, Worker, dispatch epoch, provider configuration, Space policy, current application and continued membership of the originating Channel in this Space. Reject isolated publication, missing channels and mid-Run app changes. The Server uses the live Channel connection to obtain a short-lived application token and checks authority again before returning it with the app ID. Changing app credentials reconnects the Channel. The next Run of an existing task uses the current app. A resource or destination inaccessible to that app is an error. Never replay a write merely because a token expired.

Personal OAuth uses the same Channel credentials. Bind the browser flow to the app and check it again on callback. Save the issuing client ID with the account. Reject use or renewal under a different app. Rotating a secret for the same app preserves personal grants. Withdrawing personal consent does not disable the bot, and an explicit personal invocation never falls back to the bot. A running process cannot refresh its environment. Application process checks also reject a disabled provider, a changed application or loss of the Worker’s enrollment.

## 2. Resolution and revocation

1. For account-backed operations, pin each selected grant ID on entering running state. Prefer the personal binding. Only the absence of any personal binding permits a shared selection. A revoked or deleted personal binding leaves an explicit denial of shared fallback. A shared grant requires a Space opt-in and a verified static account. Its upstream permissions apply to the whole command. By default `automationOnly` limits it to source deliveries, scheduled work and authorized service work without an IM principal. A manager can broaden the audience by clearing that restriction. An IM request with an existing personal selection cannot fall back to shared credentials. Custom execution additionally requires deployment support, Space permission and the selected grant’s explicit execution flag. Channel OAuth connections are never shared.
2. On each managed launch, validate Worker, Run, dispatch epoch, lease, deadline, installed provider, Space policy and current grant ID. A changed grant cannot switch the running operation to a new identity. Authorization errors, expired credentials and insufficient permissions never select an alternate account. A new Run resolves current grants.
3. The Server verifies upstream account IDs before saving. It encrypts credential bundles with its secret key and binds ciphertext to the Connection ID. Refresh starts within 60 seconds of expiry. Concurrent refreshes serialize per Connection and recheck identity, credential revision and execution authority. The Server keeps client secrets and refresh tokens. Only access fields needed by the integration belong in Worker delivery.
4. Replacing credentials, switching accounts, revoking, deleting and disabling invalidate affected grants. The Worker checks active managed processes on connection and about every three seconds while online. It stops processes with invalid grants, including jobs promoted from the foreground. Disconnected processes reconcile on reconnect. Process environments do not refresh in place. Revoke issued credentials upstream for immediate invalidation outside Meepo.
5. The dashboard reports up to 60 recent access decisions for the current principal or the managed Space. Decisions identify the command, installation, Worker, operation, outcome and time. They do not include arguments, command output or credential values. A decision records credential authorization. The upstream service decides whether each action succeeds.

Use `meepo auth status [PROVIDER|COMMAND]` in a task shell to inspect bindings. It returns `accounts` with provider IDs, command names, a personal, shared, missing or unavailable binding and the effective custom execution switch. Dual-identity adapters also report an independent `application` status. Availability describes the binding, without contacting the upstream service. The command checks the same Run and grant pins as a launch without opening credentials, testing upstream permissions, recording usage, clearing pending requests or triggering a wait. Omit account labels and upstream IDs to avoid disclosing personal information in group tasks.

## 3. Login and continuation

Send `/auth` in an admitted conversation. Opening the link does not sign anyone in. A deliberate browser action consumes the ten-minute link and sends a five-minute challenge to the original chat. Approve only if the codes match. The original sender can approve or reject on the card, or send `/auth confirm CODE` to the same bot. In a group, follow normal mention rules. The initiating browser alone holds the proof needed to redeem the decision once. A one-hour session is scoped to the originating Space, with live channel admission checks. Login and OAuth state expire on Server restart. Consuming an invitation retires its link. Approval by either route and rejection retire the confirmation controls and code. Expiry retires unused controls. Card replacement is asynchronous and retries transient failures with the same update identity. The Server enforces consumption and expiration even if an old card remains visible.

Linking a chat identity to a federated login requires an active personal session from a direct chat, the same signed-in Console principal and a second approval in that chat. The confirmation expires after five minutes or when the personal session ends, whichever comes first. Bind it to the browser, both identity generations and the requested operation. Only the original browser can finish it once.

Move a single unambiguous chat alias, its ordinary memberships, credential instances and grant selections in one transaction. Rotate identity, membership and grant generations. Reject overlapping grants or memberships, protected roles, pending work, suspended identities and competing aliases. Leave conflicting records unchanged for administrator review. Disconnecting retires the chat alias and invalidates its generation. The Console account and its credentials remain. An owner linking a sender for Space retrieval never substitutes for these proofs.

External OAuth uses a browser-bound, single-use ten-minute state and PKCE S256. It does not sign anyone into Meepo.

A missing grant can be incidental. Only when it actually blocks a request should the main agent call `meepo auth wait PROVIDER` after `AUTH_REQUIRED`, explain unfinished work and end the turn. One request can wait for one provider. A successful terminal Run releases its slot. The Server attempts one invitation and checks for the grant for 30 minutes from the miss. If the invitation is lost, use `/auth`. After approval, the Server atomically consumes the wait and queues one continuation in the same Session with the original principal and retrieval ceiling. Check previous results before repeating side effects. The continuation itself cannot arm another wait.

A newer Run in the Session, Stop, closure, expiration, failure or cancellation prevents automatic resumption. The personal page can cancel all of the sender's pending requests in the Space. Background work and subagents cannot arm waits. Missing authorization must be reported to the caller.

## 4. Installation contract

The Server reads `MEEPO_IDENTITY_CONFIG` and each Worker reads its own `MEEPO_ADAPTERS_CONFIG` at startup. Each path may name a single TOML file or an installation directory. Both settings are optional. In directory mode the Server reads `server.toml` and the Worker reads `worker.toml`, at the root and in its immediate non-hidden child directories. Each role ignores the other role's files. Resolve component paths relative to the file declaring them. Reject empty directories for the selected role, repeated provider IDs, repeated command or executor names and multiple base URLs. The Server requires one base URL across all files. Keep the origin in the root configuration so that installing a provider does not change it.

Check the effective daemon environment with `meepo-server identity doctor` and `meepo-worker identity doctor`. These commands validate files and components locally, list installations and exit without connecting to a Server or using an account. Append a command and arguments to the Worker diagnostic to check identity settings without executing the program. Deploy config edits with a restart. Space policy and account edits take effect live. Never commit installation secrets.

```toml
# Server
baseUrl = "https://assistant.example.com"
[providers.example]
name = "Example service"
description = "Use your account for projects and issues."
verifyUrl = "https://api.example.com/me"
account = "/id"
label = "/name"
allowExec = false
spaces = []
```

Optional `description` is plain text shown in the account picker. The base URL is the origin serving the personal page. Use HTTPS for the page and all provider endpoints. HTTP is accepted only for loopback tests. An empty Space list allows all Spaces to opt in. Verification uses a Bearer token or the token in a configured `header`. The default `verifyMethod = "GET"` sends no body. `verifyMethod = "POST"` sends an empty JSON object for identity RPCs. The account and label are JSON pointers to strings or numbers. Optional `fields` maps additional Worker field names to response pointers. The access token field is always `token`. An optional `plugin` instead supplies a Wasm `verify` export taking `{token}` and returning the verification document. Use the deployment's extension component format and restrict outbound HTTP to the verification service. Never echo the token in account metadata.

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

For standalone OAuth use exactly one of `clientId` or `clientIdEnv` (an environment variable name) and set `secretEnv`. For Channel credentials set `channel = "feishu"` on the provider, keep the OAuth endpoints and scopes, and omit all three client settings. Only the Server needs the application secret. Register the exact redirect `<baseUrl>/personal`. The token endpoint receives form fields or JSON when `json = true`. It returns `access_token`, integer `expires_in` in seconds and optionally a rotating `refresh_token`. Request the provider's offline scope if required. OAuth also supplies `client_id` to adapters. Shared connections use verified static tokens.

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
blockedOptions = ["--token", "--profile"]

# Optional, requires deployment, Space and personal consent
[executors.example]
EXAMPLE_TOKEN = "token"
```

The adapter name becomes a command in the Worker-managed PATH. Omit `program` to resolve the adapter name on the daemon PATH before installing task shims. Only absolute PATH entries are eligible. An explicit program must be an absolute executable path. A missing command or a reference to the Worker executable fails startup. Task shells mask the inherited values of mapped and unset variables. Managed launches remove the named keys before applying the selected account. Map process environment names to verified fields, remove alternate credential sources with `unset` and reserve constants for non-secret values. No command catalog is required. An adapter may reserve identity-management prefixes with `deny`, and credential or account override flags with `blockedOptions`. Options match individual arguments, their `=value` forms and attached values on single-letter flags. Denials take precedence over optional offline `local` prefixes. Both prefix lists match exact leading arguments. Keep offline exceptions limited to commands that cannot perform account operations. All other invocations use the granted identity, including commands introduced by later CLI versions. The service enforces permissions. Use a service account with appropriate upstream restrictions when sharing access.

An optional `application` table adds a second environment mapping. Its selector accepts `--option value` and `--option=value` before a literal `--`. Omission uses the application. The personal value uses the base mapping. Reject unknown or repeated values. Remove keys from both mappings before launch. Application constants override base constants. Pass the original arguments to the CLI. Choose tools that support strict identity selection and verify with a clean profile.

```toml
[adapters.lark-cli]
provider = "example"
env.LARKSUITE_CLI_APP_ID = "client_id"
env.LARKSUITE_CLI_USER_ACCESS_TOKEN = "token"
constants.LARKSUITE_CLI_DEFAULT_AS = "user"
constants.LARKSUITE_CLI_STRICT_MODE = "user"
unset = ["LARK_APP_ID", "LARK_APP_SECRET", "LARKSUITE_CLI_APP_SECRET", "LARKSUITE_CLI_PROFILE"]
deny = [["auth"], ["profile"], ["config"]]
blockedOptions = ["--app-id", "--app-secret", "--access-token", "--profile", "--config", "--base-url"]
local = [["--help"], ["-h"], ["--version"], ["help"], ["schema"], ["skills"]]

[adapters.lark-cli.application]
option = "--as"
applicationValue = "bot"
personalValue = "user"
env.LARKSUITE_CLI_APP_ID = "client_id"
env.LARKSUITE_CLI_TENANT_ACCESS_TOKEN = "token"
constants.LARKSUITE_CLI_DEFAULT_AS = "bot"
constants.LARKSUITE_CLI_STRICT_MODE = "bot"
```

In this configuration `lark-cli` and `lark-cli ... --as bot` receive the bot token. Only `--as user` selects the personal authorization flow. A bot failure never prompts for a personal grant.

Arbitrary execution uses `meepo auth exec PROVIDER -- PROGRAM [ARG...]` and the separate executor mapping. It is disabled by default. It requires explicit deployment, Space and individual consent. No managed launch may prompt for a token in chat.

## 5. Current Implementation Notes

Bot applications have separate sender namespaces. Cross-application mappings require verified provisioning. Personal browser state is tab-local. OAuth enrollment is personal only. Adapters apply to task shell command lookup. An unmanaged executable, an absolute path or another machine's environment is outside this mechanism.
