//! Postgres integration tests for the append-only audit log.
//!
//! Set AEGIS_TEST_DATABASE_URL to run these tests. Without it they print a
//! clear SKIPPED message and return.

use std::collections::HashSet;
use std::env;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use aegis_core::{
    execute_run, AuditEvent, AuditSink, Run, RunId, RunStatus, RunStore, KIND_POLICY_VERDICT,
    KIND_TOOL_CALL,
};
use aegis_postgres::PostgresStore;
use aegis_sandbox::{SandboxLimits, SandboxStepExecutor, ToolSandbox, ToolStep};

const ENV_NAME: &str = "AEGIS_TEST_DATABASE_URL";

const ADD_WAT: &str = r#"
(module
  (func (export "add") (param i32 i32) (result i32)
    local.get 0
    local.get 1
    i32.add))
"#;

fn test_url(test_name: &str) -> Option<String> {
    match env::var(ENV_NAME) {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!(
                "SKIPPED {test_name}: {ENV_NAME} is not set. \
                 Start Postgres and set {ENV_NAME} to run the audit log tests."
            );
            None
        }
    }
}

static MIGRATED_URLS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn migrate_once(url: &str) {
    let migrated = MIGRATED_URLS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = migrated.lock().expect("migration lock");
    if !guard.contains(url) {
        let mut store = PostgresStore::connect(url).expect("connect for migrations");
        store.migrate().expect("apply migrations");
        guard.insert(url.to_string());
    }
}

fn unique_run_id(prefix: &str) -> RunId {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    RunId::new(format!("{prefix}-{}-{nanos}", std::process::id())).unwrap()
}

struct SharedAudit(Arc<Mutex<PostgresStore>>);

impl AuditSink for SharedAudit {
    fn append(&mut self, event: &AuditEvent) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .append_audit_event(event)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

#[test]
fn audit_log_records_policy_verdicts_and_tool_calls_in_order() {
    let Some(url) = test_url("audit_log_records_policy_verdicts_and_tool_calls_in_order") else {
        return;
    };
    migrate_once(&url);

    let run_id = unique_run_id("audit-log");
    let mut store = PostgresStore::connect(&url).expect("connect");
    let run = Run::new(
        run_id.clone(),
        &["plan", "add_one", "add_two"],
        SystemTime::now(),
    )
    .expect("build run");
    store.create_run(&run).expect("create run");

    let sandbox = ToolSandbox::new().expect("sandbox engine");
    let add = sandbox
        .load_wat(ADD_WAT, SandboxLimits::default())
        .expect("load tool");
    let mut executor = SandboxStepExecutor::new();
    executor.register_tool("add", add);
    executor.register_step(
        "add_one",
        ToolStep {
            tool: "add".into(),
            export: "add".into(),
            args: vec![2, 3],
            limits: None,
        },
    );
    executor.register_step(
        "add_two",
        ToolStep {
            tool: "add".into(),
            export: "add".into(),
            args: vec![4, 5],
            limits: None,
        },
    );
    executor.set_audit_sink(Box::new(SharedAudit(Arc::new(Mutex::new(
        PostgresStore::connect(&url).expect("connect audit store"),
    )))));

    let finished = execute_run(&mut store, &run_id, &mut executor).expect("run finishes");
    assert_eq!(finished.status, RunStatus::Done);
    assert_eq!(executor.tool_call_count(), 2);

    let events = store.audit_events(&run_id).expect("read audit events");
    let kinds: Vec<&str> = events.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            KIND_POLICY_VERDICT,
            KIND_TOOL_CALL,
            KIND_POLICY_VERDICT,
            KIND_TOOL_CALL
        ]
    );
    let steps: Vec<u32> = events.iter().map(|event| event.step_index).collect();
    assert_eq!(steps, vec![1, 1, 2, 2]);
    let ids: Vec<i64> = events.iter().map(|event| event.id.expect("id")).collect();
    assert!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "ids are in order"
    );

    // Postgres jsonb text output adds a space after each colon.
    assert!(events[0].payload.contains("\"verdict\": \"allow\""));
    assert!(events[0].payload.contains("\"tool\": \"add\""));
    assert!(events[2].payload.contains("\"verdict\": \"allow\""));

    assert!(events[1].payload.contains("\"input\": \"2 3\""));
    assert!(events[1].payload.contains(
        "\"output_hash\": \"ef2d127de37b942baad06145e54b0c619a1f22327b2ebbcfbec78f5564afe39d\""
    ));
    assert!(events[1].payload.contains("\"fuel_used\": "));
    assert!(events[1].payload.contains("\"duration_ms\": "));

    assert!(events[3].payload.contains("\"input\": \"4 5\""));
    assert!(events[3].payload.contains(
        "\"output_hash\": \"19581e27de7ced00ff1ce50b2047e7a567c76b1cbaebabe5ef03f7c3017bb5b7\""
    ));
    assert!(events[3].payload.contains("\"fuel_used\": "));
    assert!(events[3].payload.contains("\"duration_ms\": "));
}

#[test]
fn pii_is_scrubbed_before_audit_event_is_written() {
    let Some(url) = test_url("pii_is_scrubbed_before_audit_event_is_written") else {
        return;
    };
    migrate_once(&url);

    let run_id = unique_run_id("audit-pii");
    let mut store = PostgresStore::connect(&url).expect("connect");
    let run = Run::new(run_id.clone(), &["plan"], SystemTime::now()).expect("build run");
    store.create_run(&run).expect("create run");

    let event = AuditEvent::new(
        run_id.clone(),
        0,
        KIND_TOOL_CALL,
        r#"{"email":"adarsh@example.com","phone":"+1 555-123-4567","card":"4111 1111 1111 1111"}"#,
    );
    store.append_audit_event(&event).expect("append event");

    let events = store.audit_events(&run_id).expect("read audit events");
    assert_eq!(events.len(), 1);
    let payload = &events[0].payload;
    assert!(payload.contains("[EMAIL]"));
    assert!(payload.contains("[PHONE]"));
    assert!(payload.contains("[CARD]"));
    assert!(!payload.contains("adarsh@example.com"));
    assert!(!payload.contains("555-123-4567"));
    assert!(!payload.contains("4111 1111 1111 1111"));
}
