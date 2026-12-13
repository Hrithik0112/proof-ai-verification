//! Disposable Docker execution of source snapshots and independent readiness probes.

mod docker;
mod verification;

use std::sync::Arc;
use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};

use proof_core::{Evidence, Verdict};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::repository::{Repository, Snapshot};
use docker::{Docker, State, prepare_directory, read_only_mount};
use verification::Controller;
pub(crate) use verification::{
    BrowserRuntime, Verification, runtime_fingerprint, valid_browser_image_id,
};

pub(crate) const INPUT_LIMIT: u64 = 128 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;
const RUN_LABEL: &str = "io.proof.sandbox.run";

#[derive(Debug, Serialize, Deserialize)]
pub struct SandboxRequest {
    pub repo: PathBuf,
    pub include: Vec<PathBuf>,
    pub command: Vec<String>,
    pub timeout: Duration,
    pub fetch_dependencies: bool,
    pub socket: Option<PathBuf>,
    pub readiness: Option<Readiness>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Readiness {
    pub port: u16,
    pub path: String,
}

#[derive(Debug, Default, Serialize)]
pub struct SandboxLog {
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct SandboxReport {
    pub verdict: Verdict,
    pub reason: Option<SandboxReason>,
    pub image: &'static str,
    pub docker_version: Option<String>,
    pub source_sha256: Option<String>,
    pub container_exit_code: Option<i32>,
    pub ready: bool,
    pub duration_ms: u64,
    pub stdout: SandboxLog,
    pub stderr: SandboxLog,
    pub cleanup_errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub verification: Vec<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier_image: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SandboxReason {
    InvalidRequest { message: String },
    DockerUnavailable { message: String },
    ImageUnavailable { message: String },
    SnapshotFailed { message: String },
    DependenciesFailed { message: String },
    ContainerError { message: String },
    CommandFailed,
    ServerExited,
    OutOfMemory,
    TimedOut,
    Cancelled,
    CleanupFailed,
    MissingEvidence,
    AssertionFailed,
}

impl SandboxReport {
    fn pending() -> Self {
        Self {
            verdict: Verdict::Blocked,
            reason: None,
            image: image(),
            docker_version: None,
            source_sha256: None,
            container_exit_code: None,
            ready: false,
            duration_ms: 0,
            stdout: SandboxLog::default(),
            stderr: SandboxLog::default(),
            cleanup_errors: Vec::new(),
            verification: Vec::new(),
            verifier_image: None,
        }
    }

    pub fn exit_code(&self) -> u8 {
        if matches!(self.reason, Some(SandboxReason::Cancelled)) {
            return 130;
        }
        match self.verdict {
            Verdict::Passed => 0,
            Verdict::Failed => 1,
            _ => 2,
        }
    }

    fn finish(&mut self, started: Instant, result: Result<(), SandboxReason>) {
        self.duration_ms = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        let reason = result
            .err()
            .or_else(|| (!self.cleanup_errors.is_empty()).then_some(SandboxReason::CleanupFailed))
            .or_else(|| {
                (self.source_sha256.is_none()
                    || (!self.ready && self.container_exit_code != Some(0)))
                .then_some(SandboxReason::MissingEvidence)
            });
        self.verdict = match reason {
            None => Verdict::Passed,
            Some(
                SandboxReason::CommandFailed
                | SandboxReason::ServerExited
                | SandboxReason::AssertionFailed,
            ) => Verdict::Failed,
            Some(
                SandboxReason::OutOfMemory
                | SandboxReason::TimedOut
                | SandboxReason::Cancelled
                | SandboxReason::MissingEvidence,
            ) => Verdict::Inconclusive,
            Some(_) => Verdict::Blocked,
        };
        self.reason = reason;
    }
}

pub fn image() -> &'static str {
    include_str!("sandbox/image.txt").trim()
}

#[derive(Serialize)]
pub struct DesktopStatus {
    pub version: Option<String>,
    pub runner_ready: bool,
    pub browser_ready: bool,
    pub error: Option<String>,
}

pub async fn desktop_status() -> DesktopStatus {
    let mut status = DesktopStatus {
        version: None,
        runner_ready: false,
        browser_ready: false,
        error: None,
    };
    let result = async {
        let stage = crate::workflow::private_stage().map_err(|error| error.to_string())?;
        let docker = Docker::discover(None, stage.path())?;
        status.version = Some(docker.validate().await?);
        status.runner_ready = docker.checked(["image", "inspect", image()]).await.is_ok();
        status.browser_ready = docker
            .checked(["image", "inspect", verification::browser_image()])
            .await
            .is_ok();
        Ok::<(), String>(())
    }
    .await;
    status.error = result.err();
    status
}

/// Loads the pinned runtime images after a desktop user requests Docker setup.
pub async fn prepare_desktop_images() -> Result<DesktopStatus, String> {
    let stage = crate::workflow::private_stage().map_err(|error| error.to_string())?;
    let docker = Docker::discover(None, stage.path())?;
    docker.validate().await?;
    docker.configure_buildx().await?;
    let build = stage.path().join("playwright");
    fs::create_dir(&build).map_err(|error| error.to_string())?;
    for (name, bytes) in [
        (
            "Dockerfile",
            include_bytes!("../../../docker/playwright/Dockerfile").as_slice(),
        ),
        (
            "package.json",
            include_bytes!("../../../docker/playwright/package.json").as_slice(),
        ),
        (
            "package-lock.json",
            include_bytes!("../../../docker/playwright/package-lock.json").as_slice(),
        ),
    ] {
        fs::write(build.join(name), bytes).map_err(|error| error.to_string())?;
    }
    let commands = [
        ["pull", image()].map(std::ffi::OsString::from).to_vec(),
        vec![
            "buildx".into(),
            "build".into(),
            "--load".into(),
            "--tag".into(),
            verification::browser_image().into(),
            build.into_os_string(),
        ],
    ];
    for args in commands {
        let output = tokio::time::timeout(Duration::from_secs(900), docker.output(args, None))
            .await
            .map_err(|_| "Docker image setup timed out".to_owned())?
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(output.error());
        }
    }
    Ok(desktop_status().await)
}

pub(crate) async fn verify_original_browser_image(id: &str) -> Result<(), String> {
    let stage = crate::workflow::private_stage().map_err(|error| error.to_string())?;
    let docker = Docker::discover(None, stage.path())?;
    BrowserRuntime::new(Some(id))
        .resolve(&docker)
        .await
        .map(|_| ())
}

pub fn runtime_digest() -> String {
    let mut digest = Sha256::new();
    for script in [
        image(),
        include_str!("sandbox/setup.sh"),
        include_str!("sandbox/fetch.sh"),
        include_str!("sandbox/npm-lock.cjs"),
        include_str!("sandbox/readiness.cjs"),
    ] {
        digest.update((script.len() as u64).to_be_bytes());
        digest.update(script);
    }
    format!("{:x}", digest.finalize())
}

pub fn capture_snapshot(
    request: &SandboxRequest,
    output: &Path,
) -> Result<Snapshot, SandboxReason> {
    validate(request)?;
    Repository::discover(&request.repo)
        .and_then(|repository| {
            repository.snapshot_with_limit(output, &request.include, INPUT_LIMIT)
        })
        .map_err(snapshot_failed)
}

pub async fn run(
    request: &SandboxRequest,
    cancellation: impl Future<Output = ()>,
) -> SandboxReport {
    run_inner(request, None, None, None, cancellation).await
}

pub async fn run_snapshot(
    request: &SandboxRequest,
    staged: Result<(&Path, &Snapshot)>,
    cancellation: impl Future<Output = ()>,
) -> SandboxReport {
    run_inner(request, Some(staged), None, None, cancellation).await
}

pub(crate) type LiveLogs = Arc<dyn Fn(SandboxLog, SandboxLog) + Send + Sync>;

pub(crate) async fn observe_snapshot(
    request: &SandboxRequest,
    staged: (&Path, &Snapshot),
    action: Option<Verification<'_>>,
    logs: Option<LiveLogs>,
    cancellation: impl Future<Output = ()>,
) -> SandboxReport {
    run_inner(request, Some(Ok(staged)), action, logs, cancellation).await
}

async fn run_inner(
    request: &SandboxRequest,
    staged: Option<Result<(&Path, &Snapshot)>>,
    verification: Option<Verification<'_>>,
    logs: Option<LiveLogs>,
    cancellation: impl Future<Output = ()>,
) -> SandboxReport {
    let started = Instant::now();
    let mut report = SandboxReport::pending();
    let mut budget = Budget {
        deadline: started + request.timeout.min(Duration::from_secs(900)),
        cancellation: Box::pin(cancellation),
    };
    let result = execute(
        request,
        staged,
        verification,
        logs,
        &mut budget,
        &mut report,
    )
    .await;
    report.finish(started, result);
    report
}

type Result<T, E = SandboxReason> = std::result::Result<T, E>;

async fn execute<F: Future<Output = ()>>(
    request: &SandboxRequest,
    staged: Option<Result<(&Path, &Snapshot)>>,
    verification: Option<Verification<'_>>,
    logs: Option<LiveLogs>,
    budget: &mut Budget<F>,
    report: &mut SandboxReport,
) -> Result<()> {
    validate(request)?;
    if let Some(Ok((_, snapshot))) = &staged {
        report.source_sha256 = Some(snapshot.source_sha256.clone());
    }
    budget.check().await?;
    let lease = tempfile::Builder::new()
        .prefix("proof-sandbox-")
        .tempdir()
        .map_err(snapshot_failed)?;
    let stage = lease.path().canonicalize().map_err(snapshot_failed)?;
    let docker = Docker::discover(request.socket.as_deref(), &stage).map_err(docker_unavailable)?;
    report.docker_version = Some(docker.validate().await.map_err(docker_unavailable)?);
    let image_config = docker
        .checked([
            "image",
            "inspect",
            "--format",
            "{{json .Config.Volumes}}",
            image(),
        ])
        .await
        .map_err(|error| SandboxReason::ImageUnavailable {
            message: format!(
                "Load the pinned image with docker pull {}: {error}",
                image()
            ),
        })?;
    if !matches!(image_config.stdout.text.trim(), "null" | "{}") {
        return Err(SandboxReason::ImageUnavailable {
            message: "The runner image declares writable Docker volumes".into(),
        });
    }
    budget.check().await?;
    let controller = if let Some(action) = verification {
        let controller = Controller::prepare(&docker, action).await?;
        report.verifier_image = Some(controller.image.clone());
        Some(controller)
    } else {
        None
    };
    let path = stage.join("snapshot");
    let captured;
    let (path, snapshot) = if let Some(staged) = staged {
        staged?
    } else {
        captured = capture_snapshot(request, &path)?;
        (&*path, &captured)
    };
    report.source_sha256 = Some(snapshot.source_sha256.clone());
    let source = prepare_source(path, snapshot)?;

    let mut session = Session {
        docker,
        name: stage
            .file_name()
            .and_then(|name| name.to_str())
            .expect("generated staging name is UTF-8")
            .into(),
        containers: Vec::new(),
        creation_uncertain: false,
        target: None,
        live_logs: logs,
    };
    let result = session
        .execute(request, budget, &source, &stage, report, controller)
        .await;
    let log_result = session.logs(report).await;
    session.cleanup(&mut report.cleanup_errors).await;
    result.and(log_result)
}

fn validate(request: &SandboxRequest) -> Result<()> {
    let error = if request
        .command
        .first()
        .is_none_or(|value| value.trim().is_empty())
        || request
            .command
            .iter()
            .any(|argument| argument.contains('\0'))
    {
        Some("Provide an executable and its arguments after --")
    } else if !(Duration::from_secs(1)..=Duration::from_secs(900)).contains(&request.timeout) {
        Some("Sandbox timeout must be between 1 and 900 seconds")
    } else if request.readiness.as_ref().is_some_and(|probe| {
        probe.port == 0
            || !probe.path.starts_with('/')
            || probe.path.starts_with("//")
            || probe.path.len() > 2048
            || !probe.path.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    }) {
        Some("Readiness requires a nonzero port and an encoded HTTP path starting with /")
    } else {
        None
    };
    error.map_or(Ok(()), |message| {
        Err(SandboxReason::InvalidRequest {
            message: message.into(),
        })
    })
}

fn prepare_source(path: &Path, snapshot: &Snapshot) -> Result<PathBuf> {
    let source = path
        .join("source")
        .canonicalize()
        .map_err(snapshot_failed)?;
    for file in &snapshot.files {
        let path = source.join(&file.path);
        for directory in path
            .ancestors()
            .skip(1)
            .take_while(|directory| directory.starts_with(&source))
        {
            prepare_directory(directory).map_err(snapshot_failed)?;
        }
    }
    Ok(source)
}

struct Budget<F> {
    deadline: Instant,
    cancellation: Pin<Box<F>>,
}

impl<F: Future<Output = ()>> Budget<F> {
    async fn wait<T>(&mut self, operation: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.cancellation.as_mut() => Err(SandboxReason::Cancelled),
            _ = tokio::time::sleep_until(self.deadline) => Err(SandboxReason::TimedOut),
            result = operation => result,
        }
    }

