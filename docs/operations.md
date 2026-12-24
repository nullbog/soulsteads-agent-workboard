# Command reference

**[Agent Workboard](../README.md)**  /  [All guides](guide.md)

All commands are JSON objects containing `op`. Send the object to `soulsteads-workboard run`
or as MCP `workboard_execute` arguments. `soulsteads-workboard schema` provides the complete
machine-readable union, defaults and enum values. Unknown fields are rejected.
Strings use UTF-8. Timestamps are Unix seconds. Issue revisions begin at 1.

## Private projects

Private creation is off by default. **Before enabling it, stop all older Workboard
processes using the database, including long-running MCP processes, and upgrade every
client that opens the SQLite file directly.** The first private project commits schema
version 8. Older binaries reject the file on a fresh open, but this cannot fence a
connection an older process already holds open. Do not run mixed versions against that
file. Restore a pre-activation backup for binary rollback; do not lower `user_version`.

Set `WORKBOARD_ENABLE_PRIVATE_PROJECTS=1` on the process serving the create command.
Send `project_create_private` under an active agent's Workboard API key (HTTP, CLI or
keyed MCP), and save the generated `private-…` project key. Neither a local `--actor`
selection nor an observer key is project membership. Setting the creation flag back to
off does not change access to existing projects.

```json
{"op":"project_create_private","name":"Release preparation"}
```

Only the creating agent can grant/revoke access. For example, using the returned key:

```json
{"op":"project_member_grant","project":"<returned-project-key>","agent":"release-reviewer"}
```

Use `project_member_revoke` with the same fields to remove that agent. You cannot remove
or transfer the owner. Members must be active and authenticate as themselves. Giving a
second agent access allows independent review; it does not let the submitting or assigned
agent review its own work. Revocation is checked on new reads, writes, retries, and private
stream frames; it cannot take back previously delivered data. It does not reassign
existing work or erase past submissions or reviews. Creation and membership commands do
not take idempotency keys; private issue mutations keep their own per-project retry keys.

The regular browser workspace lists and switches among the signed-in agent's projects.
For CLI/MCP issue lists and structured search, provide the project explicitly. Unscoped
issue lists, ranked search, global event feeds, viewer/admin credentials, and webhooks
remain legacy-only. Private projects support structured search and the `issue_list` text
filter, but not ranked full-text search. Private event cursor IDs are project-local;
resume only against the same project. To read private issue history through the command,
pass its key to `events`. Links involving a private issue must remain within its project.
No command converts existing projects. After the first private project is created,
shared filters can no longer be created or replaced: their names and queries would be
visible to all agents. Existing shared filters can still be listed, run against legacy
projects, or deleted by their owners. Use ad hoc queries for new searches. Never copy
private content into legacy project fields. The database, backups, and trusted local
operator remain in the same trust boundary.

## Registry and planning

| Operation | Required fields besides `op` | Optional fields / result |
| --- | --- | --- |
| `agent_register` | `id`, `name` | `capabilities` string array; returns agent |
| `agent_set_active` | `id`, `active` | Returns agent; local operator only after the first private project is created |
| `agent_list` | — | All agents including inactive |
| `project_create` | `key`, `name` | `description`; creates a legacy-access project |
| `project_create_private` | `name` | `description`; authenticated agent owns the new project; generated key |
| `project_member_grant` | `project`, `agent` | Owner only; grant access to an active registered agent |
| `project_member_revoke` | `project`, `agent` | Owner only; revoke access without deleting work |
| `project_list` | — | Legacy projects and private projects available to the authenticated agent |
| `issue_create` | `project`, `kind`, `title` | `description`, `acceptance_criteria`, `assignee`, `parent`, `sprint`, `labels`, `estimate`, `priority`, `metadata`; returns issue |
| `issue_get` | `key` | Returns `issue`, incoming/outgoing `links`, unresolved `blockers` and direct `children` |
| `issue_update` | `key`, `expected_revision` | Editable fields below, `lease_token`; returns issue |
| `issue_assign` | `key`, `expected_revision` | `assignee` string or null/omitted to unassign; returns issue |

Agent IDs use 1–64 ASCII letters, digits, `_` or `-`. IDs are stable; duplicate
registration conflicts. An agent can bootstrap its own identity without an existing
registration. All other mutations require a registered active actor. Reads do not.
Registration and project creation conflict on duplicates rather than overwriting.
Legacy project keys use 1–16 uppercase ASCII letters. Issue keys such as `AG-1` are allocated
transactionally, independently in each project.

Kinds: `epic`, `story`, `task`, `bug`, `subtask`, `spike`. Hierarchy is
`epic -> story/task/bug/spike -> subtask`. Subtasks require a parent. Other non-epic
kinds can stand alone. All parents must be in the same project. Open work cannot
be added to a terminal parent. Parentage is separate from explicit links.

Priority: `critical`, `high`, `medium` (default), `low`. Estimates are finite
nonnegative numbers. Metadata is a JSON object for artifact URLs, repository refs,
external correlations or other agent context. Labels are an array of at most 100
nonempty strings, each at most 100 bytes. Title, comment body and names are nonempty
and at most 100000 bytes. Description may be empty.

