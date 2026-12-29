//! Run state machine: a run is an ordered list of steps with checked transitions.

use std::error::Error;
use std::fmt;
use std::time::SystemTime;

/// Identifier of one run.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunId(String);

impl RunId {
    /// Create a run id. An empty id is rejected.
    pub fn new(value: impl Into<String>) -> Result<Self, StateError> {
        let value = value.into();
        if value.is_empty() {
            Err(StateError::EmptyRunId)
        } else {
            Ok(Self(value))
        }
    }

    /// Borrow the id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Status of one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// The run is created and no step has started.
    Pending,
    /// A step is in progress.
    Running,
    /// A step finished and the run waits for the next step or a tool.
    WaitingForTool,
    /// Every step finished.
    Done,
    /// The run stopped because of an error.
    Failed,
}

impl RunStatus {
    /// Text form stored in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::WaitingForTool => "waiting_for_tool",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// Parse the text form from the database.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "waiting_for_tool" => Some(Self::WaitingForTool),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    /// True when the run can still move to another status.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::Running | Self::WaitingForTool)
    }

    /// True when the transition is allowed.
    pub fn can_transition_to(self, next: Self) -> bool {
        use RunStatus::*;
        matches!(
            (self, next),
            (Pending, Running)
                | (Pending, Failed)
                | (Running, WaitingForTool)
                | (Running, Done)
                | (Running, Failed)
                | (WaitingForTool, Running)
                | (WaitingForTool, Failed)
        )
    }
}

/// Status of one step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    /// The step has not started.
    Pending,
    /// The step is in progress.
    Running,
    /// The step finished and has a checkpoint.
    Done,
    /// The step failed.
    Failed,
}

impl StepStatus {
    /// Text form stored in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// Parse the text form from the database.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Errors from run and step transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    /// The run id is empty.
    EmptyRunId,
    /// A run needs at least one step.
    NoSteps,
    /// No step has this index.
    UnknownStep(u32),
    /// The run status change is not allowed.
    InvalidRunTransition { from: RunStatus, to: RunStatus },
    /// The step status change is not allowed.
    InvalidStepTransition { from: StepStatus, to: StepStatus },
    /// A run cannot start a step unless its status is running.
    RunNotRunning(RunStatus),
    /// A done step appears after an unfinished step.
    NonContiguousDoneSteps,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRunId => write!(f, "run id is empty"),
            Self::NoSteps => write!(f, "a run needs at least one step"),
            Self::UnknownStep(index) => write!(f, "unknown step index {index}"),
            Self::InvalidRunTransition { from, to } => {
                write!(
                    f,
                    "run cannot move from {} to {}",
                    from.as_str(),
                    to.as_str()
                )
            }
            Self::InvalidStepTransition { from, to } => {
                write!(
                    f,
                    "step cannot move from {} to {}",
                    from.as_str(),
                    to.as_str()
                )
            }
            Self::RunNotRunning(status) => {
                write!(f, "run must be running, not {}", status.as_str())
            }
            Self::NonContiguousDoneSteps => {
                write!(f, "a done step appears after an unfinished step")
            }
        }
    }
}

impl Error for StateError {}

/// One ordered unit of work in a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Position in the run, starting at 0.
    pub index: u32,
    /// Stable name of the step.
    pub name: String,
    /// Current status.
    pub status: StepStatus,
    /// When the step was created.
    pub created_at: SystemTime,
    /// When the step last changed.
    pub updated_at: SystemTime,
}

impl Step {
    /// Create a pending step.
    pub fn new(index: u32, name: impl Into<String>, now: SystemTime) -> Self {
        Self {
            index,
            name: name.into(),
            status: StepStatus::Pending,
            created_at: now,
            updated_at: now,
        }
    }
}

/// One run with its ordered steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// Run id.
    pub id: RunId,
    /// Current status.
    pub status: RunStatus,
    /// Ordered steps, index 0 first.
    pub steps: Vec<Step>,
    /// When the run was created.
    pub created_at: SystemTime,
    /// When the run last changed.
    pub updated_at: SystemTime,
}

impl Run {
    /// Create a pending run with one pending step per name.
    pub fn new(id: RunId, step_names: &[&str], now: SystemTime) -> Result<Self, StateError> {
        if step_names.is_empty() {
            return Err(StateError::NoSteps);
        }
        let steps = step_names
            .iter()
            .enumerate()
            .map(|(index, name)| Step::new(index as u32, *name, now))
            .collect();
        Ok(Self {
            id,
            status: RunStatus::Pending,
            steps,
            created_at: now,
            updated_at: now,
        })
    }

    /// Change the run status. Only allowed transitions succeed.
    pub fn transition(&mut self, next: RunStatus, now: SystemTime) -> Result<(), StateError> {
        if !self.status.can_transition_to(next) {
            return Err(StateError::InvalidRunTransition {
                from: self.status,
                to: next,
            });
        }
        self.status = next;
        self.updated_at = now;
        Ok(())
    }

