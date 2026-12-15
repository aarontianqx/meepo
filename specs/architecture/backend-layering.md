# Backend Layering Conventions

> **Scope**: Establishes the structural dependency rules, port ownership discipline, composition root pattern, and error-mapping boundaries for `meepo-server` and any stateful backend service in Meepo.

## 1. Architectural Layers and Dependency Direction

Backend code is organized into four strict layers with one-way dependencies:

```text
transport/  ──calls──►  domain/ (business logic + consumer-defined ports)  ◄──implements──  store/
   │                       │                                                                   │
   └───────────────────────┴──────────────────────► infra/ ◄───────────────────────────────────┘
```

1. **`transport/` (Edges)**: HTTP routes, WebSocket handlers, and IM provider gateways/streamers. Parses wire frames, authenticates/authorizes requests, invokes domain services, and maps domain results or errors to wire responses. Contains **no business rules** and never accesses `store/` directly.
2. **`domain/` (Core Business Logic)**: Organized by domain aggregate (`spaces/`, `channels/`, `models/`, `memberships/`, `enrollments/`, `workers/`, `sessions/`, `prompts/`, `memory/`, `tickets/`, `schedule/`, `dispatch/`, `runs/`, `im/`, `webhooks/`, `outbound/`). Owns all state transitions, validation invariants, and **port interfaces** (repositories, transactional committers, outbound senders). `domain/` must never import `transport/`, `store/`, HTTP/WebSocket frameworks, or IM provider SDKs.
3. **`store/` (Persistence Adapters)**: Concrete database implementations of domain persistence ports. Cross-entity atomic operations are exposed as explicit transactional port methods (enqueue a turn, claim runs, append worker events, fire a schedule, reset, rebind, close or delete a session, write or delete a memory entry) so each one commits as a single database transaction without leaking SQL or storage primitives into `domain/`.
4. **`infra/` (Cross-Cutting Mechanisms)**: Pure technical utilities with zero business semantics — secret encryption (`SecretCodec`), identity extraction adapters (`HeaderAuthenticator`), throttling, or structured logging. One focused module per mechanism; catch-all `utils` or `common` buckets are forbidden. `infra/` depends on none of the other three layers.

_Rationale: Enforcing consumer-owned ports in `domain/` keeps domain logic deterministic and fast to test, prevents transport quirks (e.g., Feishu SDK types or HTTP headers) from contaminating core state machines, and preserves clean seams for swapping storage engines (e.g., SQLite to PostgreSQL) or splitting services._

## 2. Port Ownership, Package Boundaries, and Identity

- **Consumer-defined ports**: Interfaces are declared next to the domain service that consumes them, never in the adapter package that implements them. Cross-aggregate collaboration uses narrow interfaces rather than passing broad concrete repositories.
- **Shared crate promotion**: A type belongs in the shared leaves (`meepo-core` for entities, errors and the clock; `meepo-protocol` for wire contracts) only when genuinely shared across multiple applications (`meepo-server`, `meepo-worker`, `meepo-console`). Server-internal projections, ports, and card schemas stay inside the server crates. The console's types are generated from the Rust definitions, never written twice.
- **Context-bound identity**: User identity enters solely through the `Authenticator` port on the transport request context and is passed explicitly into domain methods when attribution or ownership checks apply; domain inputs never trust identity fields inside client payloads.

## 3. Composition and Error Boundaries

- **Single manual composition root**: Dependency wiring happens in a single composition root (`meepo-server`'s `start`) using **constructor injection only** — no service locators, no mutable setter injection, and no module-level stateful singletons. Clocks (`now`), stores, and outbound senders are injectable so time-sensitive leases, retries, and schedules can be tested deterministically.
- **Domain error mapping**: Domain services return a typed `DomainError` carrying a stable semantic code (`validation`, `unauthorized`, `not_found`, `conflict`, `rate_limited`, plus structured subtypes such as a memory revision conflict with `currentRevision`). Expected business errors are not logged where they arise; transport error handlers map them once to HTTP status codes or RPC error bodies and log unexpected internal failures centrally. Only binary entry points use a catch-all error type.

## 4. Current Implementation Notes

- **Rust workspace (`crates/`)**: The layers are crates, so Cargo enforces the dependency direction instead of a lint rule. `meepo-server-http` is `transport/`, `meepo-server-domain` is `domain/` (services, rules and consumer-defined ports such as `AdminStore` and `WorkerStore`), `meepo-server-store` is `store/` (SQLite: one writer thread, a pool of readers, `PRAGMA user_version` migrations; each port method is one transaction), and `meepo-server` is the composition root (`start` wires the store, the domain services and the transports by constructor injection, with an injectable `Clock`). `meepo-core` (entities, errors, clock) and `meepo-protocol` (wire contracts) are shared leaves; `meepo-rpc` holds the symmetric JSON-RPC peer used by both server and worker. `domain/` depends on neither axum nor rusqlite. There is no separate `infra` crate: each cross-cutting mechanism sits in the one layer that needs it (secret encryption in the store, the authenticator in the transport, rate-limit windows in the domain), which keeps `infra/`'s "depends on no other layer" rule true by construction.
- **Transactional ticket save**: Any storage adapter must preserve the multi-entity atomicity of saving a terminal ticket (`completed`, `failed`, `cancelled`): related non-terminal runs are fenced and origin receipts enqueued in the same transaction (see [Server Control Plane](server-control-plane.md#transaction-boundaries-and-cancellation-contract)).
