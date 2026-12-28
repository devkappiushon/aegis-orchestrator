# Good first issues

Five draft issues for later contributors. None of these are open on GitHub yet. Open them one at a time and keep each one small.

## 1. Add a cargo deny license check to CI

**What to build:** Add `cargo deny` to `.github/workflows/ci.yml`. Add a `deny.toml` with an allow-list of permissive licenses that includes Apache-2.0 and MIT. Fail CI when a dependency has a license outside the list.

**Done when:** CI runs `cargo deny check licenses` on every push and pull request, and a test dependency with a blocked license fails the job.

## 2. Add a StepId type in aegis-core

**What to build:** Add a `StepId` newtype in `crates/aegis-core` that wraps a `u64`. Give it `Display` and a `parse` function that rejects 0. Add tests for valid ids, 0 and non-numeric text.

**Done when:** `cargo test` passes with tests for `Display` and `parse`, and `cargo clippy --all-targets -- -D warnings` is clean.

## 3. Add a FuelLimit config struct with validation

**What to build:** Add a `SandboxLimits` struct in `crates/aegis-core` with `fuel` and `memory_bytes` fields. Add a constructor that rejects 0 for either field. Add tests for valid values, zero fuel and zero memory.

**Done when:** The constructor returns an error for 0 fuel or 0 memory, and tests cover all three cases.

## 4. Add an audit record struct with an output hash helper

**What to build:** Add an `AuditRecord` struct in `crates/aegis-core` with run id, step id, event type, duration and output hash. Add a helper that hashes a byte slice with SHA-256 and returns a hex string. Add a test with a known input and expected hash.

**Done when:** The hash test passes with a fixed input, and the struct derives the traits needed for serialization later.

## 5. Add a sample policy config file and parser tests

**What to build:** Add an example policy config file under `examples/policy.toml` with an allow-list and a deny-list. Add a parser in `crates/aegis-core` that loads the two lists and passes them to `decide`. Add a test that checks a denied tool wins over the allow-list.

**Done when:** The parser reads the example file, `cargo test` covers allow, deny and ask from file input, and no new dependency is added unless it is needed for TOML.