    async fn check(&mut self) -> Result<()> {
        self.wait(async { Ok(()) }).await
    }
}

struct Session {
    docker: Docker,
    name: String,
    containers: Vec<String>,
    creation_uncertain: bool,
    target: Option<String>,
    live_logs: Option<LiveLogs>,
}

struct LogObserver(tokio::task::JoinHandle<()>);

impl Drop for LogObserver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Session {
    async fn execute<F: Future<Output = ()>>(
        &mut self,
        request: &SandboxRequest,
        budget: &mut Budget<F>,
        source: &Path,
        stage: &Path,
        report: &mut SandboxReport,
        controller: Option<Controller<'_>>,
    ) -> Result<()> {
        budget.check().await?;
        let mut mounts = vec![read_only_mount(source, "/proof-input").map_err(container_error)?];
        if request.fetch_dependencies {
            let archive = self.fetch_dependencies(budget, source, stage).await?;
            mounts.push(
                read_only_mount(&archive, "/proof-dependencies.tar").map_err(container_error)?,
            );
        }
        budget.check().await?;
        let app = self
            .create(Container {
                role: "app",
                image: image(),
                network: "none",
                entrypoint: "/bin/sh",
                mounts: &mounts,
                archive: false,
                command: ["-ec", include_str!("sandbox/setup.sh"), "proof-setup"]
                    .into_iter()
                    .map(str::to_owned)
                    .chain(request.command.iter().cloned())
                    .collect(),
            })
            .await?;
        self.target = Some(app.clone());
        budget.check().await?;
        self.start(&app).await?;
        let _logs = self.observe_logs(&app);
        budget.check().await?;
        if let Some(readiness) = &request.readiness {
            self.ready(&app, readiness, budget, report)
                .await
                .map_err(|reason| {
                    if controller.is_some() && matches!(reason, SandboxReason::ServerExited) {
                        container_error("application exited before readiness")
                    } else {
                        reason
                    }
                })?;
            if let Some(controller) = controller {
                self.verify(&app, controller, budget, report).await?;
            }
            Ok(())
        } else {
            budget.wait(self.wait(&app)).await?;
            let state = self.docker.state(&app).await.map_err(container_error)?;
            budget.check().await?;
            terminated(state, report, SandboxReason::CommandFailed)
        }
    }

