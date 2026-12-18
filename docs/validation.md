# Validation and requirement coverage

**[Agent Workboard](../README.md)**  /  [All guides](guide.md)

The implementation exposes one Rust command engine through the compiled JSON CLI
and MCP stdio server. The following checks are reproducible from the repository:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
uv run --locked scripts/validate_mcp.py target/release/soulsteads-workboard
uv run --locked scripts/validate_web.py target/release/soulsteads-workboard --install-browser
```

The Linux release build also verifies each checksummed native archive before
handing it off. It extracts the actual archive, compares the executable with the
native bundle, and then runs `python3 -B scripts/validate_release_first_run.py
EXTRACTED_WORKBOARD_BINARY`. The check uses a fresh home and SQLite database,
reads back a ready story from a separate CLI process, and verifies a newly
issued key through the session endpoint on ephemeral loopback. It does not
install a service, log the key, or require Cargo on `PATH` or existing credentials.

Validated on Linux with Rust/Cargo 1.99.1. The Rust suite has 69 integration tests
(3 cycle, 10 domain, 4 interface/process, 23 push, 3 review, 15 search, 4 service-installation, and 7 web/authentication tests) plus 13 unit tests. Development dependencies for the
SDK validator are pinned in `scripts/validate_mcp.py.lock` and `scripts/validate_web.py.lock`; Rust dependencies are
pinned in `Cargo.lock`. The command engine, HTTP server, CLI and MCP are Rust; the embedded dashboard
uses plain JavaScript and CSS. Python is used only for independent SDK and
browser integration validation.

| Requested capability | Authoritative implementation | Observable validation |
| --- | --- | --- |
| Rust end-to-end implementation | `src/model.rs`, `src/store.rs`, `src/main.rs`, `src/mcp.rs` | Locked release build, compiled CLI/MCP process tests, SDK validator against release binary |
| systemd installation | `service install --user|--system [--run-as USER] [--dry-run]` in `src/main.rs` | Real CLI dry-run, disposable user-unit write, existing-file/symlink refusal, and relative-db/system-account rejection without invoking a service manager |
| Epics, user stories, bugs and related types | `IssueKind`, issue creation and parent validation | `full_epic_story_bug_subtask_workflow_and_persistence` creates epic/story/bug/subtask; `sprints_filters_pagination_and_agent_lifecycle` exercises task/spike |
| Issue linking | Link operations and combined completion graph | `dependencies_cycles_links_and_claim_selection` checks blockers, related links, self-links, cycles and selection; `completion_cycles_include_hierarchy_and_reopened_blockers` checks hierarchy deadlocks and reopen guards |
| Assignment to agents | Registry, active-agent checks, assignment and claims | `leases_fence_stale_workers_renew_release_and_reassignment`, `sprints_filters_pagination_and_agent_lifecycle`, `blocking_canceling_unassigning_and_incremental_handoffs` |
| Issue states | `State::permits` and transition guards | Full epic workflow; blocked/canceled workflow and unassigned-start rejection; invalid shortcuts and descendant/reopen guards |
| Skill access | `skills/agent-workboard/SKILL.md` | Skill-creator frontmatter validation, documented CLI syntax, compiled CLI tests and SDK/CLI shared-database work loop |
| MCP access | JSON-RPC stdio server, tool, resources and prompt | `mcp_stdio_handshake_tools_resources_prompts_and_errors`, malformed/oversized frame test, independent official Python MCP SDK validator |
| Agent concurrency and recovery | SQLite immediate transactions, revisions and fenced expiring leases | Eight competing **processes** claim one issue exactly once; stale edits rejected; expiry gets a new token and audit event; old tokens rejected |
| Durable board and handoff state | SQLite WAL, audit events, comments, query operations | Close/reopen database and separate CLI/MCP processes read persisted work; exclusive comment/event cursors checked |
| Sprints and planning detail | Sprint state/membership guards, metadata, acceptance criteria, priorities, estimates, labels and filters | Sprint lifecycle, completed history, priority selection, pagination, rollback and cross-project tests |
| Browser management and monitoring | `web/`, observer snapshots, and agent commands in `src/web.rs` | Real Chromium desktop/mobile tests cover key login, read-only roles, project/sprint planning, issue management, stale revisions, live updates, independent review, filters, activity, keyboard access, sign-out, and revocation. A separate CLI process confirms persisted edits. |
| Assigned agent API keys | Schema-2 hashed key registry, authenticated HTTP commands, keyed CLI/MCP | Tests check actor binding, hashed storage, metadata-only listing, individual revocation, inactive agents, rejected impersonation and blocked remote key administration; SDK validates live MCP revocation |
| Safe retries | `Store::execute_idempotent`, the CLI flag, HTTP header and MCP argument | `tests/push.rs`: replay returns the stored result once; same key with a different command conflicts; actors are isolated; failures, reads and administration are not recorded; keys expire after a day; eight racing threads apply one command |
| Live event stream | `src/web.rs` `stream`, `Store::events_after` | Raw-socket SSE tests: replay, `Last-Event-ID` resume, live delivery of writes from another process and over HTTP, project scoping, lease-token redaction, rejection of bad keys/projects, termination on key revocation and on shutdown; real Chromium confirms the dashboard opens the stream and updates in about a second |
| Webhook delivery | `src/webhooks.rs`, webhook commands in `src/store.rs` | A local receiver verifies ordered delivery, no replay of history, HMAC signatures against an independent reference value, lease-token removal, action filters that keep the cursor moving, retry of the same event after a 500, pause after 25 failures, and secrets and URLs never appearing in listings or the log |
| Indexed queries | Generated columns, indexes and `select_issues` in `src/store.rs`, schema in `src/schema.rs` | `tests/search.rs` compares `issue_list` with an independent port of the original filter-and-sort over 400 random filter/page combinations on a 260-issue board with timestamp ties and key-number boundaries; `EXPLAIN QUERY PLAN` shows each filter uses its index and the board order needs no sort |
| Full-text search | `src/query.rs`, `issue_fts` and its triggers | Words, phrases, prefixes, stemming, OR and exclusion; comments, labels and criteria searchable and kept current across edits; ranking and highlighted snippets; paging; 48 hostile queries (stray quotes and brackets, operators, NUL bytes, emoji, oversize input) never produce a storage error; parser unit tests |
| Saved filters | `filter_*` commands | Shared, validated on save, owner-only changes, audited, retry-safe |
| Migration | `src/schema.rs` | A hand-built version 3 database and one created by the actual previous release are migrated with their comments searchable; eight simultaneous openers index each issue exactly once; reopening changes nothing; the old binary refuses the result |
| Fast dependency checks | `completion_graph` / `reaches` in `src/store.rs` | `tests/cycles.rs` runs random histories of parent changes and blocking links and requires the same accept/reject decision as the original whole-board algorithm (also run against the original code to confirm the oracle); 21 writes on a 6,000-issue board are bounded |
| Tested and validated delivery | Tests, locked SDK validator, build/lint checks and packaged skill | Commands above; installation smoke test; Git commits and remote branch equality at delivery |

The official SDK validator authenticates with an assigned agent key, negotiates the protocol, validates the advertised JSON
Schema with an independent validator, creates an epic/story/bug dependency chain,
rejects a blocked claim, completes the dependency, claims/renews/edits/reviews/
completes the story, closes the epic, reads all resource forms and the prompt,
checks domain/invalid-command errors, pings and confirms persisted results via CLI. It also verifies immediate access rejection
after the key is revoked without restarting the MCP process.
It uses a temporary database, so validation does not alter an operator's board.

Expiry tests set the stored expiry to a past timestamp to simulate elapsed time
without sleeps. Process concurrency tests start eight workers behind a barrier.
The suite checks rollback of both state and audit events, and refuses unknown
future database versions.

Operating boundaries are explicit in the README: trusted cooperating agents,
key-required HTTP access, local SQLite storage, direct blocking semantics and mutation
deduplication only for requests that carry an idempotency key. Unkeyed CLI/MCP remains a trusted local operator
interface, while keyed sessions derive agent identity and cannot administer keys. A GitHub Actions workflow supplies the same build, lint,
test, SDK and Chromium checks; remote runner execution depends on the hosting service.


The web validator starts the compiled server on an ephemeral loopback port with
fully disposable data. It validates a real HTTP heartbeat using the worker's own
key, then browser login, navigation, issue context, key failure, live updates from
a separate CLI process, literal rendering of hostile issue text, phone-width
layout without page overflow, sign-out and revocation. Screenshots can be saved
with `--screenshots /tmp/workboard-qa` and are also produced by CI.

`cargo test --release --test scale -- --ignored --nocapture` times the read paths and
`issue_create` on a 20,000-issue board, printing milliseconds. It is not part of CI because
timings vary by machine; `SCALE_SEARCH=1` adds search.

`tests/web.rs` exercises authenticated HTTP commands, duplicate-claim protection,
recursive lease-secret redaction, monitoring without mutations, 205-entry cursor
pagination, project isolation, per-agent key hashing/revocation/retirement, keyed
CLI/MCP identity, live MCP revocation and version-1 database migration. Browser
screenshots were inspected at 1440px and 390px widths during implementation.
