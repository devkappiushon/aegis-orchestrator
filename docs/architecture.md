# Architecture

Aegis is the control plane for runs of an AI agent that calls tools. It records what the run did, why each tool call was allowed, and how to stop or undo it.

v0.1 has these parts: a durable run state machine, Postgres checkpoints, a policy gate, a wasmtime tool sandbox, guardrails, an append-only audit log, a model backend and a console. This file describes the design. In code today: the `Decision` type, the M1 run state machine, the run executor and the Postgres store.

```
console (Next.js)
      |
      v
orchestrator (Rust)
      |
      +-- run state machine ----+-- Postgres: runs, steps, checkpoints
      |                         +-- audit log: append-only records
      |
      +-- policy gate (allow, deny, ask)
      |
      +-- guardrails (injection check, PII scrub)
      |
      +-- wasmtime sandbox (fuel limit, memory cap)
      |
      +-- model backend (OpenAI-compatible, demo: velox-serve)
```

## Runs

A run is one task given to an agent. A run has an identity, an ordered list of steps, a status and created and updated times. A run status is one of:

- `pending`: the run is created and no step has started.
- `running`: a step is in progress.
- `waiting_for_tool`: a step finished and the run waits for the next step.
- `done`: every step finished.
- `failed`: the run stopped because of an error.

Allowed transitions:

- `pending` to `running` or `failed`
- `running` to `waiting_for_tool`, `done` or `failed`
- `waiting_for_tool` to `running` or `failed`

`done` and `failed` are terminal. Every other transition returns an error.

The run state machine in Rust owns all changes to a run. Nothing else writes run state. The code is in `crates/aegis-core/src/run.rs`.

## Steps

A step is one unit of work inside a run: a model call, a policy check or a tool call. Steps are ordered and numbered from 0. A step has an index, a name, a status and created and updated times. A step status is one of `pending`, `running`, `done` or `failed`.

A tool step has a tool name, an input, a policy verdict and a result. A tool step runs only after the policy gate returns `Allow` or the operator approves an `Ask`.

A step left `running` with no checkpoint means the worker crashed during that step. Resume runs that step again.

## Checkpoints

Each finished step is saved as a checkpoint in Postgres in the same transaction that marks the step done. The schema lives in `migrations/0001_init.sql`:

- `runs`: run id, status, created time, updated time.
- `steps`: run id, step index, name, status, created time, updated time.
- `checkpoints`: run id, step index, state blob, created time. One row per finished step.
- `side_effects`: run id, effect key, applied time. One row per applied external side effect.

The store trait is in `crates/aegis-core/src/store.rs`. The Postgres store is in `crates/aegis-postgres`.

Every state change is one transaction. `complete_step` updates the step to `done`, writes the checkpoint, writes the optional side effect row and moves the run status, all in one transaction. A crash before the commit leaves all of it undone, so the step runs again on resume.

## Resume flow

1. Load the run and its steps from Postgres.
2. Find the first step that is not `done`. Done steps are always a prefix. A done step after an unfinished step is an error.
3. If every step is done, return the run.
4. Move the run to `running` if it is `pending` or `waiting_for_tool`.
5. Mark the next step `running`.
6. Execute the step. On success, call `complete_step`. On error, mark the step and run `failed`.
7. Repeat from step 2.

A step with a checkpoint is never executed again, so a side effect applied with its checkpoint happens once. The crash-resume test in `crates/aegis-postgres/tests/crash_resume.rs` starts a 3-step run with a tool side effect, terminates the worker backend pid while the tool step is in flight, resumes from the last checkpoint and checks that the run finishes with one side effect row and 3 checkpoints.

## Policy gate

The policy gate runs before every tool call. It reads a small config file with an allow-list and a deny-list and returns one of three verdicts:

- `Allow`: the tool call goes to the sandbox.
- `Deny`: the tool call stops here and never reaches the sandbox.
- `Ask`: the run pauses and waits for the operator.

The deny-list wins over the allow-list. A tool that is in neither list gets `Ask`. The verdict and its reason are written to the audit log.

## Sandbox

Each tool runs as a wasm module inside wasmtime, in its own store with a fuel limit and a memory cap per call. The module has no host file system, no environment variables and no sockets. A module that runs out of fuel or memory dies and returns a clear error to the step. The step records fuel used and duration.

## Guardrails

Two checks guard the text:

- A prompt injection pattern check on tool output before the text goes back to the model.
- A PII scrub on text before it is written to the log.

Both checks run in the orchestrator, not in the sandbox.

## Audit log

The audit log is append-only. Each record covers a model call, a policy verdict or a tool call. A record holds the run and step id, the event type, inputs, an output hash, fuel used and duration. Text fields are scrubbed before write. The console and the tests read only this log and the checkpoints.

## Model backend

The model backend is any OpenAI-compatible HTTP endpoint. The orchestrator sends chat completion requests and reads the tool calls from the reply. For the demo the endpoint is `velox-serve`, a local model server. Nothing in the orchestrator is specific to velox-serve: the base URL and model name come from config.

## Number measurement points

Each metric in the README table maps to one place:

- Policy check overhead: time around the policy gate call.
- Sandbox start and fuel-limited call time: time around sandbox start and the tool call.
- Crash resume: kill the process mid-run, resume, count repeated side effects. Measured in M1: 0 repeated side effects, 3 checkpoints for a 3-step run (1 per finished step).
- Deterministic replay: run the same checkpoints twice, compare tool decisions.
- Guardrail latency: time around each guardrail check.
- End-to-end: one demo task with 3 tools, with and without velox-serve in the loop.
