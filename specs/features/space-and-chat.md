# Feature: Space and Chat Mapping

> **Scope**: Defines the multi-tenant `Space → Channel → Window` hierarchy, inbound chat-to-space routing rules, authorization roles, worker enrollment and binding semantics, and space configuration defaults.

## 1. Hierarchy: Space, Channel, and Window

Meepo separates **tenant domain boundaries** from **IM bot applications** and **conversation windows**:

```text
[Space: payment-team]  (memory, model ref, instructions, boundWorkerId, requiredTags)
  ├── Channel: payment-feishu-bot  (type='feishu', appId, appSecret, allowedOpenIds, boundChatIds)
  │     ├── Window: p2p chat with Alice          ──► Main Session
  │     ├── Window: group main stream           ──► Main Session
  │     └── Window: one topic in that group     ──► Thread Session
  ├── Internal Window: recurring work           ──► Main Session
  └── Channel: (future Slack / Telegram bot)     ──► Windows sharing the same Space memory & workers
```

- **Space**: A user-defined business or personal boundary (a private assistant, a project team, or a support domain). Context, curated memory, transcripts, tickets, and schedules are strictly isolated per Space and never cross space boundaries. Meepo defines no separate "Assistant Persona" database entity — bot persona and domain conventions live in the Space's description, instructions, and curated Memory entries.
- **Channel**: One IM bot application (`{ id, type, name, appId, appSecret, spaceId, allowedOpenIds, boundChatIds }`) registered in the global `ChannelRegistry` and assigned to **exactly one Space**: every window of the Channel (all of its bound groups and all of its private chats) routes to that Space, so sending two groups of the same bot to different Spaces requires two bot applications. A Space can connect multiple platforms with at most one Channel per platform. Each Channel has its own event connection and deduplication namespace (`channelId`). This gives background and cross-platform work one unambiguous application per platform. See [tool identity](tool-identity.md) for execution authority. Outbound `im_send` calls may address any `chat_id` listed in `boundChatIds` of the session's channel.
- **Window**: A [stable Space address](../architecture/domain-model.md#window) for an internal conversation or one IM stream. Every window routed through a Space's channels shares that Space's memory index, model selection, and enrolled worker pool, while receiving source-window metadata (`chatLabel`) so the agent can adapt tone and context appropriately.

_Rationale: Modeling `Channel` between `Space` and `Window` decouples bot credentials from group chats — two bots in the same IM group can belong to different Spaces and be gated independently via `(channelId, chatId)`, while private chats resolve deterministically through their receiving Channel's `spaceId` without requiring per-user pre-binding._

## 2. Window Routing and Trusted Conversation Boundary

1. **Private chats (`p2p`)**: Route automatically to the receiving Channel's `spaceId`. If `channel.allowedOpenIds` is non-empty, only listed user `open_id`s are answered; an empty allowlist (`[]`) admits any user permitted by the IM platform to message the bot.
2. **Group chats (`group`)**: Route to `channel.spaceId` **only** when `chat_id` appears in `channel.boundChatIds` (managed by Space managers via `PUT /api/spaces/:id/channels/:channelId/chats`). The only exception to silent rejection in an unbound group is a directed activation command.

   **Group activation**. A verified user mentions the bot followed by exactly `/activate` in the target group. The [command rules](interactive-session.md#2-inbound-decision-chain) accept plain text and simple rich-text posts, including topic posts. The group comes exclusively from the platform event. The command has no target argument and creates no Session or Run. The Channel's current app and Space must match the receiving route. In one transaction check the inbox fence, consume the message id, and look up the sender by Channel and open id. Require a live identity link to an owner or operator in the stored Space. An ordinary member, a matching name or a group admin role alone cannot activate a group. First message the bot privately or in an existing group so the owner can verify and link the identity in **Members**.

   Append the group to the current bindings once, preserving concurrent additions and existing retrieval sources. Creation of the group's search source commits with the binding. A retry can acknowledge an existing binding but cannot reinstate a removed group or turn an earlier denial into a grant. Reply with the group access implications on success or setup guidance on denial. Subsequent group messages use the current registry without waiting for connection refresh. `ChannelRegistry` is the sole routing authority; `space.boundChatIds` is a read-only display union across the space's channels.

3. **Conversation vs. administration boundary**: Binding a chat window trusts its admitted participants as a whole — anyone in a bound group (via `@bot` or an engaged thread) or allowed private chat may converse with the bot and exercise the enrolled worker's full tool set (local shell/files, MCP servers, and agent-driven `memory_write`, `schedule_followup`, and `create_background_task`) without Console access. [Session retrieval](session-retrieval.md) has its own per-sender scope. The Space is the trust boundary, not the Channel: every Channel of a Space shares its memory, model, main worker, and tool permissions, and `allowedOpenIds` / `boundChatIds` only decide who may reach the Space. Bind only groups whose members are trusted with that worker host's environment, keep audiences of different trust in different Spaces, and prefer dedicated unprivileged workers for broader groups. Conversely, configuring a Space, editing Memory directly in the Console, managing bindings/tokens, or cancelling tickets requires Space management access.

## 3. Roles, Worker Enrollment, and Space Binding

### Authorization Roles

Meepo maintains no user account table; authorization maps authenticated `userId`s directly to roles:

- **Space `owner`**: Full control over the space, plus exclusive authority to delete the space, add or remove members, configure Channels, model keys and shared accounts, manage enrollment and Webhook tokens, rebind the primary Worker, link verified senders, grant Webhook retrieval and transfer ownership to an operator.
- **Space `operator`**: Full operational administration of the space (settings, model selection, group chat bindings, memory CRUD, Worker observation and scoped maintenance, session/ticket/schedule controls).
- **Space `member`**: Use the Console for visible conversations and shared Memory reads. Membership enables cross-group retrieval under a verified identity or explicit retrieval link. Group binding exposes retained group messages to present and future members.
- **Global `admin`** (bootstrapped via `MEEPO_ADMIN_USER_IDS`): Manages only Space creation, global models and instructions, and machine maintenance. Global admin status grants **no** access to private spaces without separate membership. Even a Space owner cannot read another member’s private chats.

Removing a member ends workspace and member retrieval access. Freeze private internal work, stop affected Console work and preserve ordinary chat admission and personal grants. Rejoining restores access to retained conversations. Paused schedules require explicit resumption.

Suspension also blocks the principal's linked chat entry points in this Space, invalidates pending approvals and personal browser access, revokes local grant selections and stops delegated work. Retain the underlying accounts, team tasks, other Spaces and historical attribution. Restoring access reinstates neither membership nor grants. Transfer ownership before removing or suspending an owner. Credentials already delivered to an external process cannot be recalled.

### Worker Enrollment and Placement

- **Token-scoped enrollment**: A Space owner may issue a `WorkerEnrollmentToken` covering one or more spaces they own. A worker can serve only spaces listed on its active, unrevoked, unexpired enrollment token (verified at registration and on every heartbeat).
- **Extending a running worker**: The person who issued a token may add a space they own to that token while still owning all covered spaces (`POST /api/enrollments/:id/spaces`); the worker serves it immediately and needs no restart. Only the issuer may do this: operators of a space the worker already serves must not be able to hand the owner's machine to other spaces.
- **1:1 token-to-worker binding**: An enrollment token binds permanently to the first `workerId` that registers with it. Rotating a compromised token requires issuing a new token and revoking the old one (establishing a new worker identity if re-enrolled).
- **Dedicated vs. shared workers**: The primary deployment pattern is one dedicated worker (or container) per space; enrolling a single worker across multiple spaces is supported when environments are compatible, with the explicit understanding that shared workers share local filesystems, environment credentials, and MCP servers across those spaces.
- **Default binding and explicit rebind**: Each Space holds `boundWorkerId`, automatically initialized when the first enrolled worker registers for an unbound space. Main sessions (`private` and `group-main`) always run on `boundWorkerId`; switching `boundWorkerId` is an explicit owner action (`POST /api/spaces/:id/binding`) that migrates main sessions while leaving existing `thread` sessions pinned to their original worker. Within the space's enrolled workers, `space.requiredTags` filters eligible workers for thread placement and ticket dispatch.

## 4. Configuration Reference

| Setting                                      | Default / Scope  | Behavioral Effect                                                                                                                               |
| -------------------------------------------- | ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `Space.timezone`                             | `'UTC'`          | Default IANA timezone for `cron` schedules created in this space, and the timezone new sessions show times in (frozen per session at creation). |
| `Space.instructions`                         | unset            | Applied after the Global instructions. Edits reach the next Run in existing and new Sessions.                                                   |
| `Space.model` (`modelId?`, `thinkingLevel?`) | Server default   | Optionally selects a `ModelRegistry` entry (default: the registry default) and an optional `'low' \| 'high' \| 'max'` effort override.          |
| `Space.boundWorkerId`                        | First registered | Hosts all `main` sessions of the space; never changes implicitly when offline.                                                                  |
| `Space.requiredTags`                         | `[]`             | Tag filter required on workers for thread placement and ticket dispatch (combined with `ticket.requiredTags`).                                  |
| `Channel.allowedOpenIds`                     | `[]` (open)      | Restricts `p2p` private-chat access to listed `open_id`s when non-empty.                                                                        |
| `Channel.boundChatIds`                       | `[]` (none)      | Authoritative allowlist of group `chat_id`s routed through this channel.                                                                        |
