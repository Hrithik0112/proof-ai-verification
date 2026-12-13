use std::future::Future;

use base64::{Engine, engine::general_purpose::STANDARD};
use proof_core::{Assertion, BrowserArtifact, Evidence, VerifierKind};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::OnceCell;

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

pub(crate) struct BrowserRuntime<'a> {
    recorded_image: Option<&'a str>,
    image: OnceCell<Result<String, String>>,
}

impl<'a> BrowserRuntime<'a> {
    pub(crate) fn new(recorded_image: Option<&'a str>) -> Self {
        Self {
            recorded_image,
            image: OnceCell::new(),
        }
    }

    pub(crate) fn resolved_image(&self) -> Option<&str> {
        self.image.get()?.as_ref().ok().map(String::as_str)
    }

    pub(super) async fn resolve(&self, docker: &Docker) -> Result<String, String> {
        self.image.get_or_init(|| async {
            let reference = self.recorded_image.unwrap_or(BROWSER_IMAGE);
            let output = docker.checked(["image", "inspect", "--format", "{{json .}}", reference]).await
                .map_err(|error| match self.recorded_image {
                    Some(id) => format!("The original Playwright image {id} is unavailable: {error}"),
                    None => format!("Build the Playwright sidecar with docker build -t {BROWSER_IMAGE} docker/playwright: {error}"),
                })?;
            let config: Value = serde_json::from_str(&output.stdout.text).map_err(|error| error.to_string())?;
            let id = config["Id"].as_str().filter(|id| valid_browser_image_id(id))
                .ok_or("invalid Playwright image ID")?;
            let volumes = config["Config"]["Volumes"].as_object();
            if self.recorded_image.is_some_and(|expected| expected != id)
                || config["Config"]["Labels"]["dev.proof.playwright"] != "1.66.0"
                || volumes.is_some_and(|volumes| !volumes.is_empty())
            {
                return Err("unexpected Playwright sidecar image configuration".into());
            }
            Ok(id.into())
        }).await.clone()
    }
}

pub(crate) fn valid_browser_image_id(id: &str) -> bool {
    id.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

pub(crate) struct Verification<'a> {
    pub action: &'a Action,
    pub browser: &'a BrowserRuntime<'a>,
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
    pub async fn prepare(docker: &Docker, verification: Verification<'a>) -> Result<Self> {
        let Verification { action, browser } = verification;
        match action {
            Action::Http { .. } => Ok(Self {
                action,
                image: image().into(),
                kind: VerifierKind::Http,
            }),
            Action::Browser { .. } => Ok(Self {
                action,
                image: browser
                    .resolve(docker)
                    .await
                    .map_err(|message| SandboxReason::ImageUnavailable { message })?,
                kind: VerifierKind::Browser,
            }),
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
    use std::{fs, os::unix::fs::PermissionsExt};

    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn browser_pins_the_first_image_and_replay_never_falls_back_to_the_tag() {
        let temp = tempfile::tempdir().unwrap();
        let client = temp.path().join("docker");
        fs::write(
            &client,
            "#!/bin/sh\nprintf '%s\\n' \"$9\" >> \"$4/references\"\n/bin/cat \"$4/image.json\"\n",
        )
        .unwrap();
        fs::set_permissions(&client, fs::Permissions::from_mode(0o700)).unwrap();
        let docker = Docker::test_client(client, temp.path().to_owned());
        let original = format!("sha256:{}", "a".repeat(64));
        let replacement = format!("sha256:{}", "b".repeat(64));
        let image_config = |id: &str| {
            json!({
                "Id": id, "Config": {"Labels":{"dev.proof.playwright":"1.66.0"}, "Volumes": null}
            })
            .to_string()
        };
        let inspect = temp.path().join("image.json");
        fs::write(&inspect, image_config(&original)).unwrap();
        let fresh = BrowserRuntime::new(None);
        assert_eq!(fresh.resolve(&docker).await.unwrap(), original);
        fs::write(&inspect, image_config(&replacement)).unwrap();
        assert_eq!(fresh.resolve(&docker).await.unwrap(), original);
        assert!(
            BrowserRuntime::new(Some(&original))
                .resolve(&docker)
                .await
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(temp.path().join("references")).unwrap(),
            format!("{BROWSER_IMAGE}\n{original}\n"),
        );
    }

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
