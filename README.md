# aegis-orchestrator

Aegis is the control plane for AI agent runs. It puts a policy gate and an audit trail around every tool call.

An operator who runs an agent needs three answers at any moment: what did the run do, why was each tool call allowed, and can I stop it or undo it. Without a record, these answers are guesses.

Aegis keeps run state in Postgres, checks a policy before each tool call, runs each tool in a wasmtime sandbox, and writes an append-only audit log. A run that crashes resumes at the last finished step and does not repeat a side effect.

## Status

Milestone M0: repository groundwork. The workspace has one crate, `aegis-core`, with the `Decision` type for policy verdicts. There is no runtime code yet.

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

Every value here is a placeholder. Each number is measured in a later milestone and then filled in.

| Metric | Value |
| --- | --- |
| Policy check overhead per tool call, ms | TBD, measured later |
| Sandbox start time, ms | TBD, measured later |
| Fuel-limited tool call time, ms | TBD, measured later |
| Crash resume: repeated side effects after kill and resume | TBD, measured later |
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

## License

Apache License 2.0. Copyright 2026 Adarsh Singh. See `LICENSE`.
