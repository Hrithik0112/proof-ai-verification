use std::future::Future;

use base64::{Engine, engine::general_purpose::STANDARD};
use proof_core::{Assertion, BrowserArtifact, Evidence, VerifierKind};
use serde::Deserialize;
use serde_json::Value;

use crate::planner::Action;

use super::{
    Budget, Container, Docker, Result, SandboxReason, SandboxReport, Session, container_error,
    image,
};

const BROWSER_IMAGE: &str = "proof-playwright:1.66.0";
pub(super) fn browser_image() -> &'static str {
    BROWSER_IMAGE
}
const FRAME_LIMIT: usize = 5 * 1024 * 1024;

pub(super) struct Controller<'a> {
    action: &'a Action,
    pub image: String,
    kind: VerifierKind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    outcome: Outcome,
    message: Option<String>,
    observations: Vec<Assertion>,
    artifacts: Vec<Artifact>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Passed,
    Failed,
    Error,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    kind: BrowserArtifact,
    base64: String,
}

pub(crate) fn runtime_fingerprint() -> [&'static str; 4] {
    [
        include_str!("verify.cjs"),
        include_str!("../../../../docker/playwright/Dockerfile"),
        include_str!("../../../../docker/playwright/package-lock.json"),
        BROWSER_IMAGE,
    ]
}

