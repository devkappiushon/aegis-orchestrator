# Contributing to aegis-orchestrator

Thanks for your interest. This project is small on purpose. Changes should be easy to review and easy to test.

## Before you start

Open an issue or comment on an existing one before a large change. For a small fix, a pull request is fine.

Read `docs/architecture.md` and `ROADMAP.md` first. The roadmap shows what is in scope for v0.1 and what is not.

## Development setup

Install a stable Rust toolchain, then run:

```
cargo build
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

All four commands must pass. CI runs the same checks on every push and pull request.

## Ground rules

- Keep each change small and focused. One topic per pull request.
- Add a unit test for new logic. Tests must fail when the logic is removed.
- Use plain English in code comments, docs and commit messages. No em dashes.
- Do not add a new dependency without a clear reason in the pull request.
- Write commit messages in the imperative mood, for example: "Add fuel limit to sandbox config".
- Keep the scope of v0.1 in mind. Features outside v0.1 wait for a later milestone.

## License

By contributing you agree that your contributions are licensed under the Apache License 2.0. See `LICENSE`.
