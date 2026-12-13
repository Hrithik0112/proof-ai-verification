//! Local run history and content-addressed evidence.

mod approvals;
mod artifacts;
mod record;

use std::{
    collections::{HashMap, HashSet},
    fs, io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use proof_core::{BrowserArtifact, Verdict, VerificationPlan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use thiserror::Error;

use crate::workflow::{Progress, ProgressSink};
use crate::{planner::DraftPlan, sandbox::SandboxRequest};
pub use artifacts::Blob;
use artifacts::{MAX_EVIDENCE, Redactor, private_directory, sha256, valid_digest};
pub use record::Observation;

const RUN_BY_ID: &str = "SELECT runs.*, tasks.kind, tasks.plan_sha256, projects.identity FROM runs JOIN tasks ON tasks.id = runs.task_id JOIN projects ON projects.id = tasks.project_id WHERE runs.id = ?";
type EvidenceCache = HashMap<(String, String, u64, Option<String>), bool>;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Repository(#[from] crate::repository::RepositoryError),
    #[error(transparent)]
    Planner(#[from] crate::planner::Error),
    #[error("these requirements need approval; use proof approve --requirements")]
    RequirementsUnapproved,
    #[error("this plan and dependency-fetch setting need approval; use proof approve --plan")]
    PlanUnapproved,
    #[error("store requires a private directory: {0}")]
    UnsafeDirectory(PathBuf),
    #[error("store schema version {0} is unsupported")]
    Schema(i64),
    #[error("run {0} was not found")]
    MissingRun(i64),
    #[error("run {0} is incomplete or its exact plan or source was not retained")]
    ReplayUnavailable(i64),
    #[error("run {0} requires the original verification runtime")]
    RuntimeMismatch(i64),
    #[error("run {0} did not record an exact Playwright image; start a new verification run")]
    BrowserImageUnavailable(i64),
    #[error("artifact {0} is missing or failed integrity verification")]
    CorruptArtifact(String),
    #[error("artifact exceeds the {0}-byte limit")]
    Size(u64),
    #[error("could not initialize secret redaction")]
    Redaction,
}

pub struct Store {
    root: PathBuf,
    pool: SqlitePool,
    redactor: Redactor,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "definition", rename_all = "snake_case")]
pub enum StoredPlan {
    Fixtures(VerificationPlan),
    Sandbox(SandboxRequest),
    Planner {
        draft: DraftPlan,
        fetch_dependencies: bool,
    },
}

impl StoredPlan {
    fn needs_snapshot(&self) -> bool {
        match self {
            Self::Fixtures(_) => false,
            Self::Sandbox(_) => true,
            Self::Planner { draft, .. } => draft.repository.is_some(),
        }
    }

    fn needs_browser_image(&self) -> bool {
        matches!(self, Self::Planner { draft, .. } if draft.uses_browser())
    }
}

pub struct NewRun<'a> {
    pub project: &'a str,
    pub kind: &'static str,
    pub plan: Option<&'a StoredPlan>,
    pub runtime_identity: &'a str,
    pub source_sha256: Option<&'a str>,
    pub snapshot: Option<&'a Blob>,
    pub rerun_of: Option<i64>,
}

pub struct Replay {
    pub plan: StoredPlan,
    pub source_sha256: String,
    pub snapshot: Option<Blob>,
    pub runtime_identity: String,
    pub project: String,
    pub browser_image_id: Option<String>,
}

impl Store {
    pub fn default_directory() -> io::Result<PathBuf> {
        if let Some(path) = std::env::var_os("PROOF_STORE") {
            return Ok(path.into());
        }
        if !cfg!(target_os = "macos")
            && let Some(path) = std::env::var_os("XDG_DATA_HOME")
        {
            return Ok(PathBuf::from(path).join("proof"));
        }
        let home = std::env::var_os("HOME")
            .ok_or_else(|| io::Error::other("Proof needs a private data directory"))?;
        let suffix = if cfg!(target_os = "macos") {
            "Library/Application Support/Proof"
        } else {
            ".local/share/proof"
        };
        Ok(PathBuf::from(home).join(suffix))
    }

    pub(crate) fn redacting_sink(&self, sink: ProgressSink) -> ProgressSink {
        let redactor = self.redactor.clone();
        std::sync::Arc::new(move |mut event| {
            match &mut event {
                Progress::CheckStarted { check_id } | Progress::CheckFinished { check_id, .. } => {
                    *check_id = redactor.text(check_id)
                }
                Progress::Logs {
                    check_id,
                    stdout,
                    stderr,
                    truncated,
                } => {
                    *check_id = redactor.text(check_id);
                    for output in [stdout, stderr] {
                        *output = redactor.text(output);
                        *truncated |= output.len() > 64 * 1024;
                        output.truncate(output.floor_char_boundary(64 * 1024));
                    }
                }
                _ => {}
            }
            sink(event);
        })
    }

    pub async fn visual_artifact(
        &self,
        run: i64,
        digest: &str,
        kind: BrowserArtifact,
    ) -> Result<Vec<u8>, Error> {
        if !valid_digest(digest) {
            return Err(Error::CorruptArtifact("invalid hash".into()));
        }
        let label = match kind {
            BrowserArtifact::Screenshot => "screenshot",
            BrowserArtifact::Trace => "trace",
        };
        let row = sqlx::query(
            "SELECT sha256, bytes FROM evidence WHERE run_id = ? AND sha256 = ? AND kind = ?",
        )
        .bind(run)
        .bind(digest)
        .bind(label)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| Error::CorruptArtifact(digest.into()))?;
        let bytes = self.get(&blob_from_row(&row)?, kind.limit())?;
        if !kind.valid_bytes(&bytes) {
            return Err(Error::CorruptArtifact(digest.into()));
        }
        Ok(bytes)
    }
    pub async fn open(directory: &Path, redact_env: &[String]) -> Result<Self, Error> {
        private_directory(directory)?;
        let root = directory.canonicalize()?;
        private_directory(&root.join("artifacts"))?;
        let path = root.join("history.sqlite3");
        let db = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        if !db.metadata()?.is_file() {
            return Err(io::Error::other("store database must be a regular file").into());
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut *tx)
            .await?;
        if !(0..=2).contains(&version) {
            return Err(Error::Schema(version));
        }
        if version == 0 {
            sqlx::raw_sql(include_str!("store/001.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if version <= 1 {
            sqlx::raw_sql(include_str!("store/002.sql"))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(Self {
            root,
            pool,
            redactor: Redactor::from_environment(redact_env)?,
        })
    }

    pub async fn begin(&self, input: NewRun<'_>) -> Result<i64, Error> {
        let project = self.redactor.text(input.project);
        let plan = input.plan.map(serde_json::to_value).transpose()?;
        let redacted = plan.as_ref().map(|plan| self.redactor.json(plan.clone()));
        let plan_hash = plan
            .as_ref()
            .map(|plan| serde_json::to_vec(plan).map(|bytes| sha256(&bytes)))
            .transpose()?
            .unwrap_or_default();
        let replayable = plan.is_some()
            && plan == redacted
            && input.source_sha256.is_some()
            && input
                .plan
                .is_some_and(|plan| !plan.needs_snapshot() || input.snapshot.is_some());
        let metadata = json!({"proof_version": env!("CARGO_PKG_VERSION"), "host_os": std::env::consts::OS, "host_arch": std::env::consts::ARCH});
        let started = unix_ms();
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO projects (identity) VALUES (?) ON CONFLICT DO NOTHING")
            .bind(&project)
            .execute(&mut *tx)
            .await?;
        let project_id: i64 = sqlx::query_scalar("SELECT id FROM projects WHERE identity = ?")
            .bind(&project)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO tasks (project_id, kind, plan_sha256) VALUES (?, ?, ?) ON CONFLICT DO NOTHING")
            .bind(project_id).bind(input.kind).bind(&plan_hash).execute(&mut *tx).await?;
        let task: i64 = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE project_id = ? AND kind = ? AND plan_sha256 = ?",
        )
        .bind(project_id)
        .bind(input.kind)
        .bind(&plan_hash)
        .fetch_one(&mut *tx)
        .await?;
        let requirements: Vec<(String, bool)> = match input.plan {
            Some(StoredPlan::Fixtures(plan)) => plan
                .checks
                .iter()
                .map(|check| (check.id.clone(), check.required))
                .collect(),
            Some(StoredPlan::Sandbox(_)) => vec![("sandbox".into(), true)],
            Some(StoredPlan::Planner { draft, .. }) => draft.check_definitions(),
            None => Vec::new(),
        };
        for (position, (key, required)) in requirements.into_iter().enumerate() {
            sqlx::query("INSERT INTO requirements (task_id, position, check_key, required) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")
                .bind(task).bind(position as i64).bind(self.redactor.text(&key)).bind(required).execute(&mut *tx).await?;
        }
        let run = sqlx::query("INSERT INTO runs (task_id, rerun_of, started_at_ms, plan_json, replayable, runtime_identity, source_sha256, metadata_json, evidence_count) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(task).bind(input.rerun_of).bind(started).bind(redacted.map(|plan| plan.to_string())).bind(replayable)
            .bind(input.runtime_identity).bind(input.source_sha256).bind(metadata.to_string()).bind(i64::from(input.snapshot.is_some()))
            .execute(&mut *tx).await?.last_insert_rowid();
        if let Some(snapshot) = input.snapshot {
            insert_evidence(&mut tx, run, None, "source_manifest", snapshot).await?;
        }
        insert_event(&mut tx, run, 0, started, &json!({"type": "run_started"})).await?;
        tx.commit().await?;
        Ok(run)
    }

    pub async fn history(&self, limit: u32) -> Result<Vec<Value>, Error> {
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM runs ORDER BY id DESC LIMIT ?")
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        let mut history = Vec::with_capacity(ids.len());
        let mut cache = EvidenceCache::new();
        for id in ids {
            history.push(self.read_report(id, false, &mut cache).await?.0);
        }
        Ok(history)
    }

    pub async fn report(&self, run: i64) -> Result<(Value, bool), Error> {
        self.read_report(run, true, &mut EvidenceCache::new()).await
    }

    async fn read_report(
        &self,
        run: i64,
        full: bool,
        cache: &mut EvidenceCache,
    ) -> Result<(Value, bool), Error> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(RUN_BY_ID)
            .bind(run)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::MissingRun(run))?;
        let mut report = summary(&row)?;
        if !full && report["status"] == "unfinished" {
            return Ok((report, true));
        }
        let source_sha256: Option<String> = row.try_get("source_sha256")?;
        let artifacts = sqlx::query("SELECT evidence.kind, evidence.sha256, evidence.bytes, checks.position, checks.check_key, checks.required FROM evidence LEFT JOIN checks ON checks.id = evidence.check_id WHERE evidence.run_id = ? ORDER BY evidence.id")
            .bind(run).fetch_all(&mut *tx).await?;
        let events = if full {
            sqlx::query(
                "SELECT event_json, recorded_at_ms FROM events WHERE run_id = ? ORDER BY sequence",
            )
            .bind(run)
            .fetch_all(&mut *tx)
            .await?
        } else {
            Vec::new()
        };
        tx.commit().await?;
        let mut intact = artifacts.len() as i64 == row.try_get::<i64, _>("evidence_count")?;
        let mut shared_intact = intact;
        let mut required_intact = intact;
        let encoded_plan: Option<String> = row.try_get("plan_json")?;
        if row.try_get::<bool, _>("replayable")? {
            let plan_hash: String = row.try_get("plan_sha256")?;
            let plan_intact = encoded_plan
                .as_ref()
                .is_some_and(|plan| sha256(plan.as_bytes()) == plan_hash);
            intact &= plan_intact;
            shared_intact &= plan_intact;
            required_intact &= plan_intact;
            if !plan_intact {
                report["replayable"] = json!(false);
            }
        }
        let environment = read_json(Some(row.try_get("metadata_json")?))?;
        if report["replayable"] == true
            && report["kind"] == "planner"
            && browser_image_id(&environment).is_none()
        {
            let plan = encoded_plan
                .as_deref()
                .map(serde_json::from_str::<StoredPlan>)
                .transpose()?;
            if plan.is_some_and(|plan| plan.needs_browser_image()) {
                report["replayable"] = json!(false);
            }
        }
        let mut evidence = Vec::new();
        let mut damaged_checks = HashSet::new();
        for row in artifacts {
            let kind: String = row.try_get("kind")?;
            let blob = blob_from_row(&row)?;
            let source = if kind == "source_manifest" {
                source_sha256.clone()
            } else {
                None
            };
            let key = (kind.clone(), blob.sha256.clone(), blob.bytes, source);
            let verified = *cache.entry(key).or_insert_with(|| {
                if kind == "source_manifest" {
                    source_sha256
                        .as_ref()
                        .is_some_and(|digest| self.verify_snapshot(&blob, digest).is_ok())
                } else {
                    let limit = match kind.as_str() {
                        "screenshot" => BrowserArtifact::Screenshot.limit(),
                        "trace" => BrowserArtifact::Trace.limit(),
                        _ => MAX_EVIDENCE,
                    };
                    self.get(&blob, limit).is_ok()
                }
            });
            intact &= verified;
            let required = row.try_get::<Option<bool>, _>("required")?.unwrap_or(true);
            required_intact &= verified || !required;
            let position: Option<i64> = row.try_get("position")?;
            if !verified {
                if let Some(position) = position {
                    damaged_checks.insert(position as usize);
                } else {
                    shared_intact = false;
                }
            }
            if kind == "source_manifest" && !verified {
                report["replayable"] = json!(false);
            }
            if full {
                evidence.push(json!({"kind": kind, "check_id": row.try_get::<Option<String>, _>("check_key")?,
                    "position": position, "sha256": blob.sha256, "bytes": blob.bytes,
                    "path": valid_digest(&blob.sha256).then(|| blob.relative_path()), "verified": verified, "required": required}));
            }
        }
        if !required_intact && report["verdict"] == "passed" {
            downgrade_pass(&mut report);
            report["recorded_exit_code"] = report["exit_code"].clone();
            report["exit_code"] = json!(2);
        }
        report["evidence_intact"] = json!(intact);
        if !full {
            return Ok((report, intact));
        }
        let mut details = read_json(row.try_get("report_json")?)?;
        if !required_intact {
            downgrade_pass(&mut details);
        }
        if !intact {
            downgrade_damaged_checks(&mut details, shared_intact, &damaged_checks);
        }
        report["schema_version"] = json!(1);
        report["plan"] = read_json(encoded_plan)?;
        report["environment"] = environment;
        report["result"] = details;
        report["evidence"] = json!(evidence);
        report["events"] = Value::Array(
            events
                .into_iter()
                .map(|row| {
                    let mut event = read_json(Some(row.try_get("event_json")?))?;
                    event["recorded_at_ms"] = json!(row.try_get::<i64, _>("recorded_at_ms")?);
                    Ok(event)
                })
                .collect::<Result<Vec<_>, Error>>()?,
        );
        Ok((report, intact))
    }

    pub async fn replay(&self, id: i64) -> Result<Replay, Error> {
        let row = self.run_row(id).await?;
        if !row.try_get::<bool, _>("replayable")?
            || row.try_get::<Option<i64>, _>("finished_at_ms")?.is_none()
        {
            return Err(Error::ReplayUnavailable(id));
        }
        let encoded: Option<String> = row.try_get("plan_json")?;
        let encoded = encoded.ok_or(Error::ReplayUnavailable(id))?;
        if sha256(encoded.as_bytes()) != row.try_get::<String, _>("plan_sha256")? {
            return Err(Error::CorruptArtifact("stored plan".into()));
        }
        let source_sha256 = row
            .try_get::<Option<String>, _>("source_sha256")?
            .ok_or(Error::ReplayUnavailable(id))?;
        let plan = serde_json::from_str::<StoredPlan>(&encoded)?;
        let environment = read_json(Some(row.try_get("metadata_json")?))?;
        let browser_image_id = browser_image_id(&environment).map(str::to_owned);
        if plan.needs_browser_image() && browser_image_id.is_none() {
            return Err(Error::BrowserImageUnavailable(id));
        }
        let snapshot = if plan.needs_snapshot() {
            let row = sqlx::query(
                "SELECT sha256, bytes FROM evidence WHERE run_id = ? AND kind = 'source_manifest'",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Error::ReplayUnavailable(id))?;
            Some(blob_from_row(&row)?)
        } else {
            None
        };
        Ok(Replay {
            plan,
            source_sha256,
            snapshot,
            runtime_identity: row.try_get("runtime_identity")?,
            project: row.try_get("identity")?,
            browser_image_id,
        })
    }

    async fn run_row(&self, run: i64) -> Result<sqlx::sqlite::SqliteRow, Error> {
        sqlx::query(RUN_BY_ID)
            .bind(run)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Error::MissingRun(run))
    }
}