impl<'a> Controller<'a> {
    pub async fn prepare(docker: &Docker, action: &'a Action) -> Result<Self> {
        match action {
            Action::Http { .. } => Ok(Self {
                action,
                image: image().into(),
                kind: VerifierKind::Http,
            }),
            Action::Browser { .. } => {
                let output = docker.checked(["image", "inspect", "--format", "{{json .}}", BROWSER_IMAGE]).await
                    .map_err(|message| SandboxReason::ImageUnavailable { message: format!("Build the Playwright sidecar with docker build -t {BROWSER_IMAGE} docker/playwright. {message}") })?;
                let config: Value =
                    serde_json::from_str(&output.stdout.text).map_err(container_error)?;
                let id = config["Id"]
                    .as_str()
                    .filter(|id| {
                        id.strip_prefix("sha256:").is_some_and(|digest| {
                            digest.len() == 64
                                && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                    })
                    .ok_or_else(|| container_error("invalid Playwright image ID"))?;
                let volumes = config["Config"]["Volumes"].as_object();
                if config["Config"]["Labels"]["dev.proof.playwright"] != "1.66.0"
                    || volumes.is_some_and(|volumes| !volumes.is_empty())
                {
                    return Err(container_error(
                        "unexpected Playwright sidecar image configuration",
                    ));
                }
                Ok(Self {
                    action,
                    image: id.into(),
                    kind: VerifierKind::Browser,
                })
            }
            Action::NpmScript { .. } => Err(container_error("process checks do not use a sidecar")),
        }
    }
}

impl Session {
    pub(super) async fn verify<F: Future<Output = ()>>(
        &mut self,
        app: &str,
        controller: Controller<'_>,
        budget: &mut Budget<F>,
        report: &mut SandboxReport,
    ) -> Result<()> {
        let input = serde_json::to_string(controller.action).map_err(container_error)?;
        let verifier = self
            .create(Container {
                role: "verifier",
                image: &controller.image,
                network: &format!("container:{app}"),
                entrypoint: "/usr/bin/env",
                mounts: &[],
                archive: true,
                command: vec![
                    "node".into(),
                    "-e".into(),
                    include_str!("verify.cjs").into(),
                    "--".into(),
                    input,
                ],
            })
            .await?;
        let output = budget.wait(async {
            tokio::select! {
                result = self.docker.output_with_limit(["container", "start", "--attach", &verifier], None, FRAME_LIMIT) => result.map_err(container_error),
                result = self.wait(app) => {
                    result?;
                    Err(container_error("application exited during verification"))
                }
            }
        }).await?;
        if !output.status.success() || output.stdout.truncated {
            return Err(container_error(
                "verifier failed to return a bounded result",
            ));
        }
        let state = self
            .docker
            .state(&verifier)
            .await
            .map_err(container_error)?;
        budget.check().await?;
        if state.status != "exited"
            || state.exit_code != 0
            || state.oom_killed
            || !state.error.is_empty()
        {
            return Err(container_error("verifier container exited unsuccessfully"));
        }
        let frame: Frame = serde_json::from_str(&output.stdout.text)
            .map_err(|_| container_error("verifier returned invalid result data"))?;
        frame.attach(controller.kind, report)
    }
}

impl Frame {
    fn attach(self, verifier: VerifierKind, report: &mut SandboxReport) -> Result<()> {
        let any_failed = self.observations.iter().any(|item| !item.matched);
        if self.observations.len() > 24
            || self.artifacts.len() > 3
            || (verifier == VerifierKind::Http && !self.artifacts.is_empty())
            || matches!(self.outcome, Outcome::Passed)
                && (self.observations.is_empty() || any_failed)
            || matches!(self.outcome, Outcome::Failed) && !any_failed
        {
            return Err(container_error(
                "verifier returned inconsistent observations",
            ));
        }
        let mut reports = Vec::new();
        for artifact in self.artifacts {
            let data = STANDARD.decode(&artifact.base64).map_err(container_error)?;
            if !artifact.kind.valid_bytes(&data) {
                return Err(container_error(
                    "verifier returned an invalid browser artifact",
                ));
            }
            reports.push(Evidence::BrowserArtifact {
                kind: artifact.kind,
                base64: artifact.base64,
            });
        }
        report.verification.push(Evidence::Observations {
            verifier,
            observations: self.observations,
        });
        report.verification.extend(reports);
        match self.outcome {
            Outcome::Passed => Ok(()),
            Outcome::Failed => Err(SandboxReason::AssertionFailed),
            Outcome::Error => Err(container_error(
                self.message
                    .unwrap_or_else(|| "verifier could not complete".into()),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn failed_assertions_are_distinct_from_inconsistent_controller_output() {
        let mut frame = json!({"outcome":"failed","message":null,"artifacts":[],
            "observations":[{"label":"HTTP status","expected":401,"actual":200,"matched":false}]});
        let mut report = SandboxReport::pending();
        assert!(matches!(
            serde_json::from_value::<Frame>(frame.clone())
                .unwrap()
                .attach(VerifierKind::Http, &mut report),
            Err(SandboxReason::AssertionFailed)
        ));
        assert!(!crate::has_required_evidence(&report.verification));

        frame["outcome"] = json!("passed");
        let mut report = SandboxReport::pending();
        assert!(matches!(
            serde_json::from_value::<Frame>(frame)
                .unwrap()
                .attach(VerifierKind::Http, &mut report),
            Err(SandboxReason::ContainerError { .. })
        ));
        assert!(report.verification.is_empty());
    }

    #[test]
    fn browser_pass_evidence_requires_both_trace_and_screenshot() {
        let mut frame = json!({"outcome":"passed","message":null,
            "observations":[{"label":"visible","expected":true,"actual":true,"matched":true}],
            "artifacts":[{"kind":"screenshot","base64":STANDARD.encode(b"\x89PNG\r\n\x1a\n")} ]});
        let mut report = SandboxReport::pending();
        serde_json::from_value::<Frame>(frame.clone())
            .unwrap()
            .attach(VerifierKind::Browser, &mut report)
            .unwrap();
        assert!(!crate::has_required_evidence(&report.verification));

        frame["artifacts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"trace","base64":STANDARD.encode(b"PK\x03\x04")}));
        let mut report = SandboxReport::pending();
        serde_json::from_value::<Frame>(frame)
            .unwrap()
            .attach(VerifierKind::Browser, &mut report)
            .unwrap();
        assert!(crate::has_required_evidence(&report.verification));
    }
}
