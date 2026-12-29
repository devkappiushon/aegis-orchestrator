//! Run step executor that calls wasm tools through the sandbox.

use std::collections::HashMap;

use aegis_core::{Run, Step, StepExecutor, StepOutput};

use crate::{SandboxLimits, WasmTool};

/// One wasm tool call made by a run step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStep {
    /// Name of a tool registered in the executor.
    pub tool: String,
    /// Name of the exported wasm function to call.
    pub export: String,
    /// Arguments passed to the export. All must be i32.
    pub args: Vec<i32>,
    /// Limits for this call. `None` uses the tool's default limits.
    pub limits: Option<SandboxLimits>,
}

/// Step executor that maps a step name to a wasm tool call.
///
/// A step with no registered call finishes with a plain checkpoint. A failed
/// tool call returns the sandbox error text. The run executor marks the step
/// and the run failed and keeps the error text in the returned error.
pub struct SandboxStepExecutor {
    tools: HashMap<String, WasmTool>,
    steps: HashMap<String, ToolStep>,
}

impl SandboxStepExecutor {
    /// Create an empty executor.
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
            steps: HashMap::new(),
        }
    }

    /// Register a compiled wasm tool under a name.
    pub fn register_tool(&mut self, name: impl Into<String>, tool: WasmTool) {
        self.tools.insert(name.into(), tool);
    }

    /// Register the tool call for a run step, keyed by the step name.
    pub fn register_step(&mut self, step_name: impl Into<String>, call: ToolStep) {
        self.steps.insert(step_name.into(), call);
    }
}