    /// Index of the first step that is not done.
    ///
    /// This is the step after the last finished step. Returns `None` when all
    /// steps are done. Done steps must form a prefix; anything else is an error.
    pub fn resume_index(&self) -> Result<Option<u32>, StateError> {
        let mut done_prefix = 0u32;
        let mut seen_unfinished = false;
        for step in &self.steps {
            if step.status == StepStatus::Done {
                if seen_unfinished {
                    return Err(StateError::NonContiguousDoneSteps);
                }
                done_prefix += 1;
            } else {
                seen_unfinished = true;
            }
        }
        if done_prefix as usize == self.steps.len() {
            Ok(None)
        } else {
            Ok(Some(done_prefix))
        }
    }

    /// Mark a step as running. A step left running by a crash is retried.
    pub fn start_step(&mut self, index: u32, now: SystemTime) -> Result<(), StateError> {
        if self.status != RunStatus::Running {
            return Err(StateError::RunNotRunning(self.status));
        }
        let step = self.step_mut(index)?;
        match step.status {
            StepStatus::Pending => {
                step.status = StepStatus::Running;
                step.updated_at = now;
                Ok(())
            }
            StepStatus::Running => {
                step.updated_at = now;
                Ok(())
            }
            other => Err(StateError::InvalidStepTransition {
                from: other,
                to: StepStatus::Running,
            }),
        }
    }

    /// Mark a running step as done and move the run forward.
    ///
    /// The run moves to `WaitingForTool` when another step remains, or to
    /// `Done` after the last step.
    pub fn finish_step(&mut self, index: u32, now: SystemTime) -> Result<(), StateError> {
        if self.status != RunStatus::Running {
            return Err(StateError::RunNotRunning(self.status));
        }
        let step = self.step_mut(index)?;
        if step.status != StepStatus::Running {
            return Err(StateError::InvalidStepTransition {
                from: step.status,
                to: StepStatus::Done,
            });
        }
        step.status = StepStatus::Done;
        step.updated_at = now;
        let all_done = self.steps.iter().all(|s| s.status == StepStatus::Done);
        let next = if all_done {
            RunStatus::Done
        } else {
            RunStatus::WaitingForTool
        };
        self.transition(next, now)
    }

    /// Mark a running step as failed and fail the run.
    pub fn fail_step(&mut self, index: u32, now: SystemTime) -> Result<(), StateError> {
        let step = self.step_mut(index)?;
        if step.status != StepStatus::Running {
            return Err(StateError::InvalidStepTransition {
                from: step.status,
                to: StepStatus::Failed,
            });
        }
        step.status = StepStatus::Failed;
        step.updated_at = now;
        self.transition(RunStatus::Failed, now)
    }

