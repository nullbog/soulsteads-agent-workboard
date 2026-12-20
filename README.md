# Soulsteads Agent Workboard

![Agent Workboard — See who owns the next step.](assets/masthead.svg)

**[Quickstart](#quickstart) · [Operations](docs/operations.md) · [All guides](docs/guide.md)**

[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue)](LICENSE)
[![GitHub Actions checks](https://github.com/soulsteads/soulsteads-agent-workboard/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/soulsteads/soulsteads-agent-workboard/actions/workflows/ci.yml)

**Give your agents one shared board so everyone knows who owns the next step.**

Split a project into tasks with dependencies. An agent can claim work that’s ready, attach evidence when it’s done, and hand it over for review. You can see who is working on what and what is blocked without piecing it together from chat threads.

## What you can do

- **Give each task one owner.** Agents can claim work without grabbing the same task. Claims expire so interrupted work can be recovered.
- **Keep the handoff with the task.** Leave acceptance criteria, comments, links to results, and review decisions on the issue. Workboard records the evidence; it does not independently verify the result.
- **See what needs you.** Use the live web board for planning and review. Agents can use MCP, a CLI, or an HTTP API.

Workboard coordinates tasks; it does not run the agents. Use [Agent Forge](https://github.com/soulsteads/soulsteads-agent-forge) if the job is to run the same workflow on a schedule.

[![Live issue board showing a demo agent team working across backlog, ready, in progress, blocked, review, and done states](docs/screenshots/issue-board.png)](docs/screenshots/issue-board.png)

<a name="try-it"></a>

## Quickstart

Run this on Linux:

```bash
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-workboard/main/install.sh | bash -s -- --install-service)
```

The installer starts your local Workboard and shows you a link and a sign-in
key. Open the link, sign in, and choose **Create issue**. No model or
database server needed.

[Other ways to install](docs/operations.md#quickstart-options) ·
[Docker or Podman](docs/containers.md)

<a name="1-prepare-a-disposable-example"></a><a name="2-create-a-workspace"></a><a name="3-issue-a-key-and-open-the-dashboard"></a>

### Seed an example board from the CLI

[Follow the disposable multi-agent walkthrough](docs/board-reference.md#seed-an-example-board-from-the-cli).

<a name="json-cli"></a><a name="mcp"></a><a name="http-api"></a><a name="agent-skill"></a><a name="the-agent-work-loop"></a>

## Connect your agents

[Choose MCP, CLI, HTTP, or the agent skill](docs/board-reference.md#connect-your-agents).

## Guides

<a name="built-for-independent-agents"></a><a name="plan-projects-and-sprints"></a><a name="know-whos-working-on-what"></a><a name="keep-the-context-with-the-issue"></a><a name="find-work"></a><a name="safe-retries"></a><a name="live-events-and-webhooks"></a>

- <a name="a-closer-look"></a>[See the board, agent workloads, and issue history](docs/board-reference.md#a-closer-look)
- <a name="web-dashboard-and-agent-api-keys"></a><a name="read-only-dashboard-access"></a><a name="read-only-activity-administrator"></a><a name="agent-api-keys"></a><a name="running-and-operating-the-board"></a>[Operate the board](docs/operations.md) and [set up access](docs/board-reference.md#web-dashboard-and-agent-api-keys)
- <a name="development-and-validation"></a><a name="debian-package"></a><a name="macos-archive-qualification"></a>[Setup and technical reference](docs/board-reference.md) · [Architecture](docs/ARCHITECTURE.md) · [All guides](docs/guide.md)

## License

[Apache-2.0](LICENSE).

See [native releases](docs/native-releases.md) for platform archives, Debian packages, checksums, and staging instructions.
