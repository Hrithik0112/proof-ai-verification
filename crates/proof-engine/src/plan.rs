use std::{collections::HashSet, fs, io, path::Path, time::Duration};

use proof_core::{CheckAction, VerificationPlan};
use sha2::{Digest, Sha256};
use thiserror::Error;

const MAX_TIMEOUT_SECONDS: u64 = 300;

#[derive(Debug)]
pub struct PreparedPlan {
    pub(crate) checks: Vec<PreparedCheck>,
    definition: VerificationPlan,
}

#[derive(Debug)]
pub(crate) struct PreparedCheck {
    pub id: String,
    pub required: bool,
    pub timeout: Duration,
    pub script: &'static [u8],
}

#[derive(Debug, Error)]
pub enum PlanError {
    #[error("plan file must have a .toml or .json extension")]
    Format,
    #[error("could not read plan: {0}")]
    Read(#[from] io::Error),
    #[error("invalid TOML plan: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid JSON plan: {0}")]
    Json(#[from] serde_json::Error),
    #[error("plan must include at least one required check")]
    NoRequiredChecks,
    #[error("check IDs must contain a non-whitespace character")]
    EmptyId,
    #[error("duplicate check ID {0:?}")]
    DuplicateId(String),
    #[error("check {0:?} must have a timeout between 1 and {MAX_TIMEOUT_SECONDS} seconds")]
    Timeout(String),
    #[error("check {0:?} does not select an approved built-in fixture")]
    Unapproved(String),
}

impl PreparedPlan {
    pub fn definition(&self) -> &VerificationPlan {
        &self.definition
    }

    pub fn fixture_digest(&self) -> String {
        let mut digest = Sha256::new();
        for check in &self.checks {
            digest.update((check.script.len() as u64).to_be_bytes());
            digest.update(check.script);
        }
        format!("{:x}", digest.finalize())
    }

    pub fn load(path: &Path) -> Result<Self, PlanError> {
        let plan: VerificationPlan = match path.extension().and_then(|extension| extension.to_str())
        {
            Some("json") => serde_json::from_slice(&fs::read(path)?)?,
            Some("toml") => toml::from_str(&fs::read_to_string(path)?)?,
            _ => return Err(PlanError::Format),
        };

        Self::try_from(plan)
    }
}

impl TryFrom<VerificationPlan> for PreparedPlan {
    type Error = PlanError;

    fn try_from(plan: VerificationPlan) -> Result<Self, Self::Error> {
        if !plan.checks.iter().any(|check| check.required) {
            return Err(PlanError::NoRequiredChecks);
        }

        let mut ids = HashSet::new();
        let mut checks = Vec::with_capacity(plan.checks.len());
        for check in &plan.checks {
            if check.id.trim().is_empty() {
                return Err(PlanError::EmptyId);
            }
            if !ids.insert(&check.id) {
                return Err(PlanError::DuplicateId(check.id.clone()));
            }
            if !(1..=MAX_TIMEOUT_SECONDS).contains(&check.timeout_seconds) {
                return Err(PlanError::Timeout(check.id.clone()));
            }
            let CheckAction::Process { executable, args } = &check.action;
            let script = fixture_script(executable, args)
                .ok_or_else(|| PlanError::Unapproved(check.id.clone()))?;
            checks.push(PreparedCheck {
                id: check.id.clone(),
                required: check.required,
                timeout: Duration::from_secs(check.timeout_seconds),
                script,
            });
        }

        Ok(Self {
            checks,
            definition: plan,
        })
    }
}

fn fixture_script(executable: &str, args: &[String]) -> Option<&'static [u8]> {
    if executable != "/bin/sh" {
        return None;
    }
    let [fixture] = args else { return None };

    // These strings identify embedded scripts. They are never used as filesystem paths.
    match fixture.as_str() {
        "fixtures/passing/check.sh" => Some(include_bytes!("../../../fixtures/passing/check.sh")),
        "fixtures/failing/check.sh" => Some(include_bytes!("../../../fixtures/failing/check.sh")),
        "fixtures/timeout/check.sh" => Some(include_bytes!("../../../fixtures/timeout/check.sh")),
        _ => None,
    }
}
