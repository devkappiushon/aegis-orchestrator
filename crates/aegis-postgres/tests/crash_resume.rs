//! Postgres integration tests for checkpoints and crash resume.
//!
//! Set AEGIS_TEST_DATABASE_URL to run these tests. Without it they print a
//! clear SKIPPED message and return.

use std::collections::{HashMap, HashSet};
use std::env;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime};

use aegis_core::{
    execute_run, Run, RunId, RunStatus, RunStore, Step, StepExecutor, StepOutput, StepStatus,
};
use aegis_postgres::PostgresStore;

const ENV_NAME: &str = "AEGIS_TEST_DATABASE_URL";

fn test_url(test_name: &str) -> Option<String> {
    match env::var(ENV_NAME) {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!(
                "SKIPPED {test_name}: {ENV_NAME} is not set. \
                 Start Postgres and set {ENV_NAME} to run the crash-resume tests."
            );
            None
        }
    }
}

fn unique_run_id(prefix: &str) -> RunId {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    RunId::new(format!("{prefix}-{}-{nanos}", std::process::id())).unwrap()
}

type Gate = (mpsc::Sender<()>, mpsc::Receiver<()>);

struct CountingExecutor {
    calls: Arc<Mutex<HashMap<String, usize>>>,
    gate: Option<Gate>,
    gate_step: String,
}

impl StepExecutor for CountingExecutor {
    fn execute(&mut self, _run: &Run, step: &Step) -> Result<StepOutput, String> {
        *self
            .calls
            .lock()
            .unwrap()
            .entry(step.name.clone())
            .or_insert(0) += 1;

        if step.name == self.gate_step {
            if let Some((started, release)) = self.gate.take() {
                started.send(()).map_err(|err| err.to_string())?;
                release.recv().map_err(|err| err.to_string())?;
            }
            return Ok(StepOutput {
                state: format!("tool result for step {}", step.index),
                side_effect: Some("external-tool-call".to_string()),
            });
        }

        Ok(StepOutput {
            state: format!("finished {}", step.name),
            side_effect: None,
        })
    }
}

fn call_count(calls: &Arc<Mutex<HashMap<String, usize>>>, name: &str) -> usize {
    calls.lock().unwrap().get(name).copied().unwrap_or(0)
}

static MIGRATED_URLS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn prepare_run(url: &str, run_id: &RunId, steps: &[&str]) {
    // Tests run in parallel, so apply the schema once per database URL.
    let migrated = MIGRATED_URLS.get_or_init(|| Mutex::new(HashSet::new()));
    {
        let mut guard = migrated.lock().expect("migration lock");
        if !guard.contains(url) {
            let mut store = PostgresStore::connect(url).expect("connect for migrations");
            store.migrate().expect("apply migrations");
            guard.insert(url.to_string());
        }
    }
    let mut store = PostgresStore::connect(url).expect("connect for setup");
    let run = Run::new(run_id.clone(), steps, SystemTime::now()).expect("build run");
    store.create_run(&run).expect("create run");
}

