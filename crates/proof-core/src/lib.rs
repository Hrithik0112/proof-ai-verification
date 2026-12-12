//! Shared verification data types for command-line callers and the engine.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub id: String,
    pub required: bool,
    pub timeout_seconds: u64,
    pub action: CheckAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CheckAction {
    Process {
        executable: String,
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationPlan {
    pub checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub check_id: String,
    pub verdict: Verdict,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<CheckReason>,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CheckReason {
    NonZeroExit,
    TimedOut,
    Cancelled,
    NotRun,
    Signaled { signal: i32 },
    ProcessError { message: String },
    Unverified { message: String },
    AssertionFailed { message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Failed,
    Inconclusive,
    Blocked,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    RunStarted,
    CheckStarted { check_id: String },
    CheckFinished { result: CheckResult },
    RunFinished { verdict: Verdict },
    RunCancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Evidence {
    Stdout {
        text: String,
        truncated: bool,
    },
    Stderr {
        text: String,
        truncated: bool,
    },
    ExitStatus {
        code: Option<i32>,
    },
    Observations {
        verifier: VerifierKind,
        observations: Vec<Assertion>,
    },
    BrowserArtifact {
        kind: BrowserArtifact,
        base64: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assertion {
    pub label: String,
    pub expected: serde_json::Value,
    pub actual: serde_json::Value,
    pub matched: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifierKind {
    Http,
    Browser,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserArtifact {
    Screenshot,
    Trace,
}

impl BrowserArtifact {
    pub fn limit(self) -> u64 {
        match self {
            Self::Screenshot => 512 * 1024,
            Self::Trace => 2 * 1024 * 1024,
        }
    }

    pub fn valid_bytes(self, bytes: &[u8]) -> bool {
        let signature: &[u8] = match self {
            Self::Screenshot => b"\x89PNG\r\n\x1a\n",
            Self::Trace => b"PK\x03\x04",
        };
        bytes.len() as u64 <= self.limit() && bytes.starts_with(signature)
    }
}
