//! Store trait, checkpoints and the run executor.

use std::error::Error;
use std::fmt;
use std::time::SystemTime;

use crate::run::{Run, RunId, RunStatus, StateError, Step, StepStatus};

/// One checkpoint saved when a step finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    /// Run that owns the step.
    pub run_id: RunId,
    /// Index of the finished step.
    pub step_index: u32,
    /// State blob saved with the checkpoint.
    pub state: String,
    /// When the checkpoint was written.
    pub created_at: SystemTime,
}

/// Errors from a run store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The run does not exist.
    NotFound(String),
    /// A state machine rule was broken.
    InvalidState(StateError),
    /// The storage backend failed.
    Backend(String),
    /// The step executor failed.
    Execution(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "run not found: {id}"),
            Self::InvalidState(err) => write!(f, "{err}"),
            Self::Backend(message) => write!(f, "store backend error: {message}"),
            Self::Execution(message) => write!(f, "step execution error: {message}"),
        }
    }
}

impl Error for StoreError {}

impl From<StateError> for StoreError {
    fn from(value: StateError) -> Self {
        Self::InvalidState(value)
    }
}

/// Durable storage for runs, steps and checkpoints.
///
/// Every method is one atomic operation. `complete_step` saves the step result,
/// the checkpoint and the optional side effect in one transaction.
pub trait RunStore {
    /// Save a new run and all of its steps.
    fn create_run(&mut self, run: &Run) -> Result<(), StoreError>;

    /// Load a run and its steps. Returns `None` when the run is missing.
    fn load_run(&mut self, run_id: &RunId) -> Result<Option<Run>, StoreError>;

    /// Change the run status through the state machine.
    fn set_run_status(
        &mut self,
        run_id: &RunId,
        next: RunStatus,
        now: SystemTime,
    ) -> Result<Run, StoreError>;

    /// Mark a step as running and move the run to running.
    fn start_step(
        &mut self,
        run_id: &RunId,
        step_index: u32,
        now: SystemTime,
    ) -> Result<Run, StoreError>;

    /// Mark a step done, write its checkpoint, apply the optional side effect,
    /// and move the run to the next status. All in one transaction.
    fn complete_step(
        &mut self,
        run_id: &RunId,
        step_index: u32,
        state: &str,
        side_effect: Option<&str>,
        now: SystemTime,
    ) -> Result<Checkpoint, StoreError>;

    /// Mark a step failed and move the run to failed.
    fn fail_step(
        &mut self,
        run_id: &RunId,
        step_index: u32,
        state: &str,
        now: SystemTime,
    ) -> Result<Run, StoreError>;

    /// List the checkpoints of a run in step order.
    fn checkpoints(&mut self, run_id: &RunId) -> Result<Vec<Checkpoint>, StoreError>;
}

/// Output of one executed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutput {
    /// State blob saved in the checkpoint.
    pub state: String,
    /// Optional key of an external side effect to apply with the checkpoint.
    pub side_effect: Option<String>,
}

/// Work for one step of a run.
pub trait StepExecutor {
    /// Execute one step. An error stops the run with status failed.
    fn execute(&mut self, run: &Run, step: &Step) -> Result<StepOutput, String>;
}

/// Run or resume a run until it finishes or fails.
///
/// The run resumes at the first step that is not done. A finished step is
/// never executed again. A step left running by a crash has no checkpoint, so
/// it is executed again on resume.
pub fn execute_run<S: RunStore, E: StepExecutor>(
    store: &mut S,
    run_id: &RunId,
    executor: &mut E,
) -> Result<Run, StoreError> {
    let mut run = store
        .load_run(run_id)?
        .ok_or_else(|| StoreError::NotFound(run_id.to_string()))?;

    if matches!(run.status, RunStatus::Done | RunStatus::Failed) {
        return Ok(run);
    }

    if matches!(run.status, RunStatus::Pending | RunStatus::WaitingForTool) {
        run = store.set_run_status(run_id, RunStatus::Running, SystemTime::now())?;
    }

    loop {
        let next_index = run.resume_index()?;
        let Some(index) = next_index else {
            if run.status != RunStatus::Done {
                run = store.set_run_status(run_id, RunStatus::Done, SystemTime::now())?;
            }
            return Ok(run);
        };

        if run.status == RunStatus::WaitingForTool {
            store.set_run_status(run_id, RunStatus::Running, SystemTime::now())?;
        }

        run = store.start_step(run_id, index, SystemTime::now())?;
        let step = run
            .steps
            .iter()
            .find(|step| step.index == index)
            .cloned()
            .ok_or(StateError::UnknownStep(index))?;

        match executor.execute(&run, &step) {
            Ok(output) => {
                store.complete_step(
                    run_id,
                    index,
                    &output.state,
                    output.side_effect.as_deref(),
                    SystemTime::now(),
                )?;
                run = store
                    .load_run(run_id)?
                    .ok_or_else(|| StoreError::NotFound(run_id.to_string()))?;
            }
            Err(message) => {
                let state = format!("error: {message}");
                store.fail_step(run_id, index, &state, SystemTime::now())?;
                return Err(StoreError::Execution(message));
            }
        }
    }
}

