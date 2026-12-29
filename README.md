# aegis-orchestrator

Aegis is the control plane for AI agent runs. It puts a policy gate and an audit trail around every tool call.

An operator who runs an agent needs three answers at any moment: what did the run do, why was each tool call allowed, and can I stop it or undo it. Without a record, these answers are guesses.

Aegis keeps run state in Postgres, checks a policy before each tool call, runs each tool in a wasmtime sandbox, and writes an append-only audit log. A run that crashes resumes at the last finished step and does not repeat a side effect.

## Status

Milestone M2: wasmtime tool sandbox and durable runs. `aegis-core` holds the `Decision` type, the run state machine, the store trait and the run executor. `aegis-postgres` implements the store on Postgres with SQL migrations in `migrations/`. A crash-resume test kills a worker connection mid run, resumes the run and checks that the side effect happens once. `aegis-sandbox` runs a wasm tool in a fresh store with a fuel limit and a memory cap per call, and plugs into the run executor as a `StepExecutor`. The other v0.1 parts are not built yet.

## Scope of v0.1

1. Durable run state machine in Rust. One run is a sequence of steps. Each step is checkpointed in Postgres. After a crash, the run resumes at the last finished step and never repeats a side effect.
2. Tool sandbox in wasmtime. Each tool runs as a wasm module with a fuel limit and a memory cap per call. A tool that loops or allocates too much dies and returns a clear error.
3. Policy gate before every tool call: allow, deny, or ask the operator. The rule set is a small config file. A denied call never reaches the sandbox.
4. Guardrails on text going in and out: a prompt injection pattern check on tool output before it goes back to the model, and a PII scrub on logged text.
5. Audit log: append-only records of each model call, policy verdict, tool call, its inputs, output hash, fuel used and duration. The console and the tests read only this log.
6. Model backend: any OpenAI-compatible endpoint. The demo points at velox-serve.
7. Console (Next.js): one page to list runs, open a run, and move through its steps like a timeline ("time travel") from the checkpoints and the audit log.
8. OpenTelemetry traces for a step, a tool call and the policy check.

Out of scope for v0.1: multi-tenant auth, hosted SaaS, a model gateway, a visual flow builder, GPU work.

## Architecture sketch

```
              +-------------------------------+
  operator -> |  console (Next.js, M5)        |
              +---------------+---------------+
                              |
                              v
              +-------------------------------+
              |  orchestrator (Rust)          |
              |  run state machine            |
              +---+-----------+-----------+---+
                  |           |           |
                  v           v           v
        +-----------+  +-------------+  +----------------+
        | policy    |  | wasmtime    |  | audit log      |
        | gate      |  | sandbox     |  | (append only)  |
        | allow /   |  | fuel limit  |  | model call,    |
        | deny /    |  | memory cap  |  | verdict, tool  |
        | ask       |  +-------------+  | call, hash     |
        +-----+-----+                   +--------+-------+
              |                                  ^
              v                                  |
        +-----------+                          |
        | guardrails|  injection and PII check  |
        +-----------+                          |
              |                                  |
              v                                  |
        +-----------------------------------------+
        | Postgres: runs, steps, checkpoints      |
        +-----------------------------------------+
              |
              v
        +-----------+
        | model     |  OpenAI-compatible endpoint,
        | backend   |  demo uses velox-serve
        +-----------+
```

See `docs/architecture.md` for each component.

## Numbers

Every value here is a placeholder until it is measured. M1 filled in the crash resume rows. M2 filled in the sandbox rows and the sandbox limit rows. The rest are still placeholders.

| Metric | Value |
| --- | --- |
| Policy check overhead per tool call, ms | TBD, measured later |
| Sandbox start time, ms | 0.69 (release build, WSL on DEADSKY, engine plus small WAT compile, mean of 20) |
| Fuel-limited tool call time, ms | 0.50 (release build, WSL on DEADSKY, default fuel limit, mean of 20) |
| Sandbox fuel limit per call | 1,000,000 units (default, override per call) |
| Sandbox memory cap per call | 16 MiB, 16,777,216 bytes (default, override per call) |
| Crash resume: repeated side effects after kill and resume | 0 |
| Checkpoints per finished step | 1 (3 checkpoints for a 3-step run) |
| Deterministic replay: same tool decisions from the same checkpoints | TBD, measured later |
| Guardrail latency per check, ms | TBD, measured later |
| End-to-end demo task with 3 tools, with velox in the loop | TBD, measured later |
| End-to-end demo task with 3 tools, without velox in the loop | TBD, measured later |

## Build and test

Requires a stable Rust toolchain.

```
cargo build
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

The state machine and sandbox unit tests run without a database or network. The sandbox tests use small WAT modules built in the test files.

The Postgres tests in `crates/aegis-postgres/tests` run when `AEGIS_TEST_DATABASE_URL` is set and print a SKIPPED line when it is not. To run them against a local Postgres:

```
docker run --rm -d --name aegis-test-postgres \
  -e POSTGRES_USER=postgres -e POSTGRES_PASSWORD=postgres \
  -e POSTGRES_DB=aegis_test -p 127.0.0.1:55432:5432 postgres:16

AEGIS_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:55432/aegis_test \
  cargo test --workspace
```

## License

Apache License 2.0. Copyright 2026 Adarsh Singh. See `LICENSE`.
