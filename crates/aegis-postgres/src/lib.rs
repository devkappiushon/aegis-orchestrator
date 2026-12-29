//! Postgres store for aegis-orchestrator durable runs.
//!
//! Every run state change is one transaction. `complete_step` writes the step
//! status, the checkpoint and the optional side effect together.

use std::time::SystemTime;

use aegis_core::{
    AuditEvent, AuditSink, Checkpoint, Run, RunId, RunStatus, RunStore, StateError, Step,
    StepStatus, StoreError,
};
use postgres::GenericClient;

/// SQL migration for the M1 tables.
pub const MIGRATION_0001: &str = include_str!("../../../migrations/0001_init.sql");

/// SQL migration for the M3 append-only audit log.
pub const MIGRATION_0002: &str = include_str!("../../../migrations/0002_audit.sql");

/// Store backed by one Postgres connection.
pub struct PostgresStore {
    client: postgres::Client,
}

impl PostgresStore {
    /// Connect to Postgres with a URL such as `postgres://user:pass@host:port/db`.
    pub fn connect(url: &str) -> Result<Self, StoreError> {
        let client = postgres::Client::connect(url, postgres::NoTls).map_err(backend)?;
        Ok(Self { client })
    }

    /// Apply the M1 and M3 schema. Safe to run more than once.
    pub fn migrate(&mut self) -> Result<(), StoreError> {
        self.client.batch_execute(MIGRATION_0001).map_err(backend)?;
        self.client.batch_execute(MIGRATION_0002).map_err(backend)
    }

    /// Backend process id of this connection, for crash tests.
    pub fn backend_pid(&mut self) -> Result<i32, StoreError> {
        let row = self
            .client
            .query_one("SELECT pg_backend_pid()", &[])
            .map_err(backend)?;
        Ok(row.get(0))
    }

    /// Terminate another backend. The target connection fails on its next use.
    pub fn terminate_backend(&mut self, pid: i32) -> Result<bool, StoreError> {
        let row = self
            .client
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .map_err(backend)?;
        Ok(row.get(0))
    }

    /// Number of applied side effects for a run.
    pub fn side_effect_count(&mut self, run_id: &RunId) -> Result<i64, StoreError> {
        let row = self
            .client
            .query_one(
                "SELECT COUNT(*) FROM side_effects WHERE run_id = $1",
                &[&run_id.as_str()],
            )
            .map_err(backend)?;
        Ok(row.get(0))
    }

    /// Append one audit event and return its row id.
    ///
    /// The audit log is insert-only. There is no update or delete method.
    pub fn append_audit_event(&mut self, event: &AuditEvent) -> Result<i64, StoreError> {
        let row = self
            .client
            .query_one(
                "INSERT INTO audit_events (run_id, step_index, kind, payload, created_at) \
                 VALUES ($1, $2, $3, $4::text::jsonb, $5) RETURNING id",
                &[
                    &event.run_id.as_str(),
                    &(event.step_index as i32),
                    &event.kind,
                    &event.payload,
                    &event.created_at,
                ],
            )
            .map_err(backend)?;
        Ok(row.get("id"))
    }

    /// List the audit events of a run in append order.
    pub fn audit_events(&mut self, run_id: &RunId) -> Result<Vec<AuditEvent>, StoreError> {
        let rows = self
            .client
            .query(
                "SELECT id, step_index, kind, payload::text AS payload, created_at \
                 FROM audit_events WHERE run_id = $1 ORDER BY id",
                &[&run_id.as_str()],
            )
            .map_err(backend)?;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let index: i32 = row.get("step_index");
            events.push(AuditEvent {
                id: Some(row.get("id")),
                run_id: run_id.clone(),
                step_index: u32::try_from(index)
                    .map_err(|_| StoreError::Backend(format!("bad step index: {index}")))?,
                kind: row.get("kind"),
                payload: row.get("payload"),
                created_at: row.get("created_at"),
            });
        }
        Ok(events)
    }
}