    fn observe_logs(&self, id: &str) -> Option<LogObserver> {
        let publish = self.live_logs.clone()?;
        let docker = self.docker.clone();
        let id = id.to_owned();
        Some(LogObserver(tokio::spawn(async move {
            let mut previous = None;
            loop {
                if let Ok(Ok(output)) = tokio::time::timeout(
                    Duration::from_millis(500),
                    docker.checked(["container", "logs", "--tail", "150", &id]),
                )
                .await
                {
                    let digest = Sha256::digest(
                        [
                            output.stdout.text.as_bytes(),
                            b"\0",
                            output.stderr.text.as_bytes(),
                        ]
                        .concat(),
                    );
                    if previous.as_ref() != Some(&digest) {
                        previous = Some(digest);
                        publish(output.stdout, output.stderr);
                    }
                }
                tokio::time::sleep(Duration::from_millis(700)).await;
            }
        })))
    }

    async fn create(&mut self, container: Container<'_>) -> Result<String> {
        self.creation_uncertain = true;
        let output = self
            .docker
            .checked(container.args(&self.name))
            .await
            .map_err(container_error)?;
        let id = output.stdout.text.trim();
        if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(container_error("Docker returned an invalid container ID"));
        }
        self.creation_uncertain = false;
        self.containers.push(id.to_owned());
        Ok(id.to_owned())
    }

    async fn start(&self, id: &str) -> Result<()> {
        self.docker
            .checked(["container", "start", id])
            .await
            .map_err(container_error)?;
        Ok(())
    }

    async fn wait(&self, id: &str) -> Result<()> {
        let output = self
            .docker
            .output(["container", "wait", id], None)
            .await
            .map_err(container_error)?;
        if output.status.success() && output.stdout.text.trim().parse::<i32>().is_ok() {
            Ok(())
        } else {
            Err(container_error(output.error()))
        }
    }

    async fn ready<F: Future<Output = ()>>(
        &mut self,
        app: &str,
        readiness: &Readiness,
        budget: &mut Budget<F>,
        report: &mut SandboxReport,
    ) -> Result<()> {
        let probe = self
            .create(Container {
                role: "probe",
                image: image(),
                network: &format!("container:{app}"),
                entrypoint: "/usr/local/bin/node",
                mounts: &[],
                archive: false,
                command: vec![
                    "-e".into(),
                    include_str!("sandbox/readiness.cjs").into(),
                    "--".into(),
                    readiness.port.to_string(),
                    readiness.path.clone(),
                ],
            })
            .await?;
        budget.check().await?;
        if let Err(error) = self.start(&probe).await {
            let state = self.docker.state(app).await.map_err(container_error)?;
            if state.status != "running" {
                return terminated(state, report, SandboxReason::ServerExited);
            }
            return Err(error);
        }

        budget
            .wait(async {
                tokio::select! {
                    result = self.wait(app) => result,
                    result = self.wait(&probe) => result,
                }
            })
            .await?;
        let state = self.docker.state(app).await.map_err(container_error)?;
        budget.check().await?;
        if state.status != "running" {
            return terminated(state, report, SandboxReason::ServerExited);
        }
        let probe = self.docker.state(&probe).await.map_err(container_error)?;
        budget.check().await?;
        if probe.status != "exited" || probe.exit_code != 0 || !probe.error.is_empty() {
            return Err(container_error(
                "readiness probe exited without reporting ready",
            ));
        }
        report.ready = true;
        Ok(())
    }

    async fn fetch_dependencies<F: Future<Output = ()>>(
        &mut self,
        budget: &mut Budget<F>,
        source: &Path,
        stage: &Path,
    ) -> Result<PathBuf> {
        let manifests = stage.join("npm-input");
        fs::create_dir(&manifests)
            .and_then(|()| prepare_directory(&manifests))
            .map_err(dependencies_failed)?;
        for name in ["package.json", "package-lock.json"] {
            let input = source.join(name);
            if fs::metadata(&input)
                .map_err(|error| dependencies_failed(format!("{name}: {error}")))?
                .len()
                > MANIFEST_LIMIT
            {
                return Err(dependencies_failed(format!(
                    "{name} exceeds the 8 MiB manifest limit"
                )));
            }
            let output = manifests.join(name);
            fs::copy(input, &output).map_err(dependencies_failed)?;
        }
        let mount = read_only_mount(&manifests, "/proof-input").map_err(dependencies_failed)?;
        let id = self
            .create(Container {
                role: "fetch",
                image: image(),
                network: "bridge",
                entrypoint: "/bin/sh",
                mounts: &[mount],
                archive: true,
                command: [
                    "-ec",
                    include_str!("sandbox/fetch.sh"),
                    "proof-fetch",
                    include_str!("sandbox/npm-lock.cjs"),
                ]
                .map(str::to_owned)
                .to_vec(),
            })
            .await?;
        let archive = stage.join("dependencies.tar");
        let output = budget
            .wait(async {
                self.docker
                    .output(["container", "start", "--attach", &id], Some(&archive))
                    .await
                    .map_err(dependencies_failed)
            })
            .await?;
        let state = self.docker.state(&id).await.map_err(dependencies_failed)?;
        budget.check().await?;
        if !output.status.success()
            || state.exit_code != 0
            || state.oom_killed
            || !state.error.is_empty()
        {
            return Err(dependencies_failed(output.error()));
        }
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o644))
            .map_err(dependencies_failed)?;
        Ok(archive)
    }

    async fn logs(&self, report: &mut SandboxReport) -> Result<()> {
        if let Some(id) = &self.target {
            let output = self
                .docker
                .control(["container", "logs", "--tail", "1000", id])
                .await
                .map_err(container_error)?;
            if !output.status.success() {
                return Err(container_error(output.error()));
            }
            report.stdout = output.stdout;
            report.stderr = output.stderr;
        }
        Ok(())
    }

    async fn cleanup(&self, errors: &mut Vec<String>) {
        if self.creation_uncertain {
            // A failed create response might have followed a successful daemon allocation.
            let filter = format!("label={RUN_LABEL}={}", self.name);
            match self
                .docker
                .checked([
                    "container",
                    "ls",
                    "--all",
                    "--quiet",
                    "--no-trunc",
                    "--filter",
                    &filter,
                ])
                .await
            {
                Ok(output) => {
                    for id in output
                        .stdout
                        .text
                        .lines()
                        .filter(|id| !self.containers.iter().any(|known| known == id))
                    {
                        self.remove(id, errors).await;
                    }
                }
                Err(error) => errors.push(format!(
                    "could not reconcile Docker containers for {}: {error}",
                    self.name
                )),
            }
        }
        for id in self.containers.iter().rev() {
            self.remove(id, errors).await;
        }
    }

    async fn remove(&self, id: &str, errors: &mut Vec<String>) {
        if let Err(error) = self
            .docker
            .checked(["container", "rm", "--force", "--volumes", id])
            .await
            && !error.contains("No such container")
        {
            errors.push(format!("could not remove container {id}: {error}"));
        }
    }
}

