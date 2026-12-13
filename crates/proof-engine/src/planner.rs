//! Approved requirements and typed verification plans.

mod execution;
pub mod provider;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::repository::{Framework, PackageManager, Repository, RepositoryError};

pub(crate) use execution::execute_with_progress;
pub use execution::{Coverage, PlannedReport, capture_snapshot, execute, runtime_identity};

const SPEC_LIMIT: u64 = 32 * 1024;
const DOCUMENT_LIMIT: u64 = 256 * 1024;
const MAX_CHECKS: usize = 24;
const MAX_TOTAL_SECONDS: u64 = 600;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    #[error("{0}")]
    Invalid(String),
    #[error(
        "the request differs from the approved sharing preview; review the current preview and pass its digest with --send"
    )]
    Consent,
    #[error("OpenAI returned HTTP {0}")]
    ProviderStatus(u16),
    #[error("OpenAI transport failed or timed out")]
    Transport,
    #[error("OpenAI returned an incomplete, refused or invalid structured response")]
    ProviderOutput,
    #[error("{0}")]
    Keychain(&'static str),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    pub criteria: Vec<Criterion>,
}

pub struct ApprovedRequirements(pub(crate) Requirements);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Criterion {
    pub id: String,
    pub statement: String,
    pub source_text: String,
    pub required: bool,
    pub ambiguity: Option<String>,
}

