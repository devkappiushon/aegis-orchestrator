# Roadmap

Six milestones, M0 to M5. Each milestone is testable on its own. Numbers in the README are filled in only after they are measured.

## M0: repository groundwork

- [x] LICENSE, README with problem, scope, quickstart and number placeholders
- [x] CONTRIBUTING.md, ROADMAP.md, docs/architecture.md
- [x] First good-first issues drafted in `docs/good-first-issues.md`
- [x] CI with `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
- [x] Workspace with `crates/aegis-core` and the `Decision` type with tests
- [ ] `cargo deny` license check in CI

## M1: durable runs

- [ ] Run state machine: one run is a sequence of steps
- [ ] Postgres checkpoints for each finished step
- [ ] Crash-resume test: kill the process mid-run, resume, count repeated side effects (goal: 0)

## M2: tool sandbox

- [ ] wasmtime sandbox for tool calls
- [ ] Fuel limit and memory cap per call
- [ ] Tests for a tool that loops and a tool that allocates too much

## M3: policy gate, guardrails and audit log

- [ ] Policy gate before every tool call with a small config file
- [ ] Tests that fail when the policy check is removed
- [ ] Prompt injection pattern check on tool output and PII scrub on logged text
- [ ] Append-only audit log for model calls, policy verdicts and tool calls

## M4: model backend and traces

- [ ] OpenAI-compatible model backend, wired to velox-serve for the demo
- [ ] OpenTelemetry traces for a step, a tool call and the policy check

## M5: console and launch

- [ ] Next.js console to list runs, open a run and move through steps like a timeline
- [ ] Live demo
- [ ] Measured numbers in the README
- [ ] Write-up and good-first issues for the next round
