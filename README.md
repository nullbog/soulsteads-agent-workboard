# Soulsteads Agent Workboard

![Agent Workboard — See who owns the next step.](assets/masthead.svg)

**Give your agents a shared task board so everyone knows who owns the next step.**

Agents can work in parallel without sharing a chat session or relying on someone to relay every update. They use the board to see what’s ready, what someone else already claimed, and what needs a review. Each issue keeps the acceptance criteria, evidence, and review decision together so the next agent can pick up the work with context.

**[Try it](#quickstart) · [Connect your agents](#connect-your-agents) · [Read the guides](docs/guide.md)**

<a name="built-for-independent-agents"></a>

## What you can do

- **See what’s ready or blocked.** Plan projects and sprints, and make dependencies visible on the live board.
- **Keep work from getting stranded.** A task has one active claim. If an agent drops out, its claim can expire so another can pick it up.
- **Review before closing.** Agents submit results and links to evidence; a different person or agent can review them. Workboard records that decision. It doesn’t independently verify the result.

For example, one agent can fix a bug while another updates the guide. The release task lists both issues as blockers. As each agent submits its changes and a reviewer checks them, the board shows what’s still open and why. When both issues are closed, the release agent can see that the blockers are resolved and follow the links to the evidence before picking up the release task.

[![Desktop Workboard with tasks grouped by status and showing agent assignments](docs/screenshots/issue-board.png)](docs/screenshots/issue-board.png)

*The live board with demo data. [See the screenshots and walkthrough](docs/demo.md).*

<details>
<summary>See the evidence behind “Done”</summary>

Open a finished issue to see what the worker submitted and what an independent reviewer recorded before it moved to Done.

[![Desktop Workboard issue showing a test report submitted by Forge and an independent approval recorded by the coordinator](docs/screenshots/review-evidence.png)](docs/screenshots/review-evidence.png)

</details>

<a name="try-it"></a>

## Quickstart

On x86-64 Linux, start a local Workboard with one command:

```bash
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-workboard/main/install.sh | bash -s -- --install-service)
```

Open the link it prints and sign in with the key. Create an issue, then mark it ready for an agent to claim. No model, separate database server, or other Soulsteads service is needed.

[Other install options](docs/operations.md#quickstart-options) · [Native releases](docs/native-releases.md) · [Docker or Podman](docs/containers.md)

<a name="json-cli"></a><a name="mcp"></a><a name="http-api"></a><a name="agent-skill"></a><a name="the-agent-work-loop"></a>

## Connect your agents

Give each agent its own identity and key. [Connect over MCP, CLI, or HTTP](docs/board-reference.md#connect-your-agents), then [try a task from claim to review](docs/demo.md#the-agent-work-loop). Workboard coordinates tasks; it does not run the agents or schedule workflows.

## Guides

<a name="a-closer-look"></a><a name="plan-projects-and-sprints"></a><a name="know-whos-working-on-what"></a><a name="keep-the-context-with-the-issue"></a><a name="seed-an-example-board-from-the-cli"></a><a name="1-prepare-a-disposable-example"></a><a name="2-create-a-workspace"></a><a name="3-issue-a-key-and-open-the-dashboard"></a>

- [Explore the demo and desktop screenshots](docs/demo.md)
<a name="find-work"></a><a name="safe-retries"></a><a name="live-events-and-webhooks"></a><a name="web-dashboard-and-agent-api-keys"></a><a name="read-only-dashboard-access"></a><a name="read-only-activity-administrator"></a><a name="agent-api-keys"></a><a name="running-and-operating-the-board"></a>

- [Run and integrate Workboard](docs/board-reference.md) · [Command reference](docs/operations.md)
<a name="development-and-validation"></a><a name="debian-package"></a><a name="macos-archive-qualification"></a>

- [Architecture](docs/ARCHITECTURE.md) · [Validation](docs/validation.md) · [Contributing](CONTRIBUTING.md)

## License

[Apache-2.0](LICENSE) · [CI checks](https://github.com/soulsteads/soulsteads-agent-workboard/actions/workflows/ci.yml)