impl Requirements {
    pub fn validate(&self, source: Option<&str>) -> Result<(), Error> {
        if !(1..=32).contains(&self.criteria.len())
            || !self.criteria.iter().any(|item| item.required)
        {
            return Err(invalid(
                "requirements need 1–32 criteria and at least one required criterion",
            ));
        }
        let mut ids = BTreeSet::new();
        for item in &self.criteria {
            if !identifier(&item.id)
                || !ids.insert(&item.id)
                || !text(&item.statement, 1000)
                || !text(&item.source_text, 2000)
                || item
                    .ambiguity
                    .as_ref()
                    .is_some_and(|value| !text(value, 1000))
            {
                return Err(invalid(
                    "each criterion needs a unique ID, statement, source excerpt and a valid ambiguity marker",
                ));
            }
            if source.is_some_and(|source| !source.contains(&item.source_text)) {
                return Err(invalid(
                    "criterion source text must appear verbatim in the specification",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    PreImplementation,
    Retrospective,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub frameworks: Vec<String>,
    pub package_manager: Option<String>,
    pub npm_scripts: Vec<String>,
}

impl Context {
    pub fn inspect(path: &Path) -> Result<(PathBuf, Self), Error> {
        let repo = Repository::discover(path)?;
        let project = repo.project(BTreeMap::new())?;
        let frameworks = project
            .frameworks
            .iter()
            .map(|framework| match framework {
                Framework::NextJs => "next_js".into(),
                Framework::Vite => "vite".into(),
            })
            .collect();
        let npm_scripts = if project.package_manager == Some(PackageManager::Npm) {
            project
                .scripts
                .keys()
                .filter(|name| identifier(name))
                .take(64)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        Ok((
            repo.root().to_owned(),
            Self {
                frameworks,
                package_manager: project.package_manager.map(|manager| manager.to_string()),
                npm_scripts,
            },
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftPlan {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_request_sha256: Option<String>,
    pub mode: Mode,
    pub repository: Option<PathBuf>,
    pub context: Option<Context>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Server>,
    pub requirements: Requirements,
    pub checks: Vec<PlannedCheck>,
    pub unverified: Vec<Unverified>,
}

pub struct ApprovedPlan {
    pub(crate) draft: DraftPlan,
    pub(crate) fetch_dependencies: bool,
    pub(crate) sha256: String,
}

impl ApprovedPlan {
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn draft(&self) -> &DraftPlan {
        &self.draft
    }
    pub fn fetch_dependencies(&self) -> bool {
        self.fetch_dependencies
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DraftChecks {
    pub server: Option<Server>,
    pub checks: Vec<PlannedCheck>,
    pub unverified: Vec<Unverified>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub script: String,
    pub port: u16,
    pub ready_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonAssertion {
    pub pointer: String,
    pub equals: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedCheck {
    pub id: String,
    pub criterion_ids: Vec<String>,
    pub timeout_seconds: u64,
    pub action: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    NpmScript {
        script: String,
    },
    Http {
        port: u16,
        path: String,
        method: Method,
        expected_status: u16,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        json_assertions: Vec<JsonAssertion>,
    },
    Browser {
        port: u16,
        steps: Vec<BrowserStep>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Get,
    Head,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserStep {
    Navigate { path: String },
    Fill { selector: String, value: String },
    Click { selector: String },
    Reload,
    Screenshot,
    AssertVisible { selector: String, text: String },
    AssertAbsent { selector: String, text: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unverified {
    pub criterion_id: String,
    pub reason: String,
}

impl DraftPlan {
    pub(crate) fn uses_browser(&self) -> bool {
        self.server.is_some()
            && self
                .checks
                .iter()
                .any(|check| matches!(check.action, Action::Browser { .. }))
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.requirements.validate(None)?;
        if self.schema_version != 1
            || self.provider_request_sha256.as_ref().is_some_and(|digest| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            || self.repository.is_some() != self.context.is_some()
            || self
                .repository
                .as_ref()
                .is_some_and(|repo| !repo.is_absolute())
            || (self.mode == Mode::Retrospective && self.repository.is_none())
        {
            return Err(invalid(
                "plan needs schema version 1 and a consistent repository context; retrospective plans require a repository",
            ));
        }
        if let Some(context) = &self.context
            && (context.frameworks.len() > 2
                || context
                    .frameworks
                    .iter()
                    .any(|name| !matches!(name.as_str(), "vite" | "next_js"))
                || context
                    .package_manager
                    .as_deref()
                    .is_some_and(|manager| !matches!(manager, "npm" | "pnpm" | "yarn" | "bun"))
                || context.npm_scripts.len() > 64
                || context.npm_scripts.iter().any(|script| !identifier(script))
                || (!context.npm_scripts.is_empty()
                    && context.package_manager.as_deref() != Some("npm")))
        {
            return Err(invalid("invalid repository metadata"));
        }
        if self.checks.len() > MAX_CHECKS
            || self.unverified.len() > self.requirements.criteria.len()
        {
            return Err(invalid("plan exceeds the check or coverage budget"));
        }
        let criteria: BTreeMap<_, _> = self
            .requirements
            .criteria
            .iter()
            .map(|item| (item.id.as_str(), item))
            .collect();
        let mut covered = BTreeSet::new();
        if let Some(server) = &self.server
            && (server.port == 0
                || !local_path(&server.ready_path)
                || !self
                    .context
                    .as_ref()
                    .is_some_and(|context| context.npm_scripts.contains(&server.script)))
        {
            return Err(invalid(
                "server needs a detected npm script, a nonzero port and a loopback readiness path",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut duration = 0;
        for check in &self.checks {
            if !identifier(&check.id)
                || check.id.starts_with("unverified:")
                || !ids.insert(&check.id)
                || !(1..=300).contains(&check.timeout_seconds)
                || check.criterion_ids.is_empty()
                || check.criterion_ids.len() > criteria.len()
            {
                return Err(invalid(
                    "each check needs a unique ID, a valid timeout and at least one mapped criterion",
                ));
            }
            duration += check.timeout_seconds;
            let mut mapping = BTreeSet::new();
            for id in &check.criterion_ids {
                if !mapping.insert(id)
                    || criteria
                        .get(id.as_str())
                        .is_none_or(|item| item.ambiguity.is_some())
                {
                    return Err(invalid(
                        "checks must reference known, unambiguous criteria without duplicate IDs",
                    ));
                }
                covered.insert(id.as_str());
            }
            check.action.validate(self.context.as_ref())?;
            if let Some(server) = &self.server
                && check.action.port().is_some_and(|port| port != server.port)
            {
                return Err(invalid(
                    "HTTP and browser checks must use the approved server port",
                ));
            }
        }
        if duration > MAX_TOTAL_SECONDS {
            return Err(invalid("total check time exceeds 600 seconds"));
        }
        for item in &self.unverified {
            if !criteria.contains_key(item.criterion_id.as_str())
                || !covered.insert(&item.criterion_id)
                || !text(&item.reason, 1000)
            {
                return Err(invalid(
                    "an unverified criterion needs a reason and cannot also appear in a check",
                ));
            }
        }
        if covered.len() != criteria.len() {
            return Err(invalid(
                "every criterion must be checked or explicitly marked unverified",
            ));
        }
        Ok(())
    }

    pub fn deferred_checks(&self) -> impl Iterator<Item = &str> {
        self.checks
            .iter()
            .filter(|check| self.server.is_none() && check.action.port().is_some())
            .map(|check| check.id.as_str())
    }

    pub(crate) fn check_definitions(&self) -> Vec<(String, bool)> {
        self.checks
            .iter()
            .map(|check| (check.id.clone(), self.required(&check.criterion_ids)))
            .chain(self.unverified.iter().map(|item| {
                (
                    format!("unverified:{}", item.criterion_id),
                    self.required(std::slice::from_ref(&item.criterion_id)),
                )
            }))
            .collect()
    }

    fn required(&self, ids: &[String]) -> bool {
        self.requirements
            .criteria
            .iter()
            .any(|item| item.required && ids.contains(&item.id))
    }
}

impl Action {
    pub(crate) fn port(&self) -> Option<u16> {
        match self {
            Self::NpmScript { .. } => None,
            Self::Http { port, .. } | Self::Browser { port, .. } => Some(*port),
        }
    }
    fn validate(&self, context: Option<&Context>) -> Result<(), Error> {
        match self {
            Self::NpmScript { script }
                if identifier(script)
                    && context.is_some_and(|context| context.npm_scripts.contains(script)) =>
            {
                Ok(())
            }
            Self::Http {
                port,
                path,
                expected_status,
                method,
                json_assertions,
            } if *port > 0
                && local_path(path)
                && (200..=599).contains(expected_status)
                && json_assertions.len() <= 12
                && (matches!(method, Method::Get) || json_assertions.is_empty())
                && json_assertions.iter().all(JsonAssertion::valid) =>
            {
                Ok(())
            }
            Self::Browser { port, steps }
                if *port > 0
                    && (2..=20).contains(&steps.len())
                    && matches!(steps.first(), Some(BrowserStep::Navigate { .. }))
                    && matches!(
                        steps.last(),
                        Some(BrowserStep::AssertVisible { .. } | BrowserStep::AssertAbsent { .. })
                    )
                    && steps.iter().all(BrowserStep::valid) =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "check must use a detected npm script or a bounded loopback HTTP or browser assertion",
            )),
        }
    }
}

impl JsonAssertion {
    fn valid(&self) -> bool {
        (self.pointer.is_empty() || self.pointer.starts_with('/'))
            && self.pointer.len() <= 256
            && !self.pointer.chars().any(char::is_control)
            && self
                .pointer
                .as_bytes()
                .iter()
                .enumerate()
                .all(|(index, byte)| {
                    *byte != b'~'
                        || matches!(self.pointer.as_bytes().get(index + 1), Some(b'0' | b'1'))
                })
            && serde_json::to_vec(&self.equals).is_ok_and(|bytes| bytes.len() <= 2048)
    }
}

impl BrowserStep {
    fn valid(&self) -> bool {
        match self {
            Self::Navigate { path } => local_path(path),
            Self::Fill { selector, value } => {
                text(selector, 512) && value.len() <= 1000 && !value.contains('\0')
            }
            Self::Click { selector } => text(selector, 512),
            Self::Reload | Self::Screenshot => true,
            Self::AssertVisible {
                selector,
                text: expected,
            }
            | Self::AssertAbsent {
                selector,
                text: expected,
            } => text(selector, 512) && text(expected, 1000),
        }
    }
}

fn local_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= 1024
        && path
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte) && !matches!(byte, b'\\' | b'#'))
}

fn identifier(value: &str) -> bool {
    value.len() <= 64
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.'))
}

fn text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}

pub fn digest(value: &impl Serialize) -> Result<String, Error> {
    let canonical = serde_json::to_vec(&serde_json::to_value(value)?)?;
    Ok(format!("{:x}", Sha256::digest(canonical)))
}

pub fn read_spec(path: &Path) -> Result<String, Error> {
    let bytes = read_bounded(path, SPEC_LIMIT)?;
    let spec = String::from_utf8(bytes).map_err(|_| invalid("specification must be UTF-8"))?;
    if !text(&spec, SPEC_LIMIT as usize) {
        return Err(invalid("specification must contain text"));
    }
    Ok(spec)
}

pub fn read_document<T: DeserializeOwned>(path: &Path) -> Result<T, Error> {
    Ok(serde_json::from_slice(&read_bounded(
        path,
        DOCUMENT_LIMIT,
    )?)?)
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("planner input exceeds its size limit"));
    }
    Ok(bytes)
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
