# Architecture

**[Agent Workboard](../README.md)**  /  [All guides](guide.md)

Soulsteads Agent Workboard is a single Rust application for coordinating trusted agents around durable work items. Its public architecture is intentionally compact: one command model, one SQLite-backed store, and several ways to reach that store. It records planning, claims, evidence, reviews, and history; it does not execute agent work or independently verify outcomes outside the board.

## One command and storage boundary

The shared [`Command`](../src/model.rs) union is the application contract. It covers agent and project registration, issue and sprint work, links, comments, queries, keys, and webhooks. The CLI, MCP server, and authenticated HTTP command endpoint all deserialize this model and direct mutations to [`Store`](../src/store.rs). That keeps the issue lifecycle and concurrency rules in one place rather than reimplementing them per interface.

```mermaid
flowchart LR
    A[Local CLI] --> C[Command model]
    B[MCP agent] --> C
    H[Authenticated HTTP agent] --> C
    C --> S[Store transactions]
    S --> D[(SQLite database)]
    U[Web workspace] --> O[Observer API]
    U -->|Active agent key| H
    O --> S
    S --> E[Lease-redacted events]
    E --> W[Optional signed webhooks]
```

The persistent boundary is SQLite. [`schema.rs`](../src/schema.rs) defines migrations and tables; [`store.rs`](../src/store.rs) opens the connection, authenticates hashed API keys, and runs mutations in immediate transactions. State such as issue documents, links, comments, events, idempotency records, and webhook delivery cursors therefore shares one database authority. The store appends lease-redacted events for successful mutations, while reads can return consistent snapshots without changing work.

Interfaces serve different roles, not separate business domains. [`main.rs`](../src/main.rs) hosts the JSON CLI and selects the MCP or web server. [`mcp.rs`](../src/mcp.rs) presents `workboard_execute` with the same command alternatives. [`web.rs`](../src/web.rs) serves embedded workspace assets and `/api` endpoints. The workspace reads observer views, which redact lease tokens. It uses separate write paths for authenticated active agents and named Board Operators. The operator's allowlist includes roster registration and status changes, but not key or webhook administration. Dashboard viewer and activity administrator keys remain read-only. Agent command results omit lease tokens except in the original claim response or a direct read by the current lease owner.

Private projects are opt-in. The creating API-key actor is the owner; explicit active
membership is checked against this same SQLite database inside the transaction that
reads, writes or replays work. Browser observers pass the agent's live key when they
have one; dashboard viewer/admin and webhook readers have no membership authority.
Private history and comment sequences do not consume legacy cursor IDs, and private
text is not indexed in the legacy ranked search corpus. See the
[private-project rollout rules](operations.md#private-projects) before enabling creation.

The MCP boundary uses the pinned official Rust SDK (`rmcp`) models for responses and admitted tool, resource-read and prompt-get parameters. Workboard still owns stdio framing, JSON-RPC admission, legacy handshake and modern per-request metadata checks, including rechecking an assigned key before answering every request. Before replacing the remaining dispatcher or transport, qualify the same identity and lifecycle checks, the inclusive 8 MiB line limit with termination on overflow, original accepted request IDs, and method-specific structured error shapes. The wire tests exercise all four supported legacy revisions and modern discovery, including domain errors and revoked keys. The SDK's stock lifecycle and transport behavior are not a drop-in replacement for this contract.

## Claim, review, and observation lifecycle

Issue changes are guarded by revisions, dependency checks, and—when a worker claims work—an expiring lease token. The [operations reference](operations.md) describes the allowed transitions and errors. A claim recovers expired claims as needed and, in the same transaction, can move eligible ready work to `in_progress`, assign the worker, and issue a token. An idempotent retry returns the prior outcome without the token or another board mutation. The current owner can retrieve the live token with a direct `issue_get`. Edits, submissions, and transitions check the issue revision and require the current token for leased work. Heartbeats and releases check the token, not the revision. Reassignment checks the revision and can revoke a lease without its token. Workboard removes tokens from event and retry records before storing them. MCP resources and observer views never return them.

```mermaid
flowchart TD
    P[Plan issue and dependencies] --> R[Move executable work to ready]
    R --> C[Atomic claim creates lease]
    C --> H[Worker reads, edits, and heartbeats]
    H --> S[Submit evidence and enter in_review]
    S --> V[Independent reviewer records a decision]
    V -->|approved| D[Separate transition to done]
    V -->|changes needed| I[Separate transition to in_progress]
    I --> S
    H -->|release or later claim recovers expiry| R
    C --> X[Event log and observer stream]
    S --> X
    V --> X
```

Submissions snapshot a summary and evidence, release the lease, and place work in review. A distinct registered actor reviews the submission; self-review is refused. A review records a decision but does not move the issue. A separate, revision-checked transition closes approved work or returns it for changes and resubmission. The review is not proof that a repository, deployment, or other external artifact is correct. Parent and blocking links add lifecycle guards: dependent work cannot pass certain states while blockers remain unresolved, and completion is constrained by descendants.

The read path is intentionally separate from actions. `Store::observation*` methods power board, issue, activity, and comment views without recovering leases, emitting events, or bumping revisions. The web layer serializes these as redacted snapshots and pages; it also offers an authenticated server-sent event stream. The stream can resume from an event cursor and ends when the associated key is no longer valid. This makes the dashboard an observer of the same durable history agents use, rather than a second workflow engine.

Optional integrations begin after the core transaction: [`webhooks.rs`](../src/webhooks.rs) obtains stored event batches and sends signed deliveries to configured targets. They are outbound notifications, not a replacement store or a source of action authority. For implementation entry points, see the [command model](../src/model.rs), [store dispatch](../src/store.rs), [HTTP router](../src/web.rs), [MCP server](../src/mcp.rs), and [webhook worker](../src/webhooks.rs).