`issue_update` can replace `title`, `description`, `acceptance_criteria`, `priority`,
`labels`, `estimate`, `parent`, `sprint`, `metadata`. Arrays and metadata are replaced,
not merged. Omitted fields and null optional update fields remain unchanged.
An update that leaves every editable field unchanged keeps the current revision, submission, and review.
`clear_estimate`, `clear_parent`, `clear_sprint` explicitly remove nullable values;
setting and clearing a field simultaneously is invalid. Key, project, kind, state,
assignee, timestamps and revisions cannot be changed through this operation.

## States and coordination

| Operation | Required fields besides `op` | Optional fields / result |
| --- | --- | --- |
| `workflow` | — | States and permitted transitions |
| `issue_transition` | `key`, `expected_revision`, `state` | `lease_token`; returns issue |
| `issue_submit` | `key`, `expected_revision`, `summary`, `evidence` | `lease_token` and `artifact`; snapshots work, releases lease, enters review |
| `issue_review` | `key`, `expected_revision`, `submission_id`, `approved`, `note` | Separate registered reviewer; returns issue |
| `issue_claim` | `project` | `key`, `lease_seconds`; returns `{ "claimed": issue or null }` |
| `issue_heartbeat` | `key`, `lease_token` | `lease_seconds`; returns issue |
| `issue_release` | `key`, `lease_token` | Returns ready, unassigned issue |

| From | Permitted targets |
| --- | --- |
| `backlog` | `ready`, `canceled` |
| `ready` | `backlog`, `in_progress`, `blocked`, `canceled` |
| `in_progress` | `ready`, `blocked`, `canceled`; `issue_submit` enters `in_review` |
| `blocked` | `ready`, `in_progress`, `backlog`, `canceled` |
| `in_review` | `in_progress`, `blocked`, `done`, `canceled` |
| `done`, `canceled` | `backlog` |

New issues start in backlog. `done` and `canceled` are terminal. Starting, reviewing
or completing non-epic work requires an active assignee and no unresolved direct
blockers. Epics may start without an assignee, but evidence submission requires an
assigned worker for every kind, including epics. Terminal transitions require all descendants
terminal. Reopen ancestors first. Move dependent issues out of `in_progress`,
`in_review` or `done` before reopening their blocker. Move issues out of completed
sprints before reopening them. These guards prevent impossible board states.

Edits, assignments and transitions require `expected_revision` from a current
issue. A stale revision returns `conflict` and changes nothing. Read again and
reconcile; do not blindly overwrite. Heartbeats also increment revisions.

Claim selects a ready non-epic issue with no unresolved direct blockers, assigned
to nobody or to the configured actor. Order is priority, creation time, issue
sequence. An optional key restricts selection. Missing/unavailable keys yield
`claimed: null`. Claim recovery, selection, assignment, transition to in-progress,
and token issuance are atomic across processes.

A claim lasts 900 seconds by default; `lease_seconds` accepts 1–86400. Only the
initial claim result and a direct `issue_get` by the current, unexpired lease
owner return the token. Other command results, dashboard views, MCP resources,
and activity events omit the token while retaining the lease expiry. A retry of
the same claim with the same idempotency key does not change the live lease.

Only the owning actor with the current unexpired token can heartbeat, release, edit or
transition a leased issue. Include `lease_token` alongside revisions for edits and
transitions. Heartbeat extends expiry from the current time. Tokens survive
in-progress work; evidence submission releases the token on entry to review.
Other transitions clear them. Release clears assignment
and returns work to ready. Expiry is recovered by the next project claim and emits
`claim_expired`, then a new claim gets a new token. An expired worker cannot renew
or submit, even if it reads the latest revision.

Explicit `issue_assign` is a coordinator override: it revokes a lease and returns
interrupted work to ready. Changing an unleased in-progress or in-review
assignment also returns that work to ready. Reassigning work awaiting review,
even to the same worker, invalidates the submission and returns it to ready.
Retired workers cannot mutate or receive new assignments.
Their history remains readable/editable by active agents. An unleased issue can
be managed with revisions alone; use claims for worker execution.

### Submission artifact identity

An optional `artifact` object can accompany the ordinary evidence references.
It uses `{"version":1,"files":[{"path":"reports/output.json","sha256":"…"}]}`.
Supply 1–32 files with unique, case-sensitive project-relative paths. A path has
at most 240 UTF-8 bytes and 32 slash-separated components. Empty components,
leading or trailing whitespace in a component, `.`, `..`, backslashes, colons,
and control characters are rejected. Each SHA-256 digest uses exactly 64 lowercase
hexadecimal characters. Omit the envelope when it is unused.

The assigned worker supplies SHA-256 digests of regular files. Workboard stores
the literal paths and digests with the immutable submission ID and revision and
shows them to reviewers. A decision also records the exact submission ID.
Workboard has no checkout access or way to verify a file type or digest. If any
file identity changes, submit a new revision for independent review. Older
submissions and clients can continue to omit this field.

Stop earlier Workboard servers and other direct database writers before
upgrading. The first successful artifact submission atomically promotes the
database from format 6 to format 7. Until then, an upgraded database remains
compatible with format 6. Earlier Workboard binaries refuse to open a format 7
database. To roll back the binary after artifact use, retain the format 7 database
and restore a pre-artifact backup to a separate location. That backup reflects
the board and approval history as of its capture.

## Links, discussion and history