impl Default for SandboxStepExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl StepExecutor for SandboxStepExecutor {
    fn execute(&mut self, _run: &Run, step: &Step) -> Result<StepOutput, String> {
        let Some(call) = self.steps.get(&step.name) else {
            return Ok(StepOutput {
                state: format!("step {} finished", step.name),
                side_effect: None,
            });
        };
        let tool = self
            .tools
            .get(&call.tool)
            .ok_or_else(|| format!("unknown tool `{}`", call.tool))?;
        let result = match call.limits {
            Some(limits) => tool.call_i32_with_limits(&call.export, &call.args, limits),
            None => tool.call_i32(&call.export, &call.args),
        }
        .map_err(|err| format!("sandbox error: {err}"))?;
        Ok(StepOutput {
            state: format!("tool={} export={} result={result}", call.tool, call.export),
            side_effect: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aegis_core::{
        execute_run, Checkpoint, RunId, RunStatus, RunStore, StateError, StepStatus, StoreError,
    };
    use std::time::{Duration, SystemTime};

    type Key = RunId;

    #[derive(Default)]
    struct MemoryStore {
        runs: HashMap<String, Run>,
        checkpoints: Vec<Checkpoint>,
    }

    impl RunStore for MemoryStore {
        fn create_run(&mut self, run: &Run) -> Result<(), StoreError> {
            self.runs.insert(run.id.to_string(), run.clone());
            Ok(())
        }

        fn load_run(&mut self, run_id: &Key) -> Result<Option<Run>, StoreError> {
            Ok(self.runs.get(run_id.as_str()).cloned())
        }

        fn set_run_status(
            &mut self,
            run_id: &Key,
            next: RunStatus,
            now: SystemTime,
        ) -> Result<Run, StoreError> {
            let run = self
                .runs
                .get_mut(run_id.as_str())
                .ok_or_else(|| StoreError::NotFound(run_id.to_string()))?;
            run.transition(next, now)?;
            Ok(run.clone())
        }

        fn start_step(
            &mut self,
            run_id: &Key,
            step_index: u32,
            now: SystemTime,
        ) -> Result<Run, StoreError> {
            let run = self
                .runs
                .get_mut(run_id.as_str())
                .ok_or_else(|| StoreError::NotFound(run_id.to_string()))?;
            if run.status == RunStatus::WaitingForTool {
                run.transition(RunStatus::Running, now)?;
            }
            if run.status != RunStatus::Running {
                return Err(StateError::RunNotRunning(run.status).into());
            }
            run.start_step(step_index, now)?;
            Ok(run.clone())
        }

        fn complete_step(
            &mut self,
            run_id: &Key,
            step_index: u32,
            state: &str,
            _side_effect: Option<&str>,
            now: SystemTime,
        ) -> Result<Checkpoint, StoreError> {
            let run = self
                .runs
                .get_mut(run_id.as_str())
                .ok_or_else(|| StoreError::NotFound(run_id.to_string()))?;
            run.finish_step(step_index, now)?;
            let checkpoint = Checkpoint {
                run_id: run_id.clone(),
                step_index,
                state: state.to_string(),
                created_at: now,
            };
            self.checkpoints.push(checkpoint.clone());
            Ok(checkpoint)
        }

        fn fail_step(
            &mut self,
            run_id: &Key,
            step_index: u32,
            _state: &str,
            now: SystemTime,
        ) -> Result<Run, StoreError> {
            let run = self
                .runs
                .get_mut(run_id.as_str())
                .ok_or_else(|| StoreError::NotFound(run_id.to_string()))?;
            run.fail_step(step_index, now)?;
            Ok(run.clone())
        }

        fn checkpoints(&mut self, run_id: &Key) -> Result<Vec<Checkpoint>, StoreError> {
            Ok(self
                .checkpoints
                .iter()
                .filter(|checkpoint| checkpoint.run_id == *run_id)
                .cloned()
                .collect())
        }
    }

    const ADD_WAT: &str = r#"
(module
  (func (export "add") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.add))
"#;

    const SPIN_WAT: &str = r#"
(module
  (func (export "spin") (result i32)
    (loop $forever
      br $forever)
    i32.const 0))
"#;

    fn test_run(steps: &[&str]) -> Run {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        Run::new(RunId::new("run-1").unwrap(), steps, now).unwrap()
    }

    #[test]
    fn tool_step_returns_value_and_run_finishes() {
        let sandbox = crate::ToolSandbox::new().unwrap();
        let add = sandbox.load_wat(ADD_WAT, SandboxLimits::default()).unwrap();
        let mut executor = SandboxStepExecutor::new();
        executor.register_tool("add", add);
        executor.register_step(
            "tool_add",
            ToolStep {
                tool: "add".to_string(),
                export: "add".to_string(),
                args: vec![2, 3],
                limits: None,
            },
        );

        let mut store = MemoryStore::default();
        let run = test_run(&["plan", "tool_add"]);
        store.create_run(&run).unwrap();

        let finished = execute_run(&mut store, &run.id, &mut executor).unwrap();

        assert_eq!(finished.status, RunStatus::Done);
        let checkpoints = store.checkpoints(&run.id).unwrap();
        assert_eq!(checkpoints.len(), 2);
        assert!(checkpoints[1].state.contains("result=5"));
    }

    #[test]
    fn failed_tool_step_fails_run_with_sandbox_error() {
        let sandbox = crate::ToolSandbox::new().unwrap();
        let spin = sandbox
            .load_wat(
                SPIN_WAT,
                SandboxLimits {
                    fuel: 10_000,
                    ..SandboxLimits::default()
                },
            )
            .unwrap();
        let mut executor = SandboxStepExecutor::new();
        executor.register_tool("spin", spin);
        executor.register_step(
            "tool_spin",
            ToolStep {
                tool: "spin".to_string(),
                export: "spin".to_string(),
                args: vec![],
                limits: None,
            },
        );

        let mut store = MemoryStore::default();
        let run = test_run(&["plan", "tool_spin"]);
        store.create_run(&run).unwrap();

        let err = execute_run(&mut store, &run.id, &mut executor).unwrap_err();

        match err {
            StoreError::Execution(message) => {
                assert!(
                    message.contains("fuel exhausted"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected execution error, got {other:?}"),
        }
        let failed = store.load_run(&run.id).unwrap().unwrap();
        assert_eq!(failed.status, RunStatus::Failed);
        assert_eq!(failed.steps[0].status, StepStatus::Done);
        assert_eq!(failed.steps[1].status, StepStatus::Failed);
        assert_eq!(store.checkpoints(&run.id).unwrap().len(), 1);
    }
}