#[test]
fn crash_resume_applies_side_effect_once_and_finishes_run() {
    let Some(url) = test_url("crash_resume_applies_side_effect_once_and_finishes_run") else {
        return;
    };

    let run_id = unique_run_id("crash-resume");
    let steps = ["load_context", "call_tool", "summarize"];
    prepare_run(&url, &run_id, &steps);

    let calls = Arc::new(Mutex::new(HashMap::new()));
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (pid_tx, pid_rx) = mpsc::channel::<i32>();

    let worker_url = url.clone();
    let worker_run_id = run_id.clone();
    let worker_calls = Arc::clone(&calls);

    // Worker: runs the run on its own Postgres connection and stalls inside
    // the tool step, before the step checkpoint is committed.
    let worker = thread::spawn(move || -> Result<RunStatus, String> {
        let mut store = PostgresStore::connect(&worker_url).map_err(|err| err.to_string())?;
        let pid = store.backend_pid().map_err(|err| err.to_string())?;
        pid_tx.send(pid).map_err(|err| err.to_string())?;

        let mut executor = CountingExecutor {
            calls: worker_calls,
            gate: Some((started_tx, release_rx)),
            gate_step: "call_tool".to_string(),
        };
        let run = execute_run(&mut store, &worker_run_id, &mut executor)
            .map_err(|err| err.to_string())?;
        Ok(run.status)
    });

    let worker_pid = pid_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("worker reports its backend pid");
    started_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("worker reaches the tool step");

    // Kill the worker's database connection while it is mid run.
    let mut admin = PostgresStore::connect(&url).expect("connect admin");
    let killed = admin
        .terminate_backend(worker_pid)
        .expect("terminate worker backend");
    assert!(killed, "worker backend pid must be terminated");

    release_tx.send(()).expect("release worker");
    let worker_result = worker.join().expect("worker thread joins");
    assert!(
        worker_result.is_err(),
        "worker must fail after its database connection is killed, got {worker_result:?}"
    );

    // State after the crash: step 0 is done with one checkpoint, the tool step
    // is unfinished, and no side effect was applied for the tool step.
    let mut store = PostgresStore::connect(&url).expect("connect for checks");
    let mid = store
        .load_run(&run_id)
        .expect("load run")
        .expect("run exists");
    assert_eq!(mid.status, RunStatus::Running);
    assert_eq!(mid.steps[0].status, StepStatus::Done);
    assert_eq!(mid.steps[1].status, StepStatus::Running);
    assert_eq!(mid.steps[2].status, StepStatus::Pending);
    assert_eq!(mid.resume_index().expect("resume index"), Some(1));
    assert_eq!(store.checkpoints(&run_id).expect("checkpoints").len(), 1);
    assert_eq!(store.side_effect_count(&run_id).expect("effect count"), 0);

    // Resume on a new connection. The run must finish from step 1.
    let mut executor = CountingExecutor {
        calls: Arc::clone(&calls),
        gate: None,
        gate_step: "call_tool".to_string(),
    };
    let finished = execute_run(&mut store, &run_id, &mut executor).expect("resume finishes run");

    assert_eq!(finished.status, RunStatus::Done);
    assert!(finished
        .steps
        .iter()
        .all(|step| step.status == StepStatus::Done));

    let checkpoints = store.checkpoints(&run_id).expect("checkpoints");
    let indices: Vec<u32> = checkpoints.iter().map(|c| c.step_index).collect();
    assert_eq!(indices, vec![0, 1, 2], "one checkpoint per finished step");

    assert_eq!(
        store.side_effect_count(&run_id).expect("effect count"),
        1,
        "the external side effect must be applied exactly once"
    );
    assert_eq!(
        call_count(&calls, "load_context"),
        1,
        "a finished step must not run again after resume"
    );
    assert_eq!(
        call_count(&calls, "summarize"),
        1,
        "a finished step must not run again after resume"
    );
    assert_eq!(
        call_count(&calls, "call_tool"),
        2,
        "the unfinished tool step runs before the crash and once on resume"
    );
}

#[test]
fn resume_from_checkpoint_skips_finished_steps() {
    let Some(url) = test_url("resume_from_checkpoint_skips_finished_steps") else {
        return;
    };

    let run_id = unique_run_id("resume-prefix");
    prepare_run(&url, &run_id, &["prepare", "send"]);

    let mut store = PostgresStore::connect(&url).expect("connect");
    let run = store.load_run(&run_id).expect("load").expect("run exists");
    let now = SystemTime::now();
    store
        .set_run_status(&run.id, RunStatus::Running, now)
        .expect("start run");
    store.start_step(&run.id, 0, now).expect("start step 0");
    let first = store
        .complete_step(&run.id, 0, "prepared", None, now)
        .expect("complete step 0");
    assert_eq!(first.step_index, 0);

    let calls = Arc::new(Mutex::new(HashMap::new()));
    let mut executor = CountingExecutor {
        calls: Arc::clone(&calls),
        gate: None,
        gate_step: "none".to_string(),
    };
    let finished = execute_run(&mut store, &run.id, &mut executor).expect("resume finishes run");

    assert_eq!(finished.status, RunStatus::Done);
    assert_eq!(call_count(&calls, "prepare"), 0);
    assert_eq!(call_count(&calls, "send"), 1);
    assert_eq!(store.checkpoints(&run.id).expect("checkpoints").len(), 2);
}