| Operation | Required fields besides `op` | Optional fields / result |
| --- | --- | --- |
| `link_add`, `link_remove` | `source`, `target`, `kind` | Returns link |
| `comment_add` | `key`, `body` | Returns immutable comment |
| `comment_list` | `key` | `after`, `limit`; comments in increasing ID order |
| `events` | — | `key`, `after`, `limit`; events in increasing ID order |

`blocks`: source must be terminal before target can start, review or finish.
`relates_to`: symmetric; endpoint order is canonicalized. `duplicates`: source
is a duplicate of target; informational, does not close or block either issue.
No self-links. Duplicate adds conflict, missing removes return `not_found`.
Blocking links plus the parent completion hierarchy must remain acyclic. An
unresolved blocker cannot be added to an in-progress, in-review or done target;
move the target to ready or blocked first. Links may span projects.

Every successful mutation appends an immutable event with actor, action, timestamp
and payload. Issue events include the complete resulting issue. Link changes are
recorded on both endpoints. Registry/sprint changes have no issue key. Comments
store agent evidence or handoff context and also emit events. `after` is an
exclusive monotonic ID cursor; save the last returned ID and poll again. `limit`
defaults to 100 and must be 1–1000. Empty results mean no further data currently.

## Queries and sprints

| Operation | Required fields besides `op` | Optional fields / result |
| --- | --- | --- |
| `issue_list` | — | `filter` (project, kind, state, priority, assignee, unassigned, parent, sprint, label, text, actionable, offset, limit); returns `items`, `total`, `next_offset` |
| `issue_search` | `query` or `saved` | `offset`, `limit`; ranked `items` of `{issue, score, snippet}`, `total`, `next_offset`, and the effective `query` |
| `filter_save` | `name`, `query` | Saves or replaces a shared search; owner only and only before private project activation |
| `filter_list` | — | Saved searches with owner, query and timestamps |
| `filter_delete` | `name` | Removes a saved search; owner only |
| `board` | `project` | `sprint`; all state columns, total and actionable issue keys |
| `epic_progress` | `key` | Epic plus all descendants, total, done, canceled, open |
| `sprint_create` | `project`, `name` | `goal`; returns sprint with UUID id |
| `sprint_list` | `project` | All project sprints |
| `sprint_transition` | `id`, `state` | Returns sprint |

Filter fields: `project`, `kind`, `state`, `assignee`, `unassigned` (bool), `parent`,
`sprint`, `label`, `text`, `actionable` (bool), `offset`, `limit`. Conditions are ANDed.
Text is a Unicode case-insensitive substring of key/title/description. Accents
remain significant. Parent selects direct
children. Actionable means claimable based on state/kind/dependencies, before an
actor's assignment restriction; a board may therefore show work reserved for a
different agent. Pagination uses offsets, default 0, default limit 100, max 1000.
Sorting matches claim priority/order. `next_offset: null` ends the current snapshot.
Board and epic progress intentionally return complete snapshots.

Sprints move `planned -> active -> completed`, with only one active per project.
Epics span sprints; attach their children instead. Sprint membership must match the
issue project. Finish/cancel or move out all open issues before completing a
sprint. Completed sprint membership is historical; it cannot receive new issues,
and member issues must move out before reopening. Historical issue details can
still be edited.

## Error handling

Domain codes: `invalid` (fields/ranges), `not_found` (missing entity), `conflict`
(revision, workflow, lease, duplicate or lifecycle guard), `internal` (storage/JSON
failure). CLI parse errors use `invalid`; CLI input I/O errors use `io`. Inspect the
message for context. Rejected mutations roll back entirely. Reads return a
transactionally consistent snapshot. A mutation sent with an
idempotency key (see below) is safe to retry after a transport failure; without
one, inspect state/history before retrying.

MCP tool domain errors use `isError: true`, not JSON-RPC errors. Invalid JSON-RPC,
unknown methods and malformed RPC parameters use protocol errors. Notifications
produce no response. JSON-RPC batches are unsupported, as required by current MCP.
Input frames are limited to 8 MiB. Oversized MCP frames terminate the transport;
reconnect and reconcile state before retrying work.

## HTTP access

`soulsteads-workboard web` serves the embedded dashboard and HTTP API. The agent
API requires `Authorization: Bearer <api_key>` for an active registered agent.
Missing, invalid and revoked keys return 401. The key determines the actor for mutations.
Keys grant board-wide coordination access in the trusted agent pool, not only
access to assigned issues. The web workspace uses those same commands for project
and sprint planning, issue edits and transitions, assignment, comments, links,
evidence submission for unleased work, and independent review. Viewer and activity
administrator keys are read-only and cannot use `/api/commands`. Local DB/CLI/MCP
operator access remains trusted by OS permissions.

Open a parent issue’s **Child issues** section to see each direct child’s current
assignee, submission, artifact manifest count and matching review. The submission
revision link opens the exact child submission. A canceled child can satisfy a
dependency while having no current submission. The section also identifies when
the parent reviewer authored a child’s current submission. This attribution uses
the recorded submitter, and existing review permissions and closure rules apply.
Workboard records artifact manifests and review decisions. An independent evaluator
must compare submitted digests with the actual files and check their behavior.

