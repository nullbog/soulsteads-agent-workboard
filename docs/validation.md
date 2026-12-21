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

Development dependencies for the SDK and browser validators are pinned in
`scripts/validate_mcp.py.lock` and `scripts/validate_web.py.lock`; Rust dependencies are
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

The Rust loopback tests in `tests/human_auth.rs` cover offline bootstrap, signer
and role isolation, store permissions, expiry/restart, logout, lifecycle
revocation, required HTTPS proxy-origin configuration, and stale binding denial.
The separate Chromium journey uses the development-only loopback flag with
synthetic accounts to exercise the real username/password form, existing board,
read-only human role views, and same-tab reload after a shared cookie is replaced. Use an existing private
scratch directory (an absolute path under an owner-controlled ancestor) as
`TMPDIR`:

```sh
uv run --locked scripts/validate_web.py target/release/soulsteads-workboard --human-only
```

If Chromium reports a UNIX socket path length error on Linux, run the command
from the same private scratch directory with `TMPDIR=/proc/self/cwd` and absolute
paths to the script and binary. Pass `--chromium /path/to/chromium` to use an
already-installed browser.

## Review a corrected submission

As an independent reviewer following a submitted-work link, I want to see what
the worker changed and why so I can make a decision for the exact revision.

Use a disposable project with an assigned worker, an independent reviewer and
a board observer. Submit an inventory count, request a correction with a
specific reason, and submit a second revision with different criteria, evidence
references and an artifact digest. Add a third submission if testing selection
of a nonadjacent revision. Keep the fixture's real file bytes and a check you
can run independently, such as an expected count for a previously missed area.
Record the issue key, submission IDs, revision numbers and exact URLs from
Workboard before testing.

| Action | Expected result |
| --- | --- |
| Sign in as the reviewer and open the exact current link at 320px, 390px, tablet and desktop widths. Use Tab and Enter to open **Compare submissions**. | **Submitted evidence** is near the issue title. The comparison shows the exact current and earlier IDs. Review decisions and reasons, submitted criteria, evidence references and worker-reported artifact identities stay with their revision. |
| Choose an older entry in **Earlier submission**, then open **Open earlier submission** and go Back. | Selecting a comparison keeps the current URL and changes only the earlier side. Opening the earlier record changes the URL to that exact ID. That page is read-only. Back returns to the current issue and submission. |
| Add enough newer issue history to move the earlier records out of the first page. Open the exact current link in a fresh browser and compare again. | The list explains that it includes only loaded records. **Load earlier history** recovers older submissions. If loading fails, the error is displayed beside the control and retry is available. Missing history never supplies a default decision for an earlier revision. |
| Submit the same artifact version and path-to-digest pairs in a different order. Then change the file bytes at one path and submit again. | Only the changed bytes are marked **Changed**. Comparing an existing manifest with an absent one shows a change, and comparing two absent manifests shows the absence on both sides. |
| Repeat as the worker and board observer. | The same named submissions and review reasons are readable. The worker cannot review their own submission. The observer has no write controls. |
| Independently rerun the fixture check and compare its file digest. Approve the current submission, dropping the browser response after the server accepts the write. From a second tab with a stale draft, attempt to approve again. Reopen the exact link in a fresh session. | The interrupted browser shows an unknown outcome. The stale attempt is rejected. The reconnected page displays the saved approval only under the matching submission. Comparing records leaves the earlier correction and identity intact. |
| At 320 CSS pixels, use Enter to send a review, drop the response after acceptance, and read back the owning service. Use Enter on the still-focused action to retry the same decision. Repeat with a delayed receipt while deliberately moving focus to the earlier-submission picker. | The unknown result keeps the action focused and its draft intact. A successful same-tab retry focuses **Independent review** for the exact submission. The delayed result leaves the picker focused when the reviewer has moved there. |
| After a lost acknowledgement, use keyboard **Reload issue**. Decline discarding the draft, then repeat and confirm. | Declining keeps the draft and reload control focused. Confirming reads the owning service without another decision request, and focuses the matching **Independent review** heading. A reload response that arrives after opening another issue leaves the new issue and its focus in place. |
| On an exact submission link, use **Move to** and keyboard **Update status** to reopen after requested changes. On a later approved submission close the issue the same way. | Reopening focuses **Earlier submission**, keeps the exact archived link, and shows the live issue status. Closing focuses **Independent review** for the exact approval with the current **Done** status. Tab continues from that result. |

Read the final issue and audit events with a separate CLI or authenticated MCP
client. Confirm that exactly one accepted review references the corrected
submission ID and that the earlier record retains its own decision. A matching
review record establishes what the reviewer recorded. The independently rerun
check and digest establish what the fixture did.

The locked browser validator runs the core correction and comparison through
the installed server and confirms the issue through the CLI. Use the same
scenario in Chromium, Firefox and WebKit for release acceptance, including
keyboard focus, phone reflow and interruption.

## Triage open handoffs

As a workboard operator, I want to see all open handoffs in my project and
narrow them to the sprint and responsibility I am handling. I want to return
to that view after checking an issue or following a dependency.

Use two disposable projects with distinct sprints, two agents and a board
observer. Add an independently reviewable submission, another submission by
the signed-in agent, a requested change, an unsubmitted assignment, an
unassigned blocked issue, an inactive assignee and an active short claim. Keep
at least one handoff outside the selected sprint.

| Action | Expected result |
| --- | --- |
| Open **Needs attention** at 320 CSS pixels and on desktop. | All project handoffs appear by highest priority. Rows show the reason, accountable owner, current worker, next actor and permitted link. The controls remain readable and keyboard focus is visible. |
| Select **Sprint**, **Reason** and **Accountable owner**. Try **Oldest update** and **Newest update**. | The row count compares matches with all project handoffs. The selected sort affects the list. If nothing matches, the view explains how to recover. An unavailable sprint remains visible and needs an explicit change or reset. |
| Open the exact review from the filtered list. Go Back, choose another project, and go Forward. Reopen the bookmark and follow a dependency into the other project. | Forward restores the original project, filters and exact submission. The cross-project dependency opens with the other project’s unfiltered handoffs. Going Back restores the original scope. |
| Open a bookmark for **I can review** or **My assignments** as another agent, then as an observer. | Agent-relative choices resolve against the current signed-in identity. An observer sees a clear recovery message and can reset to read-only handoffs. |
| Let a live short claim expire and filter on **Expired claims**. Interrupt the overview connection and reconnect. | The expired claim identifies the last recorded owner, no current worker and an eligible next agent. The disconnected view labels its last received data and preserves the selection after reconnect. A separate Workboard read confirms that viewing the list did not change the claim. |

The attention URL saves sprint, reason, owner scope and sort for the project.
The same URL can be bookmarked or shared. It stores role-relative choices
such as **My assignments** without a user's name or credential. Shared named
CLI filters continue to use the existing `filter_*` commands.