fn browser_image_id(environment: &Value) -> Option<&str> {
    environment["tools"]["browser_image_id"]
        .as_str()
        .filter(|id| crate::sandbox::valid_browser_image_id(id))
}

fn downgrade_pass(summary: &mut Value) {
    if summary["verdict"] == "passed" {
        summary["recorded_verdict"] = json!("passed");
        summary["verdict"] = json!("inconclusive");
    }
}

fn downgrade_damaged_checks(
    details: &mut Value,
    shared_intact: bool,
    damaged_positions: &HashSet<usize>,
) {
    let mut affected_checks = HashSet::new();
    if let Some(checks) = details.get_mut("checks").and_then(Value::as_array_mut) {
        for (position, check) in checks.iter_mut().enumerate() {
            if !shared_intact || damaged_positions.contains(&position) {
                if check["verdict"] == "passed" {
                    downgrade_pass(check);
                    check["reason"] = json!({"code":"evidence_integrity","message":"Stored verification evidence is missing or damaged"});
                }
                if let Some(id) = check["check_id"].as_str() {
                    affected_checks.insert(id.to_owned());
                }
            }
        }
    }
    if let Some(criteria) = details.get_mut("criteria").and_then(Value::as_array_mut) {
        for criterion in criteria {
            let affected = criterion["check_ids"].as_array().is_some_and(|ids| {
                ids.iter()
                    .any(|id| id.as_str().is_some_and(|id| affected_checks.contains(id)))
            });
            if (!shared_intact || affected) && criterion["verdict"] == "passed" {
                downgrade_pass(criterion);
                criterion["reason"] = json!("Stored verification evidence is missing or damaged");
            }
        }
    }
}