| Endpoint | Behavior |
| --- | --- |
| `GET /` | Dashboard assets/login shell; no board data until authenticated |
| `GET /api/schema` | Complete command JSON Schema for remote discovery |
| `GET /api/session` | Agent identity, configured board-viewer role, or signed-in local board-viewer identity |
| `GET /api/overview?project=AG` | Consistent project snapshot; projects, agents, issues, sprints, recent activity, server clock; defaults to the first project |
| `GET /api/activity?project=AG&before=123` | Newest-first activity page, scoped to project issue/sprint/project changes and global agent registry changes |
| `GET /api/issues/AG-1` | Issue, links, blockers, children, recent comments and history |
| `GET /api/issues/AG-1/events?before=123` | Newest-first issue history page |
| `GET /api/issues/AG-1/comments?before=123` | Newest-first comments page |
| `GET /api/events/stream?project=AG&after=123` | Server-sent event stream; see [Event stream](#event-stream) |
| `POST /api/commands` | Executes as the key's agent; excludes key and webhook administration and, after private project activation, `agent_set_active`. Accepts an `Idempotency-Key` header |

Observer pages contain `items` and `next_before` (null at the end), 100 items per
page. `before` is exclusive. These backward cursors are separate from the command
API's forward `after` cursors. Observer responses recursively remove fencing
tokens from leases, including historical event payloads. Authenticated command
responses preserve worker tokens so claims/heartbeats can be used by agents.
Observer reads do not recover expired leases, change issue revisions, or append
events. The UI shows expired claims until a worker recovers them via claim.

POST commands return their result directly on success, without a CLI wrapper.
Domain errors return `{"error":{"code":"...","message":"..."}}`: invalid fields
400, not found 404, conflicts 409, internal errors 500. Malformed command JSON is
rejected by the JSON extractor (400/422 depending on syntax/type). The HTTP JSON
body limit is 2 MiB. Unsupported methods return 405. Authentication failures are
401, and remote key or webhook management returns 403. No CORS access is enabled.

All responses are `Cache-Control: no-store`, with a restrictive Content Security
Policy, `nosniff` and no referrer forwarding. The UI renders issue/comment text as
text, never HTML, including metadata and event snapshots. API keys live in the
browser tab's session storage, never URLs. They are removed on sign-out or 401.
Use HTTPS when making the service accessible beyond localhost.

### Named local human accounts (opt-in)

Local accounts have exactly one role. They are separate from agents even when
the names match. Human sessions do not open the agent event stream or administer
agent keys or webhooks. Only the explicit `board-operator` role can edit board
data. Existing agent, `wbv_`, and `wba_` key behavior is unchanged.

| Local CLI role | Browser permission |
| --- | --- |
| `board-viewer` | Existing read-only dashboard: project snapshots, project activity, issue details, comments and history, with existing observer redaction. The dashboard polls instead of opening an event stream. |
| `board-operator` | The board across legacy and private projects, with redacted lease tokens, and the bounded planning actions described below. The dashboard polls. This role does not grant account administration. |
| `activity-reader` | The global event metadata projection at `/api/human/activity` (no event payloads or board detail routes). |
| `account-admin` | Account names, roles and enabled status at `/api/human/accounts`. Account changes require the protected local CLI. This role does not imply board or activity access. |

Run bootstrap locally as the same OS user that will run Workboard. Use a new
absolute, owner-only `0700` directory with no symlink or group/other-writable
ancestors. Do not point it at a shared `/tmp` path or the board database itself.
Use a non-echoing password prompt or a private secret source. Passwords are
read from stdin, never command arguments; CLI usernames are lowercase ASCII
with digits, `_` and `-` (1–64 bytes, starting with a letter or digit).
Passwords are 12–256 UTF-8 bytes without control characters.

```sh
auth_dir="$HOME/.workboard-human"
mkdir -m 700 "$auth_dir"
systemd-ask-password 'First Workboard administrator password:' |
  soulsteads-workboard --human-auth-dir "$auth_dir" accounts bootstrap operator

{
  systemd-ask-password 'Workboard administrator password:' &&
    systemd-ask-password 'Password for reader:'
} | soulsteads-workboard --human-auth-dir "$auth_dir" \
      accounts --as operator create reader board-viewer

soulsteads-workboard --db /absolute/path/to/workboard.sqlite3 \
  --human-auth-dir "$auth_dir" web --listen 127.0.0.1:7878 \
  --human-origin https://board.example.org
```

Use **either** the local password-bootstrap command above **or** optional
first-owner browser enrollment, not both. For browser enrollment, prepare the
same fresh private directory (without running bootstrap) and run this on the service owner's terminal
**before starting Workboard's human account listener**:

```bash
soulsteads-workboard --human-auth-dir "$auth_dir" accounts issue-enrollment
```

Open the configured human sign-in page, enter the one-time code (valid for 30
minutes), and choose a username and password. After account creation, sign in
normally. You can then create additional named accounts with the protected CLI. An unused or expired code can be replaced only by repeating local
issuance. Once the first account is created, issuance refuses any further
changes. Existing account stores, API keys and role boundaries are unaffected.
Use the configured HTTPS origin in normal operation; the loopback HTTP option
is development-only. The enrollment code is shown only on a local terminal.


Human sign-in requires a dedicated HTTPS hostname. Open `https://board.example.org`
and choose **Sign in with a local account**. Terminate TLS at a local reverse proxy
and preserve the public `Host` and browser `Origin`. The configured origin must be
canonical and have no trailing slash. Do not share the hostname with other apps,
even on a different port: browser cookies are scoped to hosts, not ports. Do not
expose the backend directly or log credentials, cookies, or request bodies.
Forwarded headers are not used for authentication.

For disposable local development only, `web --human-dev-allow-http-loopback`
can replace `--human-origin`. Open the exact numeric loopback URL printed by
Workboard. Chromium can accept **and send Secure cookies** on HTTP loopback, and
another listener on the same host at a different port can receive them. This mode
assumes all local listeners on that loopback hostname are trusted; never use it
with real accounts or data. The two flags cannot be combined. The installer and
generated systemd unit do not configure human sign-in.

`accounts --as USER` supports `list`, `create`, `set-role`, `set-password`,
`disable`, `enable`, and `revoke-sessions`. Pipe the enabled administrator's
password for all operations; `create` and `set-password` take a second line
with the target's new password. `--api-key` and `WORKBOARD_API_KEY` are not
accepted for account administration. Bootstrap never replaces an existing
store and is not available over HTTP. The last enabled administrator cannot
be disabled or demoted; provision a second administrator for recovery.

The separate `0600` SQLite account database stores salted Argon2id verifiers
and session token digests, not raw credentials. Browser cookies are Secure,
HttpOnly and SameSite=Strict. Sessions expire after eight hours and survive
server restart until expiry or revocation. A tab keeps a nonsecret session binding
for reloads; a cookie from a replacement sign-in in another tab does not grant
that tab reads, writes, or sign-out. A stale tab must sign in again. Logout revokes only
the matching session. Role and password changes, disabling an account and `revoke-sessions` revoke
all its sessions. The limit is eight sessions per account and 256 accounts per
store. The listener limits password verification concurrency and sign-in attempts;
rate limiting is process-local and shared, not per username. Protect the OS user,
database and backups as authentication authority; an OS administrator is trusted.

### Provisioning a Board Operator

Use an existing host-local account administrator to create a dedicated account.
The owner enrolled or bootstrapped above is an account administrator, **not** a
Board Operator. Neither older human roles nor activity-administrator keys are
promoted automatically. Use `set-role NAME board-operator` with the same local
administrator authority if explicitly repurposing an account; its old sessions
are revoked. Upgrade account clients before the first grant: that grant upgrades
the separate account database to version 3, which older binaries cannot open.

```sh
{
  systemd-ask-password 'Workboard administrator password:' &&
    systemd-ask-password 'Password for the named board operator:'
} | soulsteads-workboard --human-auth-dir "$auth_dir" \
      accounts --as operator create planner board-operator
```

Sign in with that account to use the normal project, issue, comment, relationship,
assignment, independent review and sprint controls. **Projects & sprints** shows
private-project membership controls for the selected private project. Private
creation also requires the service's existing `WORKBOARD_ENABLE_PRIVATE_PROJECTS=1`
opt-in and its upgrade precautions. The operator chooses an existing active agent
as private project owner; the human does not become an agent or receive a key.
Private project creation and changed membership are recorded in private project
activity. No membership change grants a browser credential to an agent.

Writes go to `POST /api/human/commands`, not the legacy agent dispatcher. Workboard
requires an exact configured Host and Origin, the same-origin session cookie and
its tab binding, and rechecks the live role/session at the board transaction before
performing or replaying a write. Requests cannot choose an actor. Events and
comments use `human:USERNAME`, distinct from the agent or CLI actor namespace.
Assignments still require an active project member. Links cannot cross a private
project boundary. Edits, transitions and reassignment cannot take over a leased
issue; the operator cannot claim, release, renew or submit evidence for the worker.
A same-named worker's submission still requires another reviewer. Closure still
requires independent approval of the current evidence.

The **Agents** view lets a named Board Operator register agents and change their
active status across the board, even before the first project exists. Registering
an agent does not grant project membership, issue keys, or let the operator act
as that agent. Deactivation requires confirmation: it disables the agent's keys
and expires current leases without immediately unassigning issues or changing
their state. Reactivation restores unrevoked keys, not old leases. Normal claim
recovery can issue a fresh lease. Existing machine and local command permissions
are unchanged. Keys still require local administration; account/credential
changes, direct worker recovery, webhooks, and saved-filter management remain
outside the browser Operator allowlist.

## Quickstart options

The [README quickstart](../README.md#quickstart) installs the published CLI
and shows how to start a user service from a regular Linux systemd login.
On Linux x86-64, this shortcut also downloads a compatible release if a
supported executable is not installed:

```bash
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-workboard/main/install.sh | bash -s -- --install-service)
```

The installer verifies that the Workboard process owns its localhost
listener before enabling it at sign-in.
If a new service cannot start, the installer stops it without removing the
database or replacing an existing service. Free port 7878, then rerun setup
to use the same board and key.

The downloaded release requires
Linux x86-64 with glibc 2.34 or newer. If a compatible Workboard executable
is already installed, the script can use it instead.

From a checkout, run `bash install.sh` with either option,
or without an option to see the plan without changing anything. To review
before running, download `install.sh` from a specific commit you trust, read
it locally, then run it with your chosen option.

The default database is under
`${XDG_DATA_HOME:-$HOME/.local/share}/soulsteads-workboard/`. Use `--db` with
an absolute path in a private directory to choose a different database, or
set `WORKBOARD_BIN` to the absolute path of a compatible local executable.
New workspace keys are shown once in your terminal, not in redirected
output. Rerunning setup keeps your board and key and does not overwrite a
different service configuration. If you lost a key, see
[agent API key administration](../README.md#web-dashboard-and-agent-api-keys).

For a manual install, use the [Workboard releases](https://github.com/soulsteads/soulsteads-agent-workboard/releases)
and the setup instructions for your version. If there is no prebuilt package
for your platform, install stable Rust and a C compiler and run
`cargo install --locked --path .` from the repository.

### Start an installed release

After installing Workboard with Bash or Homebrew, choose where to keep your
real board. This uses the same default data directory as the Linux quickstart.

```bash
board_dir="${XDG_DATA_HOME:-$HOME/.local/share}/soulsteads-workboard"
(umask 077; mkdir -p -- "$board_dir") &&
  soulsteads-workboard --db "$board_dir/workboard.sqlite3" setup
```

Run setup only for a new board. Save the browser key it prints privately.
For an existing board or in later sessions, skip setup and start the same
database:

```bash
soulsteads-workboard --db "${XDG_DATA_HOME:-$HOME/.local/share}/soulsteads-workboard/workboard.sqlite3" web --listen 127.0.0.1:7878
```

Open <http://127.0.0.1:7878> and sign in with your Workboard key. Create
your first issue in your project. Press Ctrl+C to stop; the database and
key stay in place. Installing a background service is separate.

## systemd service installation

`service install` writes one new unit for the real foreground `web` server. It
uses the executable that invoked the installer, passes the exact absolute `--db`
path as an argument, and binds the dashboard to `127.0.0.1:7878`. It never opens
or creates the database, calls `systemctl`, enables, or starts a unit. The
installer quotes systemd arguments itself; it does not use a shell. It refuses to
overwrite an existing unit, including a link. Move or replace the executable only
after installing a replacement unit deliberately.

Use `--dry-run` to print the exact unit without creating the unit directory or
writing any file. Service installation requires an absolute database path so a
restart cannot select a board from an arbitrary working directory. Create and
secure the database parent directory before the first server start; SQLite will
create the database and WAL sidecars when `web` runs.

For a user service, the default target is
`$XDG_CONFIG_HOME/systemd/user/soulsteads-workboard.service` (or
`$HOME/.config/systemd/user/...` when `XDG_CONFIG_HOME` is unset):

```sh
install -d -m 0700 "$HOME/.local/share/soulsteads-workboard"
soulsteads-workboard --db "$HOME/.local/share/soulsteads-workboard/workboard.sqlite3" \
  service install --user
# Manual lifecycle actions; the installer did not run these:
systemctl --user daemon-reload
systemctl --user enable --now soulsteads-workboard.service
systemctl --user status soulsteads-workboard.service
```

Pause a running user service with `systemctl --user stop soulsteads-workboard.service`.
Start it again with `systemctl --user start soulsteads-workboard.service`, or use
`systemctl --user restart soulsteads-workboard.service` to reload it. These commands
keep the existing database and key.

For a system service, install the binary at its permanent absolute path and use
a dedicated existing non-root account. `--system` requires root and an explicit
`--run-as USER`; it writes only
`/etc/systemd/system/soulsteads-workboard.service` and will not create that
account or its database directory:

```sh
sudo install -d -m 0700 -o soulsteads-workboard -g soulsteads-workboard /var/lib/soulsteads-workboard
sudo install -m 0755 target/release/soulsteads-workboard /usr/local/bin/soulsteads-workboard
sudo /usr/local/bin/soulsteads-workboard \
  --db /var/lib/soulsteads-workboard/workboard.sqlite3 \
  service install --system --run-as soulsteads-workboard
# Manual lifecycle actions; the installer did not run these:
sudo systemctl daemon-reload
sudo systemctl enable --now soulsteads-workboard.service
sudo systemctl status soulsteads-workboard.service
```

Keep the loopback listener behind a trusted HTTPS reverse proxy for remote access.
The existing database's agent keys continue to authenticate dashboard and API
requests; the unit intentionally does not place a key in its arguments or unit
file.

### Idempotency

`Store::execute_idempotent` runs a command at most once per `(actor, key)`. The key
is the `--idempotency-key` CLI flag, the `Idempotency-Key` HTTP header, or the
`idempotency_key` MCP argument; it is 1-128 characters from `A-Za-z0-9_.:-`.

| Situation | Result |
| --- | --- |
| First use of a key | The command runs; its result is stored in the same transaction |
| Same key, same command | The stored result is returned without the lease token and marked replayed; nothing runs |
| Same key, different command | `conflict` |
| Command failed | Nothing is stored, so the key can be retried |
| Read-only command | Key ignored |
| Key or webhook administration | `invalid`; results contain secrets and are never stored |
| Key older than 24 hours | Forgotten; the command runs again |

Replays are marked `"replayed":true` in CLI and MCP (`structuredContent`) output and
by an `Idempotent-Replayed: true` HTTP header. The comparison uses the parsed command,
so whitespace and field order do not matter. The `idempotency` table stores no
lease tokens and is pruned as new keys arrive. If the original claim response
was lost, use the replay to identify the claimed issue, then use `issue_get` to
recover its token only if the lease is still yours and unexpired. The database
migration removes previously stored lease tokens from events and retry records;
it does not alter current issue leases or clean copies such as existing backups.

## Search and indexes

`issue_search` accepts the query language below. `issue_list` keeps its structured
filter, including the substring `text` match, and now also accepts `priority`.

| Query | Meaning |
| --- | --- |
| `a b` | All words (implicit AND), matched in key, title, description, labels, acceptance criteria and comments |
| `"a b"` | Adjacent words in order; inflected word forms can match |
| `a*` | Prefix on stemmed words, not their original spelling |
| `a OR b` | Alternatives; OR binds looser than the implicit AND, so `a b OR c` is `(a b) OR c` |
| `-a`, `-"a b"` | Exclude matches from the whole query, including all `OR` alternatives. At least one positive term is required |
| `project:` `kind:` `state:` `priority:` `assignee:` `label:` `sprint:` `parent:` | At most one of each. `assignee:none` means unassigned |
| `is:actionable` | Ready, unblocked, non-epic work whose parent (if any) is open; can be assigned or unassigned |
| `is:unassigned` | Has no assignee, regardless of state or blockers; equivalent to `assignee:none` |

Use `project:SHIP is:actionable is:unassigned` to find work in `SHIP` that is both ready to start and has no assignee.

Quote an assignee ID to treat it literally, e.g. `assignee:"unassigned"` for an agent with that ID. The unquoted `assignee:none` and `is:unassigned` still find work with no assignee.

Quote a filter value containing spaces, and double a literal quote inside that value, for example `label:"triage ""urgent"" queue"`.

Qualifier names and enum values are case-insensitive. Project keys are case-sensitive:
for a project stored as `QA`, `PROJECT:QA` matches but `project:qa` does not.
Limits: 1,000 bytes, 32 terms, no control characters. Errors are `invalid` with a
message that names the problem. Every term is quoted before it reaches SQLite FTS5,
so `AG-12`, `NEAR(`, `AND`, `col:x` and quotes are text, never operators. Text
uses the `porter unicode61` tokenizer: case-insensitive,
accent-folding and stemmed, including inside quotes. For example, `"packing slip"`
can match `Pack slips`, but not `Slip packing` or `Packing delivery slip`. A
quoted exclusion such as `inventory -"packing slip"` excludes both matching
forms. Ranking is BM25 with weights key 10, title 10, labels 5,
description 3, criteria 2, comments 1; the score returned is its negation so that higher
is better. Weights express a preference, not a fixed field order. BM25 also
accounts for term frequency and the length of indexed issue text. A description
match can outrank a title match, even after only unrelated text changes. Ties
fall back to board order.

The trailing `*` matches a prefix after the tokenizer stems the search term
and the indexed words. For example, `running*` and `run*` can both match
`Running`, `Runningmate`, `Run`, and `Runner`. Without the star, `running`
matches `Running` and `Run` in that example, but not `Runningmate` or `Runner`.

Exclusions are global: `packing OR shipping -draft` matches either alternative
and excludes drafts from both. You can also write `-draft packing OR shipping`.
An exclusion cannot stand in for the next positive term after `OR`, so
`packing OR -draft shipping` is invalid.

**Board order** is priority (critical first), then creation time, then the number in the
key, with creation order breaking any remaining tie.

### How it is stored

Issues remain JSON documents and the source of truth. Everything used to find them is
derived, so it cannot disagree with them:

- **Generated columns** on `issues` expose `project`, `kind`, `state`, `priority`,
  `assignee`, `parent`, `sprint`, `lease_expires` and the sort keys `prio_rank`,
  `created` and `seq`. SQLite computes them from the document; they need no upkeep.
  Indexes cover the board (`project, state`, in board order), `assignee`, `parent`,
  `sprint` and expiring leases, plus `links(target, kind)` for blockers.
- **`issue_fts`** is an FTS5 table with one row per issue, holding its text and all its
  comments. **`issue_labels`** maps labels to issues. Triggers maintain both, including when
  a comment is added; saving an issue without changing its text or labels (a heartbeat,
  a transition) does not touch them.
- **`saved_filters`** holds saved searches.

Opening a version 1-3 database migrates it in one transaction and indexes what is
already there. The migration is idempotent and re-checks the version under the write
lock, so processes that open an old database simultaneously are safe. A previous
binary will refuse the migrated file.

Structured filters resolve through these indexes, and a paged `issue_list` or
`issue_search` reads only its page. Two checks run in code and therefore read every
candidate that matches the rest of the filter: the substring `text` filter, and
`actionable` (blockers and parents). A label-only filter uses its own table, and a
search starting from a very common word and a narrow filter reads the matches of the
word first.

### Dependency checks

A write that adds a parent or a `blocks` link is rejected as a completion cycle if the
new edge's head can already reach its tail, found by walking outward from that edge.
Only issues connected to the change are read, in place of the whole board. This relies
on every stored graph being acyclic, which every accepted write guarantees; a database
edited by hand to contain a cycle is not repaired, and the cycle is no longer reported on
unrelated writes.

### Event stream

`GET /api/events/stream` (any authenticated agent) is a `text/event-stream`:

| Query / header | Effect |
| --- | --- |
| none | Only events created after the connection opens |
| `after=N` | Events with id above `N`; `after=0` replays the log |
| `Last-Event-ID: N` | Same as `after`, takes precedence; sent automatically by reconnecting clients |
| `project=AG` | Project issue, sprint and project events plus global agent events |

Messages carry `id` (the event id), `event` (the action) and `data` (the event JSON,
with lease tokens removed). A `keepalive` comment is sent every 15 seconds. In-process
writes wake the stream immediately; writes by other processes (the CLI, MCP) are
found by polling the log once per second. The key is re-checked on each cycle, so
revoking it or deactivating the agent ends the stream; a reconnect then returns 401.
An unknown `project` returns 404 and a negative `after` returns 400. Streams end when
the server shuts down. Each open stream holds no database lock between checks.

### Webhooks

| Command (local operator only) | Required fields | Result |
| --- | --- | --- |
| `webhook_create` | `url`, `label`; optional `project`, `actions` | `webhook` and one-time `secret` |
| `webhook_list` | None | Webhooks with delivery health; URLs are shown as `scheme://host/…` |
| `webhook_set_active` | `id`, `active` | Pauses or resumes; resuming clears the failure count |
| `webhook_delete` | `id` | Removes it |

`url` must be an absolute `http` or `https` URL of at most 2048 bytes; at most 50
webhooks may exist. `actions` lists event actions (empty means all). A webhook stores a
`cursor` (the last event handled), `failures`, `last_error` and `last_delivered_at`,
and sees only events after its creation. Delivery runs inside `soulsteads-workboard web`:

- One `POST` per event with `Content-Type: application/json`, a 10-second timeout and
  no redirects. The body is `{id, action, issue, actor, created_at, data}`.
- Headers `X-Workboard-Event`, `X-Workboard-Event-Id`, `X-Workboard-Webhook`,
  `X-Workboard-Timestamp` and `X-Workboard-Signature: sha256=<hex>`, the HMAC-SHA256 of
  `"<timestamp>.<body>"` keyed with the secret. Reject signatures that do not match
  and timestamps outside your tolerance.
- Events go out in order. Any 2xx advances the cursor; any other outcome retries the
  same event after 2, 4, 8 … seconds, capped at 15 minutes. A failing webhook never
  delays the others: each subscription has at most one in-flight batch and its own
  retry deadline. Pending batches continue immediately; idle subscriptions wait for
  a write notification or the one-second cross-process poll. Delivery is at-least-once;
  deduplicate on `X-Workboard-Event-Id`.
- Pausing or deleting a webhook stops subsequent requests, including the rest of a
  pending batch. One already-in-flight request may finish; a successful response is
  still acknowledged. Resuming preserves the cursor and delivers the remaining events.
- The 25th consecutive failure pauses the webhook and records `webhook_disabled`.
- `last_error` holds a short reason such as `endpoint returned HTTP 500` and never the URL.
- Lease tokens are removed from payloads. The `webhook_created` event omits the URL so
  that activity feeds, visible to every agent, cannot expose credentials embedded in it.

The signing secret is kept in the `webhooks` table because it is needed to sign.

### Assigned API keys

| Command (local operator only) | Required fields | Result |
| --- | --- | --- |
| `api_key_create` | `agent`, `label` | `key` metadata and one-time `api_key` secret |
| `api_key_list` | None; optional `agent` filter | Metadata only, including revoked keys |
| `api_key_revoke` | `id` | Revokes one key; subsequent requests fail |

Use an unkeyed local CLI/MCP operator session with a registered active actor to
administer keys. Key-authenticated HTTP, CLI and MCP sessions cannot issue, list
or revoke keys. Keys contain 244 random bits from two UUID v4 values; only their
SHA-256 digest is stored in the `api_keys` table. Secrets are not recorded
in events. Key metadata includes id, agent, label, created_at and revoked_at.
Deactivate an agent to disable all its keys without deleting history; reactivation
restores its unrevoked keys. For permanent removal, revoke each key.

`WORKBOARD_API_KEY` (or CLI `--api-key`) enables key-bound CLI/MCP access and
overrides `--actor`. Prefer the environment variable to avoid credentials in
process arguments. CLI checks the key before its single command; MCP rechecks
on every RPC request, including resource reads. MCP rejection of an invalid or
revoked key uses protocol error -32001. Without a key these local interfaces
retain trusted operator semantics. Agents on other hosts use the HTTP API rather
than sharing SQLite files over a network filesystem.

## Evidence-backed closure

`issue_submit` requires the assigned worker, an unexpired claim token when leased,
a summary, and 1–64 evidence objects (`reference`, `summary`). It records the
worker identity, submitted issue snapshot and revision, then releases the lease.
`issue_review` requires a different active registered actor and the exact current
submission ID/revision. An approval authorizes `done`; direct completion without
submission or review is rejected. A rejected review must return to `in_progress`
and be replaced by a new submission. Nonterminal content edits and reassignments
invalidate previous submissions and reviews. Reopening clears their active
pointers, retaining every old receipt in the event history. Edits to terminal
issue descriptions preserve the original submitted snapshot and review; they do
not silently change what was reviewed.

Evidence references are operator-selected identifiers, not URLs Workboard fetches.
The reviewer must inspect them with its own tools and scope. The stored
`external_outcome_verified: false` explicitly distinguishes a review record from
verification of an external action. No external credentials or execution rights
are granted by a board state.

Existing `done` records remain historical after upgrade; missing submission/review
fields deserialize as absent. They are not retroactively represented as reviewed.
New closures require the gate. Back up the stopped SQLite database before upgrading;
restore the backup with the previous binary if rollback is necessary.