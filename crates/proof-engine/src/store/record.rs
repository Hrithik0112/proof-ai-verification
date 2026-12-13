use base64::{Engine, engine::general_purpose::STANDARD};
use proof_core::{BrowserArtifact, Evidence, Verdict, VerifierKind};
use serde_json::{Value, json};

use crate::{
    RunReport, aggregate_required, has_required_evidence, planner::PlannedReport,
    sandbox::SandboxReport,
};

use super::{
    Blob, Error, MAX_EVIDENCE, Store, insert_event, insert_evidence, unix_ms, verdict_name,
};

pub enum Observation<'a> {
    Fixtures(&'a RunReport),
    Sandbox(&'a SandboxReport),
    Planner(&'a PlannedReport),
}

struct RecordedCheck {
    key: String,
    required: bool,
    verdict: Verdict,
    result: Value,
    observed: bool,
    evidence: Vec<(&'static str, Blob)>,
}

impl Store {
    pub async fn complete(
        &self,
        id: i64,
        observation: Observation<'_>,
    ) -> Result<(Value, u8), Error> {
        let row = self.run_row(id).await?;
        let retain_visuals: bool = row.try_get("replayable")?;
        let (mut verdict, mut exit, mut result, checks, versions) = match observation {
            Observation::Fixtures(report) => (
                report.verdict,
                report.exit_code(),
                serde_json::to_value(report)?,
                self.fixture_checks(report, retain_visuals)?,
                json!({}),
            ),
            Observation::Sandbox(report) => (
                report.verdict,
                report.exit_code(),
                serde_json::to_value(report)?,
                vec![self.sandbox_check(report)?],
                json!({"docker_version": report.docker_version, "container_image": report.image}),
            ),
            Observation::Planner(report) => (
                report.run.verdict,
                report.run.exit_code(),
                serde_json::to_value(report)?,
                self.fixture_checks(&report.run, retain_visuals)?,
                json!({"docker_version": report.docker_version, "container_image": report.image,
                    "verifier_image": report.verifier_image, "browser_image_id": report.browser_image_id}),
            ),
        };

        let mut reason = None;
        if verdict == Verdict::Passed {
            let expected: Vec<(String, bool)> = sqlx::query_as(
                "SELECT check_key, required FROM requirements WHERE task_id = ? ORDER BY position",
            )
            .bind(row.try_get::<i64, _>("task_id")?)
            .fetch_all(&self.pool)
            .await?;
            let checks_match = expected.len() == checks.len()
                && expected
                    .iter()
                    .zip(&checks)
                    .all(|((key, required), check)| {
                        *key == self.redactor.text(&check.key) && *required == check.required
                    });
            let observed = aggregate_required(
                checks
                    .iter()
                    .filter(|check| check.required)
                    .map(|check| (check.verdict, check.observed)),
                false,
            );
            reason = if !checks_match || observed != Verdict::Passed {
                Some("Required check evidence is incomplete")
            } else if !row.try_get::<bool, _>("replayable")? {
                Some("Exact plan or source was unavailable for retention")
            } else {
                None
            };
            if reason.is_some() {
                verdict = Verdict::Inconclusive;
                exit = 2;
            }
        }
        result = self.redactor.json(result);
        if matches!(
            observation,
            Observation::Fixtures(_) | Observation::Planner(_)
        ) {
            result["checks"] =
                Value::Array(checks.iter().map(|check| check.result.clone()).collect());
        } else if let Some(check) = checks.first() {
            result["stdout"] = check.result["stdout"].clone();
            result["stderr"] = check.result["stderr"].clone();
        }
        result["verdict"] = json!(verdict);
        result["run_id"] = json!(id);
        if let Some(reason) = reason {
            result["retention_issue"] = json!(reason);
        }

        let receipt =
            json!({"run_id": id, "verdict": verdict, "exit_code": exit, "reason": reason});
        let receipt_blob = self.put(&serde_json::to_vec(&receipt)?, MAX_EVIDENCE)?;
        let started_metadata: String = row.try_get("metadata_json")?;
        let mut metadata: Value = serde_json::from_str(&started_metadata)?;
        metadata["tools"] = self.redactor.json(versions);
        let finished = unix_ms();
        let mut tx = self.pool.begin().await?;
        let mut sequence = 1;
        for (position, check) in checks.into_iter().enumerate() {
            let key = self.redactor.text(&check.key);
            let position = position as i64;
            let check_id = sqlx::query("INSERT INTO checks (run_id, requirement_id, position, check_key, required, verdict, result_json) VALUES (?, (SELECT requirements.id FROM requirements JOIN runs ON runs.task_id = requirements.task_id WHERE runs.id = ? AND requirements.position = ?), ?, ?, ?, ?, ?)")
                .bind(id).bind(id).bind(position).bind(position).bind(&key).bind(check.required).bind(verdict_name(check.verdict))
                .bind(check.result.to_string()).execute(&mut *tx).await?.last_insert_rowid();
            for (kind, blob) in check.evidence {
                insert_evidence(&mut tx, id, Some(check_id), kind, &blob).await?;
            }
            insert_event(&mut tx, id, sequence, finished, &json!({"type": "check_finished", "check_id": key, "position": position, "verdict": check.verdict})).await?;
            sequence += 1;
        }
        if exit == 130 {
            insert_event(
                &mut tx,
                id,
                sequence,
                finished,
                &json!({"type": "run_cancelled"}),
            )
            .await?;
            sequence += 1;
        }
        insert_event(
            &mut tx,
            id,
            sequence,
            finished,
            &json!({"type": "run_finished", "verdict": verdict}),
        )
        .await?;
        insert_evidence(&mut tx, id, None, "run_status", &receipt_blob).await?;
        let updated = sqlx::query("UPDATE runs SET finished_at_ms = ?, verdict = ?, exit_code = ?, report_json = ?, metadata_json = ?, evidence_count = (SELECT count(*) FROM evidence WHERE run_id = ?) WHERE id = ? AND finished_at_ms IS NULL")
            .bind(finished).bind(verdict_name(verdict)).bind(exit).bind(result.to_string()).bind(metadata.to_string()).bind(id).bind(id)
            .execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(std::io::Error::other("run was already finalized").into());
        }
        tx.commit().await?;
        Ok((result, exit))
    }

    fn fixture_checks(
        &self,
        report: &RunReport,
        retain_visuals: bool,
    ) -> Result<Vec<RecordedCheck>, Error> {
        report
            .checks
            .iter()
            .map(|check| {
                let mut result = self.redactor.json(serde_json::to_value(check)?);
                let mut evidence = Vec::new();
                let mut evidence_json = Vec::new();
                let sensitive_observations = check.result.evidence.iter().any(|item| match item {
                    Evidence::Observations { observations, .. } => observations.iter().any(|assertion| {
                        self.redactor.contains(assertion.label.as_bytes())
                            || self.redactor.json(assertion.expected.clone()) != assertion.expected
                            || self.redactor.json(assertion.actual.clone()) != assertion.actual
                    }),
                    _ => false,
                });
                for item in &check.result.evidence {
                    let (kind, data, rendered) = match item {
                        Evidence::Stdout { text, truncated }
                        | Evidence::Stderr { text, truncated } => {
                            let kind = if matches!(item, Evidence::Stdout { .. }) {
                                "stdout"
                            } else {
                                "stderr"
                            };
                            let (text, truncated) = self.log(text, *truncated);
                            (
                                kind,
                                text.as_bytes().to_vec(),
                                json!({"type": kind, "text": text, "truncated": truncated}),
                            )
                        }
                        Evidence::ExitStatus { .. } => {
                            let rendered = serde_json::to_value(item)?;
                            ("exit_status", serde_json::to_vec(&rendered)?, rendered)
                        }
                        Evidence::Observations { .. } => {
                            let rendered = self.redactor.json(serde_json::to_value(item)?);
                            ("observations", serde_json::to_vec(&rendered)?, rendered)
                        }
                        Evidence::BrowserArtifact { kind, base64 } => {
                            if !retain_visuals || sensitive_observations { continue; }
                            let (label, media_type) = match kind {
                                BrowserArtifact::Screenshot => ("screenshot", "image/png"),
                                BrowserArtifact::Trace => ("trace", "application/zip"),
                            };
                            let data = STANDARD.decode(base64).map_err(|_| Error::CorruptArtifact(label.into()))?;
                            if !kind.valid_bytes(&data) {
                                return Err(Error::CorruptArtifact(label.into()));
                            }
                            if self.redactor.contains(&data) { continue; }
                            let blob = self.put(&data, kind.limit())?;
                            evidence_json.push(json!({"type":"browser_artifact", "kind":label, "media_type":media_type,
                                "bytes":blob.bytes, "sha256":blob.sha256, "path":blob.relative_path()}));
                            evidence.push((label, blob));
                            continue;
                        }
                    };
                    evidence.push((kind, self.put(&data, MAX_EVIDENCE)?));
                    evidence_json.push(rendered);
                }
                result["evidence"] = json!(evidence_json);
                let browser = check.result.evidence.iter().any(|item| matches!(item, Evidence::Observations { verifier: VerifierKind::Browser, .. }));
                let artifacts_retained = !browser || ["screenshot", "trace"].into_iter().all(|kind| evidence.iter().any(|(label, _)| *label == kind));
                Ok(RecordedCheck {
                    key: check.result.check_id.clone(),
                    required: check.required,
                    verdict: check.result.verdict,
                    result,
                    observed: has_required_evidence(&check.result.evidence) && artifacts_retained,
                    evidence,
                })
            })
            .collect()
    }

    fn sandbox_check(&self, report: &SandboxReport) -> Result<RecordedCheck, Error> {
        let mut evidence = Vec::new();
        let mut result = self.redactor.json(serde_json::to_value(report)?);
        for (kind, log) in [("stdout", &report.stdout), ("stderr", &report.stderr)] {
            let (text, truncated) = self.log(&log.text, log.truncated);
            if report.ready || report.container_exit_code.is_some() || !text.is_empty() {
                evidence.push((kind, self.put(text.as_bytes(), MAX_EVIDENCE)?));
            }
            result[kind] = json!({"text": text, "truncated": truncated});
        }
        let observed = json!({"exit_code": report.container_exit_code, "ready": report.ready});
        let kind = if report.ready {
            "readiness"
        } else {
            "exit_status"
        };
        if report.ready || report.container_exit_code.is_some() {
            evidence.push((
                kind,
                self.put(&serde_json::to_vec(&observed)?, MAX_EVIDENCE)?,
            ));
        }
        Ok(RecordedCheck {
            key: "sandbox".into(),
            required: true,
            verdict: report.verdict,
            observed: report.source_sha256.is_some()
                && (report.ready || report.container_exit_code == Some(0)),
            result,
            evidence,
        })
    }

    fn log(&self, text: &str, truncated: bool) -> (String, bool) {
        let mut text = self.redactor.text(text);
        let bounded = text.len() > MAX_EVIDENCE as usize;
        if bounded {
            text.truncate(text.floor_char_boundary(MAX_EVIDENCE as usize));
        }
        (text, truncated || bounded)
    }
}

use sqlx::Row;
