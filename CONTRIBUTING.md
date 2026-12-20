# Contributing to Agent Workboard

You’re welcome here. You don’t need to know the whole codebase or write code to help: a clear bug report, a tested example, or a documentation correction is enough.

## A good first contribution

Create a few tasks in a disposable board. A confusing state label, keyboard-navigation fix, or small test for a claim or handoff is a useful first contribution.

Use the [validation guide](docs/validation.md) for ways to exercise the CLI, MCP, and web UI. Do not use your production database.

If you’re not sure where to start, open an [issue](https://github.com/soulsteads/soulsteads-agent-workboard/issues) with what you tried and what you’d like to change. For a small, obvious fix, it’s fine to open a pull request directly. For a larger design or behavior change, start a discussion in an issue before investing a lot of time.

## Send a pull request

1. Fork the repository and create a branch from `main`.
2. Keep the change focused. Include a test or docs update where it will help the next person.
3. Open a PR against `main`. Say what changed, why, and what you verified. Link the issue if there is one. A draft PR is fine, especially if you want feedback early.

For UI changes, include the viewport and what you clicked. For claim or review changes, describe which actor took each step and what should have happened.

For a bug report, include the version or commit, the steps to reproduce, and what you expected instead. Use disposable data. Don’t post access tokens, private logs, or security-sensitive reproductions in a public issue; ask a maintainer how to share them privately.

## Check your change locally

From the repository root, run:

```sh
cargo fmt --check
cargo test --locked
```

You don’t need to run the whole CI matrix for a first PR. If you couldn’t run a relevant check, just say which one and why. See the [CI workflow](.github/workflows/ci.yml) for the full setup. Contributions follow the repository’s [license](LICENSE).
