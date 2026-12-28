# Architecture

Aegis is the control plane for runs of an AI agent that calls tools. It records what the run did, why each tool call was allowed, and how to stop or undo it.

v0.1 has these parts: a durable run state machine, Postgres checkpoints, a policy gate, a wasmtime tool sandbox, guardrails, an append-only audit log, a model backend and a console. This file describes the planned design. Only the `Decision` type exists in code today.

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

A run is one task given to an agent. A run has an identity, an input, a status and a sequence of steps. A run status is one of running, waiting for approval, finished or failed.

The run state machine in Rust owns all changes to a run. Nothing else writes run state.

## Steps

A step is one unit of work inside a run: a model call, a policy check or a tool call. Steps are ordered and numbered.

A tool step has a tool name, an input, a policy verdict and a result. A tool step runs only after the policy gate returns `Allow` or the operator approves an `Ask`.

## Checkpoints

Each finished step is saved as a checkpoint in Postgres in the same transaction that marks the step done. On start, the orchestrator loads the last finished step and continues from the next one. A step that already has a checkpoint is never run again, so a side effect happens once.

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
- Crash resume: kill the process mid-run, resume, count repeated side effects.
- Deterministic replay: run the same checkpoints twice, compare tool decisions.
- Guardrail latency: time around each guardrail check.
- End-to-end: one demo task with 3 tools, with and without velox-serve in the loop.