impl AuditSink for PostgresStore {
    fn append(&mut self, event: &AuditEvent) -> Result<(), String> {
        self.append_audit_event(event)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

fn backend(err: postgres::Error) -> StoreError {
    StoreError::Backend(err.to_string())
}

fn load_run_from<C: GenericClient>(
    client: &mut C,
    run_id: &RunId,
    for_update: bool,
) -> Result<Option<Run>, StoreError> {
    let sql = if for_update {
        "SELECT id, status, created_at, updated_at FROM runs WHERE id = $1 FOR UPDATE"
    } else {
        "SELECT id, status, created_at, updated_at FROM runs WHERE id = $1"
    };
    let Some(row) = client
        .query_opt(sql, &[&run_id.as_str()])
        .map_err(backend)?
    else {
        return Ok(None);
    };

    let status_text: String = row.get("status");
    let status = RunStatus::parse(&status_text)
        .ok_or_else(|| StoreError::Backend(format!("unknown run status: {status_text}")))?;

    let step_rows = client
        .query(
            "SELECT step_index, name, status, created_at, updated_at \
             FROM steps WHERE run_id = $1 ORDER BY step_index",
            &[&run_id.as_str()],
        )
        .map_err(backend)?;

    let mut steps = Vec::with_capacity(step_rows.len());
    for step_row in step_rows {
        let index: i32 = step_row.get("step_index");
        let status_text: String = step_row.get("status");
        let step_status = StepStatus::parse(&status_text)
            .ok_or_else(|| StoreError::Backend(format!("unknown step status: {status_text}")))?;
        steps.push(Step {
            index: u32::try_from(index)
                .map_err(|_| StoreError::Backend(format!("bad step index: {index}")))?,
            name: step_row.get("name"),
            status: step_status,
            created_at: step_row.get("created_at"),
            updated_at: step_row.get("updated_at"),
        });
    }

    Ok(Some(Run {
        id: run_id.clone(),
        status,
        steps,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }))
}

fn require_run<C: GenericClient>(
    client: &mut C,
    run_id: &RunId,
    for_update: bool,
) -> Result<Run, StoreError> {
    load_run_from(client, run_id, for_update)?
        .ok_or_else(|| StoreError::NotFound(run_id.to_string()))
}

impl RunStore for PostgresStore {
    fn create_run(&mut self, run: &Run) -> Result<(), StoreError> {
        let mut tx = self.client.transaction().map_err(backend)?;
        tx.execute(
            "INSERT INTO runs (id, status, created_at, updated_at) VALUES ($1, $2, $3, $4)",
            &[
                &run.id.as_str(),
                &run.status.as_str(),
                &run.created_at,
                &run.updated_at,
            ],
        )
        .map_err(backend)?;
        for step in &run.steps {
            tx.execute(
                "INSERT INTO steps (run_id, step_index, name, status, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
                &[
                    &run.id.as_str(),
                    &(step.index as i32),
                    &step.name,
                    &step.status.as_str(),
                    &step.created_at,
                    &step.updated_at,
                ],
            )
            .map_err(backend)?;
        }
        tx.commit().map_err(backend)?;
        Ok(())
    }

    fn load_run(&mut self, run_id: &RunId) -> Result<Option<Run>, StoreError> {
        load_run_from(&mut self.client, run_id, false)
    }

    fn set_run_status(
        &mut self,
        run_id: &RunId,
        next: RunStatus,
        now: SystemTime,
    ) -> Result<Run, StoreError> {
        let mut tx = self.client.transaction().map_err(backend)?;
        let mut run = require_run(&mut tx, run_id, true)?;
        run.transition(next, now)?;
        tx.execute(
            "UPDATE runs SET status = $2, updated_at = $3 WHERE id = $1",
            &[&run_id.as_str(), &run.status.as_str(), &now],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(run)
    }

    fn start_step(
        &mut self,
        run_id: &RunId,
        step_index: u32,
        now: SystemTime,
    ) -> Result<Run, StoreError> {
        let mut tx = self.client.transaction().map_err(backend)?;
        let mut run = require_run(&mut tx, run_id, true)?;
        if run.status == RunStatus::WaitingForTool {
            run.transition(RunStatus::Running, now)?;
        }
        if run.status != RunStatus::Running {
            return Err(StateError::RunNotRunning(run.status).into());
        }
        run.start_step(step_index, now)?;
        run.updated_at = now;
        tx.execute(
            "UPDATE runs SET status = $2, updated_at = $3 WHERE id = $1",
            &[&run_id.as_str(), &run.status.as_str(), &now],
        )
        .map_err(backend)?;
        tx.execute(
            "UPDATE steps SET status = 'running', updated_at = $3 \
             WHERE run_id = $1 AND step_index = $2",
            &[&run_id.as_str(), &(step_index as i32), &now],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(run)
    }

    fn complete_step(
        &mut self,
        run_id: &RunId,
        step_index: u32,
        state: &str,
        side_effect: Option<&str>,
        now: SystemTime,
    ) -> Result<Checkpoint, StoreError> {
        let mut tx = self.client.transaction().map_err(backend)?;
        let mut run = require_run(&mut tx, run_id, true)?;
        run.finish_step(step_index, now)?;

        tx.execute(
            "UPDATE runs SET status = $2, updated_at = $3 WHERE id = $1",
            &[&run_id.as_str(), &run.status.as_str(), &now],
        )
        .map_err(backend)?;
        tx.execute(
            "UPDATE steps SET status = 'done', updated_at = $3 \
             WHERE run_id = $1 AND step_index = $2",
            &[&run_id.as_str(), &(step_index as i32), &now],
        )
        .map_err(backend)?;
        tx.execute(
            "INSERT INTO checkpoints (run_id, step_index, state, created_at) \
             VALUES ($1, $2, $3, $4)",
            &[&run_id.as_str(), &(step_index as i32), &state, &now],
        )
        .map_err(backend)?;
        if let Some(effect_key) = side_effect {
            tx.execute(
                "INSERT INTO side_effects (run_id, effect_key, applied_at) \
                 VALUES ($1, $2, $3)",
                &[&run_id.as_str(), &effect_key, &now],
            )
            .map_err(backend)?;
        }
        tx.commit().map_err(backend)?;

        Ok(Checkpoint {
            run_id: run_id.clone(),
            step_index,
            state: state.to_string(),
            created_at: now,
        })
    }

    fn fail_step(
        &mut self,
        run_id: &RunId,
        step_index: u32,
        _state: &str,
        now: SystemTime,
    ) -> Result<Run, StoreError> {
        let mut tx = self.client.transaction().map_err(backend)?;
        let mut run = require_run(&mut tx, run_id, true)?;
        run.fail_step(step_index, now)?;
        tx.execute(
            "UPDATE runs SET status = $2, updated_at = $3 WHERE id = $1",
            &[&run_id.as_str(), &run.status.as_str(), &now],
        )
        .map_err(backend)?;
        tx.execute(
            "UPDATE steps SET status = 'failed', updated_at = $3 \
             WHERE run_id = $1 AND step_index = $2",
            &[&run_id.as_str(), &(step_index as i32), &now],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(run)
    }

    fn checkpoints(&mut self, run_id: &RunId) -> Result<Vec<Checkpoint>, StoreError> {
        let rows = self
            .client
            .query(
                "SELECT step_index, state, created_at FROM checkpoints \
                 WHERE run_id = $1 ORDER BY step_index",
                &[&run_id.as_str()],
            )
            .map_err(backend)?;
        let mut checkpoints = Vec::with_capacity(rows.len());
        for row in rows {
            let index: i32 = row.get("step_index");
            checkpoints.push(Checkpoint {
                run_id: run_id.clone(),
                step_index: u32::try_from(index)
                    .map_err(|_| StoreError::Backend(format!("bad step index: {index}")))?,
                state: row.get("state"),
                created_at: row.get("created_at"),
            });
        }
        Ok(checkpoints)
    }
}