struct Container<'a> {
    role: &'a str,
    image: &'a str,
    network: &'a str,
    entrypoint: &'a str,
    mounts: &'a [String],
    archive: bool,
    command: Vec<String>,
}

impl Container<'_> {
    fn args(self, run: &str) -> Vec<String> {
        let mut args = [
            "container",
            "create",
            "--pull=never",
            "--init",
            "--user=1000:1000",
            "--ipc=private",
            "--cgroupns=private",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges=true",
            "--read-only",
            "--cpus=1",
            "--memory=1024m",
            "--memory-swap=1024m",
            "--pids-limit=128",
            "--ulimit=core=0:0",
            "--shm-size=16m",
            "--tmpfs=/tmp:rw,nosuid,nodev,noexec,size=67108864,mode=1777",
            "--tmpfs=/workspace:rw,nosuid,nodev,exec,size=536870912,mode=0700,uid=1000,gid=1000",
            "--workdir=/workspace",
            "--env=HOME=/tmp/proof-home",
            // npm rejects a single file serving as both configuration sources.
            "--env=NPM_CONFIG_USERCONFIG=/etc/proof/user.npmrc",
            "--env=NPM_CONFIG_GLOBALCONFIG=/etc/proof/global.npmrc",
            "--name",
            &format!("{run}-{}", self.role),
            "--label",
            &format!("{RUN_LABEL}={run}"),
            "--network",
            self.network,
            "--entrypoint",
            self.entrypoint,
        ]
        .map(str::to_owned)
        .to_vec();
        if self.archive {
            args.push("--log-driver=none".into());
        } else {
            args.extend(
                [
                    "--log-driver=local",
                    "--log-opt=max-size=1m",
                    "--log-opt=max-file=1",
                    "--log-opt=compress=false",
                    "--env=NPM_CONFIG_OFFLINE=true",
                ]
                .map(str::to_owned),
            );
        }
        for mount in self.mounts {
            args.extend(["--mount".into(), mount.clone()]);
        }
        args.push(self.image.into());
        args.extend(self.command);
        args
    }
}