    fn step_mut(&mut self, index: u32) -> Result<&mut Step, StateError> {
        self.steps
            .iter_mut()
            .find(|step| step.index == index)
            .ok_or(StateError::UnknownStep(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000)
    }

    fn new_run() -> Run {
        Run::new(
            RunId::new("run-1").unwrap(),
            &["plan", "call_tool", "summarize"],
            now(),
        )
        .unwrap()
    }

    #[test]
    fn allows_pending_to_running_to_waiting_to_running_to_done() {
        let mut run = new_run();
        assert_eq!(run.status, RunStatus::Pending);

        run.transition(RunStatus::Running, now()).unwrap();
        run.start_step(0, now()).unwrap();
        run.finish_step(0, now()).unwrap();
        assert_eq!(run.status, RunStatus::WaitingForTool);

        run.transition(RunStatus::Running, now()).unwrap();
        run.start_step(1, now()).unwrap();
        run.finish_step(1, now()).unwrap();
        assert_eq!(run.status, RunStatus::WaitingForTool);

        run.transition(RunStatus::Running, now()).unwrap();
        run.start_step(2, now()).unwrap();
        run.finish_step(2, now()).unwrap();
        assert_eq!(run.status, RunStatus::Done);
        assert_eq!(run.resume_index().unwrap(), None);
    }

    #[test]
    fn rejects_invalid_run_transitions() {
        let cases = [
            (RunStatus::Pending, RunStatus::WaitingForTool),
            (RunStatus::Pending, RunStatus::Done),
            (RunStatus::WaitingForTool, RunStatus::Done),
            (RunStatus::WaitingForTool, RunStatus::WaitingForTool),
            (RunStatus::Running, RunStatus::Pending),
            (RunStatus::Done, RunStatus::Running),
            (RunStatus::Failed, RunStatus::Running),
        ];
        for (from, to) in cases {
            let mut run = new_run();
            run.status = from;
            let result = run.transition(to, now());
            assert_eq!(
                result,
                Err(StateError::InvalidRunTransition { from, to }),
                "{from:?} -> {to:?} must be rejected"
            );
            assert_eq!(run.status, from);
        }
    }

    #[test]
    fn any_active_status_can_fail() {
        for from in [
            RunStatus::Pending,
            RunStatus::Running,
            RunStatus::WaitingForTool,
        ] {
            let mut run = new_run();
            run.status = from;
            run.transition(RunStatus::Failed, now()).unwrap();
            assert_eq!(run.status, RunStatus::Failed);
        }
    }

    #[test]
    fn terminal_statuses_have_no_outgoing_transitions() {
        for status in [RunStatus::Done, RunStatus::Failed] {
            assert!(!status.is_active());
            for next in [
                RunStatus::Pending,
                RunStatus::Running,
                RunStatus::WaitingForTool,
                RunStatus::Done,
                RunStatus::Failed,
            ] {
                assert!(!status.can_transition_to(next));
            }
        }
    }

    #[test]
    fn resume_index_is_after_last_finished_step() {
        let mut run = new_run();
        assert_eq!(run.resume_index().unwrap(), Some(0));

        run.status = RunStatus::Running;
        run.start_step(0, now()).unwrap();
        run.finish_step(0, now()).unwrap();
        assert_eq!(run.resume_index().unwrap(), Some(1));

        run.status = RunStatus::Running;
        run.start_step(1, now()).unwrap();
        run.finish_step(1, now()).unwrap();
        assert_eq!(run.resume_index().unwrap(), Some(2));
    }

    #[test]
    fn resume_index_counts_running_step_as_unfinished() {
        let mut run = new_run();
        run.status = RunStatus::Running;
        run.start_step(0, now()).unwrap();
        run.finish_step(0, now()).unwrap();
        run.transition(RunStatus::Running, now()).unwrap();
        run.start_step(1, now()).unwrap();
        assert_eq!(run.resume_index().unwrap(), Some(1));
    }

    #[test]
    fn resume_index_rejects_done_step_after_unfinished_step() {
        let mut run = new_run();
        run.steps[0].status = StepStatus::Pending;
        run.steps[1].status = StepStatus::Done;
        assert_eq!(run.resume_index(), Err(StateError::NonContiguousDoneSteps));
    }

    #[test]
    fn start_step_running_is_retried_after_crash() {
        let mut run = new_run();
        run.status = RunStatus::Running;
        run.start_step(1, now()).unwrap();
        assert_eq!(run.steps[1].status, StepStatus::Running);

        let later = now() + Duration::from_secs(5);
        run.start_step(1, later).unwrap();
        assert_eq!(run.steps[1].status, StepStatus::Running);
        assert_eq!(run.steps[1].updated_at, later);
    }

    #[test]
    fn start_step_rejects_done_step() {
        let mut run = new_run();
        run.status = RunStatus::Running;
        run.start_step(0, now()).unwrap();
        run.finish_step(0, now()).unwrap();
        run.status = RunStatus::Running;
        assert_eq!(
            run.start_step(0, now()),
            Err(StateError::InvalidStepTransition {
                from: StepStatus::Done,
                to: StepStatus::Running
            })
        );
    }

    #[test]
    fn step_changes_require_running_run_status() {
        let mut run = new_run();
        assert_eq!(
            run.start_step(0, now()),
            Err(StateError::RunNotRunning(RunStatus::Pending))
        );

        run.status = RunStatus::Running;
        run.start_step(0, now()).unwrap();
        run.status = RunStatus::WaitingForTool;
        assert_eq!(
            run.finish_step(0, now()),
            Err(StateError::RunNotRunning(RunStatus::WaitingForTool))
        );
    }

    #[test]
    fn fail_step_marks_step_and_run_failed() {
        let mut run = new_run();
        run.status = RunStatus::Running;
        run.start_step(0, now()).unwrap();
        run.fail_step(0, now()).unwrap();
        assert_eq!(run.steps[0].status, StepStatus::Failed);
        assert_eq!(run.status, RunStatus::Failed);
    }

    #[test]
    fn run_requires_steps_and_non_empty_id() {
        assert_eq!(RunId::new(""), Err(StateError::EmptyRunId));
        let id = RunId::new("run-1").unwrap();
        assert_eq!(Run::new(id, &[], now()), Err(StateError::NoSteps));
    }

    #[test]
    fn status_text_round_trips() {
        for status in [
            RunStatus::Pending,
            RunStatus::Running,
            RunStatus::WaitingForTool,
            RunStatus::Done,
            RunStatus::Failed,
        ] {
            assert_eq!(RunStatus::parse(status.as_str()), Some(status));
        }
        for status in [
            StepStatus::Pending,
            StepStatus::Running,
            StepStatus::Done,
            StepStatus::Failed,
        ] {
            assert_eq!(StepStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(RunStatus::parse("unknown"), None);
    }
}