fn summary(row: &sqlx::sqlite::SqliteRow) -> Result<Value, Error> {
    let finished: Option<i64> = row.try_get("finished_at_ms")?;
    let plan: String = row.try_get("plan_sha256")?;
    Ok(json!({
        "run_id": row.try_get::<i64, _>("id")?, "project": row.try_get::<String, _>("identity")?,
        "kind": row.try_get::<String, _>("kind")?, "status": if finished.is_some() { "finished" } else { "unfinished" },
        "verdict": row.try_get::<String, _>("verdict")?, "rerun_of": row.try_get::<Option<i64>, _>("rerun_of")?,
        "started_at_ms": row.try_get::<i64, _>("started_at_ms")?, "finished_at_ms": finished,
        "exit_code": row.try_get::<Option<i64>, _>("exit_code")?, "plan_sha256": (!plan.is_empty()).then_some(plan),
        "source_sha256": row.try_get::<Option<String>, _>("source_sha256")?,
        "runtime_identity": row.try_get::<String, _>("runtime_identity")?,
        "replayable": finished.is_some() && row.try_get::<bool, _>("replayable")?,
        "evidence_intact": null,
    }))
}

fn read_json(text: Option<String>) -> Result<Value, Error> {
    Ok(text
        .map(|text| serde_json::from_str(&text))
        .transpose()?
        .unwrap_or(Value::Null))
}

