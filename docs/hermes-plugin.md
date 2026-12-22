# Workboard for Hermes Agent

The native `workboard` plugin registers two read-only tools in Hermes:

| Tool | Argument | Result |
| --- | --- | --- |
| `workboard_overview` | `project` (for example `AG`) | Current project snapshot: issues, sprints, and recent activity |
| `workboard_issue_get` | `key` (for example `AG-42`) | Issue details, blockers, links, children, and recent history |

The plugin uses Workboard's authenticated HTTP observer API. It does not need an MCP server, a local Workboard binary, or the SQLite database. It cannot claim, edit, comment on, or close issues. For workflow writes, use an explicitly authorized [Workboard agent connection](board-reference.md#connect-your-agents).

## Install in one Hermes profile

Use a current Hermes Agent build. From this repository, copy `plugins/workboard` to `plugins/workboard` inside the **target Hermes profile home**. Only do this in a profile whose users and enabled platforms are allowed to read that board. Use `hermes --profile PROFILE config path` to locate the profile if needed.

Merge this into that profile's `config.yaml` (preserve any existing plugin entries):

```yaml
plugins:
  entries:
    workboard:
      settings:
        url: https://workboard.example.com
```

Set `WORKBOARD_HERMES_TOKEN` in that profile's `.env` using the **raw** credential, not its SHA-256 digest. Prefer a [read-only Workboard viewer key](board-reference.md#read-only-dashboard-access) when that board-wide viewing scope is appropriate. Do not use an activity administrator key. Use HTTPS for remote servers. Local Workboard can use `http://127.0.0.1:7878`. Configure the origin only, without an API path, query string, or embedded credentials.

Run `hermes --profile PROFILE plugins enable workboard`, then start a new session after the gateway has applied the configuration. Check `hermes --profile PROFILE plugins list`, then ask Hermes to read a known issue. If the profile has a customized toolset list, make sure `workboard` is enabled on the intended platform. To remove access, run `hermes --profile PROFILE plugins disable workboard` and remove the profile credential.

The plugin does not cache board results, follow redirects, or use environment-configured HTTP proxies. It reports authentication and transport failures without returning raw error bodies. Responses above 1 MiB are rejected; use a single-issue read if a large overview does not fit.
