# Changelog

## 0.5.0

- Provide native Linux x86-64 and ARM64 and macOS Intel and Apple Silicon release archives, with Debian packages on both Linux architectures.
- Stage and verify the complete six-file release collection and checksum manifest before publishing.
- Validate installed first-run behavior, durable SQLite state, and the dashboard after restart.
- Keep existing Linux service bootstrap and Apple Silicon local archive workflows available.

## 0.4.0 (unreleased)

Changes since [v0.3.0](https://github.com/soulsteads/soulsteads-agent-workboard/releases/tag/v0.3.0).

### Added

- Manage projects, sprints, and issues from the web workspace with an active
  agent key. Submit evidence and record an independent review for unleased work.
- Sign in with a read-only dashboard key. Activity administrators can also browse
  the workspace and see activity across projects without using an agent identity.
- Support MCP `2026-07-28` over stdio with per-request metadata and client
  discovery, while retaining the legacy initialization handshake.
- Build an amd64 Debian package for local installation. The release workflow
  provides the `.deb` as a test artifact on pull requests and manual runs;
  published releases get the Linux x86-64 archive and checksums.

### Changed

- Refresh the web dashboard with the original dark teal sidebar and a matching
  header. The new README screenshots use a disposable workspace and exercise
  the real submission and review workflow.
- Clarify that project search keys are case-sensitive.

### Security

- Omit lease tokens from shared views, events, and stored retry responses.
  Upgrades remove tokens from existing event and retry records without rotating
  active leases or changing existing backups.

## 0.3.0

Changes since [`v0.1.0`](https://github.com/soulsteads/soulsteads-agent-workboard/releases/tag/v0.1.0), whose peeled commit is [`f11ca5b`](https://github.com/soulsteads/soulsteads-agent-workboard/commit/f11ca5bce1f9ffdaa767c440a21dd419521d5d16). The prior 0.2.0 entry was a draft, not a published release.

### Highlights

- **Executable:** install and invoke the CLI as `soulsteads-workboard`; crate, SQLite database, `WORKBOARD_*` settings, MCP names, and HTTP API identities are unchanged.
- **systemd:** add `service install --user|--system [--run-as USER] [--dry-run]`. It renders or creates one non-overwriting unit for the foreground loopback server and never opens a database, invokes a service manager, enables, or starts a service.
- **Containers and releases:** add non-root Docker/Podman deployment guidance and release asset builds for published GitHub releases.
- **Review closure:** require submitted evidence and an independent review before new work can complete.
- **SQLite startup:** retry temporary lock contention when enabling WAL so concurrent openers can finish upgrading an older board.

### Included commits

All commits already on the public default branch in this release range, before this version update. Unmerged branches are not included.

- [`9833be9`](https://github.com/soulsteads/soulsteads-agent-workboard/commit/9833be988577718aa96d21cf3be521015361b8b2) Require evidence and independent review for Workboard completion
- [`143704c`](https://github.com/soulsteads/soulsteads-agent-workboard/commit/143704cf433349ae80592200600e80f66307fcfc) chore(release): prepare v0.2.0
- [`cd16201`](https://github.com/soulsteads/soulsteads-agent-workboard/commit/cd162017a9835671efd665b4549cdb07f78259ba) feat: add Docker and Podman deployment
- [`8c2d093`](https://github.com/soulsteads/soulsteads-agent-workboard/commit/8c2d0937f952c6f0537aea7c785a3bb06ec65b3d) docs: require Docker 28 for loopback publishing
- [`8d60296`](https://github.com/soulsteads/soulsteads-agent-workboard/commit/8d60296e4d5c28f1f29eeb47721d073d7259895d) ci: build assets when a GitHub release is published