fn blob_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Blob, Error> {
    Ok(Blob {
        sha256: row.try_get("sha256")?,
        bytes: row.try_get::<i64, _>("bytes")? as u64,
    })
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn verdict_name(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Passed => "passed",
        Verdict::Failed => "failed",
        Verdict::Inconclusive => "inconclusive",
        Verdict::Blocked => "blocked",
        Verdict::Skipped => "skipped",
    }
}

async fn insert_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    run: i64,
    sequence: i64,
    time: i64,
    event: &Value,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO events (run_id, sequence, recorded_at_ms, event_json) VALUES (?, ?, ?, ?)",
    )
    .bind(run)
    .bind(sequence)
    .bind(time)
    .bind(event.to_string())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_evidence(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    run: i64,
    check: Option<i64>,
    kind: &str,
    blob: &Blob,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO evidence (run_id, check_id, kind, sha256, bytes) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(run)
    .bind(check)
    .bind(kind)
    .bind(&blob.sha256)
    .bind(blob.bytes as i64)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use proof_core::{Check, CheckAction, CheckResult};

    use super::*;
    use crate::{ReportedCheck, RunReport};

    #[tokio::test]
    async fn interrupted_records_and_unobserved_passes_are_inconclusive() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("store");
        let store = Store::open(&path, &[]).await.unwrap();
        let plan = StoredPlan::Fixtures(VerificationPlan {
            checks: vec![Check {
                id: "required".into(),
                required: true,
                timeout_seconds: 1,
                action: CheckAction::Process {
                    executable: "/bin/sh".into(),
                    args: vec!["fixtures/passing/check.sh".into()],
                },
            }],
        });
        let id = store
            .begin(NewRun {
                project: "test",
                kind: "fixtures",
                plan: Some(&plan),
                runtime_identity: "fixture-test",
                source_sha256: Some("fixture-source"),
                snapshot: None,
                rerun_of: None,
            })
            .await
            .unwrap();
        store.pool.close().await;
        let store = Store::open(&path, &[]).await.unwrap();
        let history = store.history(1).await.unwrap();
        assert_eq!(history[0]["status"], "unfinished");
        assert_eq!(history[0]["verdict"], "inconclusive");
        assert!(matches!(
            store.replay(id).await,
            Err(Error::ReplayUnavailable(_))
        ));

        let report = RunReport {
            verdict: Verdict::Passed,
            cancelled: false,
            error: None,
            checks: vec![ReportedCheck {
                required: true,
                result: CheckResult {
                    check_id: "required".into(),
                    verdict: Verdict::Passed,
                    duration_ms: 1,
                    reason: None,
                    evidence: Vec::new(),
                },
            }],
        };
        let (stored, exit) = store
            .complete(id, Observation::Fixtures(&report))
            .await
            .unwrap();
        assert_eq!(exit, 2);
        assert_eq!(stored["verdict"], "inconclusive");
        assert_eq!(
            stored["retention_issue"],
            "Required check evidence is incomplete"
        );
    }
}