/// True when a run has at least one unfinished step.
pub fn has_unfinished_steps(run: &Run) -> bool {
    run.steps.iter().any(|step| step.status != StepStatus::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    #[derive(Default)]
    struct MemoryStore {
        runs: HashMap<String, Run>,
        checkpoints: Vec<Checkpoint>,
        effects: Vec<(String, String)>,
        fail_complete_for: Option<u32>,
    }

    impl RunStore for MemoryStore {
        fn create_run(&mut self, run: &Run) -> Result<(), StoreError> {
            self.runs.insert(run.id.to_string(), run.clone());
            Ok(())
        }

        fn load_run(&mut self, run_id: &RunId) -> Result<Option<Run>, StoreError> {
            Ok(self.runs.get(run_id.as_str()).cloned())
        }

        fn set_run_status(
            &mut self,
            run_id: &RunId,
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
            run_id: &RunId,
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
            run_id: &RunId,
            step_index: u32,
            state: &str,
            side_effect: Option<&str>,
            now: SystemTime,
        ) -> Result<Checkpoint, StoreError> {
            if self.fail_complete_for == Some(step_index) {
                return Err(StoreError::Backend("simulated crash".into()));
            }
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
            if let Some(effect) = side_effect {
                self.effects.push((run_id.to_string(), effect.to_string()));
            }
            Ok(checkpoint)
        }

        fn fail_step(
            &mut self,
            run_id: &RunId,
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

        fn checkpoints(&mut self, run_id: &RunId) -> Result<Vec<Checkpoint>, StoreError> {
            Ok(self
                .checkpoints
                .iter()
                .filter(|checkpoint| checkpoint.run_id == *run_id)
                .cloned()
                .collect())
        }
    }

    struct RecordingExecutor {
        calls: Vec<String>,
        gate_step: Option<String>,
        gate_hit: bool,
    }

    impl RecordingExecutor {
        fn new() -> Self {
            Self {
                calls: Vec::new(),
                gate_step: None,
                gate_hit: false,
            }
        }
    }

    impl StepExecutor for RecordingExecutor {
        fn execute(&mut self, _run: &Run, step: &Step) -> Result<StepOutput, String> {
            self.calls.push(step.name.clone());
            if self.gate_step.as_deref() == Some(step.name.as_str()) {
                self.gate_hit = true;
                return Err("crash before commit".into());
            }
            let side_effect = if step.name.starts_with("tool_") {
                Some(format!("effect:{}", step.name))
            } else {
                None
            };
            Ok(StepOutput {
                state: format!("state:{}", step.name),
                side_effect,
            })
        }
    }

    fn test_run() -> Run {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(500);
        Run::new(
            RunId::new("run-1").unwrap(),
            &["plan", "tool_search", "summarize"],
            now,
        )
        .unwrap()
    }

    #[test]
    fn execute_run_runs_all_steps_and_writes_one_checkpoint_each() {
        let mut store = MemoryStore::default();
        let run = test_run();
        store.create_run(&run).unwrap();
        let mut executor = RecordingExecutor::new();

        let finished = execute_run(&mut store, &run.id, &mut executor).unwrap();

        assert_eq!(finished.status, RunStatus::Done);
        assert!(finished.steps.iter().all(|s| s.status == StepStatus::Done));
        assert_eq!(executor.calls, vec!["plan", "tool_search", "summarize"]);
        assert_eq!(store.checkpoints(&run.id).unwrap().len(), 3);
        assert_eq!(store.effects.len(), 1);
    }

    #[test]
    fn resume_skips_done_steps_and_does_not_repeat_side_effect() {
        let mut store = MemoryStore::default();
        let run = test_run();
        store.create_run(&run).unwrap();

        // First pass finishes step 0 and step 1, then stops at the last step.
        store
            .set_run_status(&run.id, RunStatus::Running, run.created_at)
            .unwrap();
        store.start_step(&run.id, 0, run.created_at).unwrap();
        store
            .complete_step(&run.id, 0, "state:plan", None, run.created_at)
            .unwrap();
        store
            .set_run_status(&run.id, RunStatus::Running, run.created_at)
            .unwrap();
        store.start_step(&run.id, 1, run.created_at).unwrap();
        store
            .complete_step(
                &run.id,
                1,
                "state:tool_search",
                Some("effect:tool_search"),
                run.created_at,
            )
            .unwrap();

        let mut executor = RecordingExecutor::new();
        let finished = execute_run(&mut store, &run.id, &mut executor).unwrap();

        assert_eq!(finished.status, RunStatus::Done);
        assert_eq!(executor.calls, vec!["summarize"]);
        assert_eq!(store.effects.len(), 1);
        assert_eq!(store.checkpoints(&run.id).unwrap().len(), 3);
    }

    #[test]
    fn execute_run_resumes_at_first_unfinished_step() {
        let mut store = MemoryStore::default();
        let run = test_run();
        store.create_run(&run).unwrap();
        store
            .set_run_status(&run.id, RunStatus::Running, run.created_at)
            .unwrap();
        store.start_step(&run.id, 0, run.created_at).unwrap();
        store
            .complete_step(&run.id, 0, "state:plan", None, run.created_at)
            .unwrap();

        let mut executor = RecordingExecutor::new();
        let finished = execute_run(&mut store, &run.id, &mut executor).unwrap();

        assert_eq!(finished.status, RunStatus::Done);
        assert_eq!(executor.calls, vec!["tool_search", "summarize"]);
    }

    #[test]
    fn executor_failure_marks_run_failed() {
        let mut store = MemoryStore::default();
        let run = test_run();
        store.create_run(&run).unwrap();
        let mut executor = RecordingExecutor::new();
        executor.gate_step = Some("tool_search".into());

        let result = execute_run(&mut store, &run.id, &mut executor);

        assert_eq!(
            result,
            Err(StoreError::Execution("crash before commit".into()))
        );
        assert!(executor.gate_hit);
        let failed = store.load_run(&run.id).unwrap().unwrap();
        assert_eq!(failed.status, RunStatus::Failed);
        assert_eq!(failed.steps[1].status, StepStatus::Failed);
        assert_eq!(store.checkpoints(&run.id).unwrap().len(), 1);
    }

    #[test]
    fn finished_run_is_returned_without_work() {
        let mut store = MemoryStore::default();
        let run = test_run();
        store.create_run(&run).unwrap();
        let mut executor = RecordingExecutor::new();
        execute_run(&mut store, &run.id, &mut executor).unwrap();
        executor.calls.clear();

        let again = execute_run(&mut store, &run.id, &mut executor).unwrap();

        assert_eq!(again.status, RunStatus::Done);
        assert!(executor.calls.is_empty());
        assert_eq!(store.checkpoints(&run.id).unwrap().len(), 3);
    }

    #[test]
    fn has_unfinished_steps_tracks_done_prefix() {
        let mut run = test_run();
        assert!(has_unfinished_steps(&run));
        run.status = RunStatus::Running;
        run.start_step(0, run.created_at).unwrap();
        run.finish_step(0, run.created_at).unwrap();
        assert!(has_unfinished_steps(&run));
        run.status = RunStatus::Running;
        run.start_step(1, run.created_at).unwrap();
        run.finish_step(1, run.created_at).unwrap();
        run.status = RunStatus::Running;
        run.start_step(2, run.created_at).unwrap();
        run.finish_step(2, run.created_at).unwrap();
        assert!(!has_unfinished_steps(&run));
    }
}