fn terminated(state: State, report: &mut SandboxReport, failure: SandboxReason) -> Result<()> {
    report.container_exit_code = Some(state.exit_code);
    if state.oom_killed {
        Err(SandboxReason::OutOfMemory)
    } else if !state.error.is_empty() || state.status != "exited" {
        Err(container_error(format!(
            "Docker state {}: {}",
            state.status, state.error
        )))
    } else if state.exit_code != 0 || matches!(failure, SandboxReason::ServerExited) {
        Err(failure)
    } else {
        Ok(())
    }
}

fn docker_unavailable(message: String) -> SandboxReason {
    SandboxReason::DockerUnavailable { message }
}

fn snapshot_failed(error: impl std::fmt::Display) -> SandboxReason {
    SandboxReason::SnapshotFailed {
        message: error.to_string(),
    }
}

fn container_error(error: impl std::fmt::Display) -> SandboxReason {
    SandboxReason::ContainerError {
        message: error.to_string(),
    }
}

fn dependencies_failed(error: impl std::fmt::Display) -> SandboxReason {
    SandboxReason::DependenciesFailed {
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[tokio::test]
    async fn cancellation_removes_container_after_interrupting_wait() {
        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("docker");
        let events = directory.path().join("events");
        fs::write(
            &binary,
            r#"#!/bin/sh
set -eu
events="$4/events"
shift 4
printf '%s %s\n' "$1" "$2" >> "$events"
case "$2" in
    create) printf '%064d\n' 1 ;;
    start) ;;
    wait) exec /bin/sleep 30 ;;
    logs) printf 'waiting for cancellation\n' ;;
    rm) [ "$3" = '--force' ] && [ "$4" = '--volumes' ] ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();

        let source = directory.path();
        let request = SandboxRequest {
            repo: source.to_owned(),
            include: Vec::new(),
            command: vec!["node".into()],
            timeout: Duration::from_secs(5),
            fetch_dependencies: false,
            socket: None,
            readiness: None,
        };
        let started = Instant::now();
        let mut budget = Budget {
            deadline: started + request.timeout,
            cancellation: Box::pin(async {
                loop {
                    if fs::read_to_string(&events)
                        .is_ok_and(|events| events.contains("container wait\n"))
                    {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }),
        };
        let mut report = SandboxReport::pending();
        let mut session = Session {
            docker: Docker::test_client(binary, source.to_owned()),
            name: "proof-test".into(),
            containers: Vec::new(),
            creation_uncertain: false,
            target: None,
            live_logs: None,
        };

        let result = session
            .execute(&request, &mut budget, source, source, &mut report, None)
            .await;
        assert!(matches!(result, Err(SandboxReason::Cancelled)));
        session.logs(&mut report).await.unwrap();
        session.cleanup(&mut report.cleanup_errors).await;
        assert!(report.cleanup_errors.is_empty());
        assert_eq!(report.stdout.text, "waiting for cancellation\n");
        assert_eq!(
            fs::read_to_string(&events).unwrap(),
            "container create\ncontainer start\ncontainer wait\ncontainer logs\ncontainer rm\n"
        );
    }
}
