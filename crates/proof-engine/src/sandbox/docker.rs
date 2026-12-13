use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use serde::Deserialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

use super::SandboxLog;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const OUTPUT_LIMIT: usize = 64 * 1024;
const ARCHIVE_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(super) struct Docker {
    binary: PathBuf,
    endpoint: String,
    config: PathBuf,
}

pub(super) struct Output {
    pub status: ExitStatus,
    pub stdout: SandboxLog,
    pub stderr: SandboxLog,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(super) struct State {
    pub status: String,
    pub exit_code: i32,
    #[serde(rename = "OOMKilled")]
    pub oom_killed: bool,
    pub error: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Capabilities {
    #[serde(rename = "OSType")]
    os_type: String,
    memory_limit: bool,
    swap_limit: bool,
    cpu_cfs_quota: bool,
    pids_limit: bool,
    security_options: Vec<String>,
    server_version: String,
}

impl Docker {
    #[cfg(test)]
    pub fn test_client(binary: PathBuf, config: PathBuf) -> Self {
        Self {
            binary,
            endpoint: "unix:///unused-test-socket".into(),
            config,
        }
    }

    pub fn discover(socket: Option<&Path>, config: &Path) -> Result<Self, String> {
        let home = env::var_os("HOME")
            .filter(|path| Path::new(path).is_absolute())
            .map(PathBuf::from);
        let mut binaries = [
            "/usr/bin/docker",
            "/usr/local/bin/docker",
            "/opt/homebrew/bin/docker",
            "/Applications/Docker.app/Contents/Resources/bin/docker",
        ]
        .map(PathBuf::from)
        .to_vec();
        if let Some(home) = &home {
            binaries.push(home.join(".docker/bin/docker"));
        }
        let binary = binaries
            .into_iter()
            .find(|path| path.is_file())
            .ok_or("Docker CLI not found in the standard installation paths")?;

        let sockets = if let Some(socket) = socket {
            vec![socket.to_owned()]
        } else {
            let mut sockets = vec![PathBuf::from("/var/run/docker.sock")];
            if let Some(home) = home {
                sockets.push(home.join(".docker/run/docker.sock"));
            }
            if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
                sockets.push(PathBuf::from(runtime).join("docker.sock"));
            }
            sockets
        };
        let socket = sockets
            .into_iter()
            .find(|path| {
                path.is_absolute()
                    && path
                        .metadata()
                        .is_ok_and(|info| info.file_type().is_socket())
            })
            .ok_or("Local Docker Unix socket not found; start Docker or select its local socket")?;
        let socket = socket.to_str().ok_or("Docker socket path must be UTF-8")?;
        Ok(Self {
            binary,
            endpoint: format!("unix://{socket}"),
            config: config.to_owned(),
        })
    }

    pub async fn validate(&self) -> Result<String, String> {
        let output = self.checked(["info", "--format", "{{json .}}"]).await?;
        let info: Capabilities = serde_json::from_str(&output.stdout.text)
            .map_err(|error| format!("could not decode Docker capabilities: {error}"))?;
        if info.os_type != "linux"
            || !info.memory_limit
            || !info.swap_limit
            || !info.cpu_cfs_quota
            || !info.pids_limit
            || !info
                .security_options
                .iter()
                .any(|option| option.starts_with("name=seccomp") && !option.contains("unconfined"))
        {
            return Err(
                "Docker needs a Linux daemon with CPU, memory, swap and PID limits and seccomp"
                    .into(),
            );
        }
        Ok(info.server_version)
    }

    pub async fn state(&self, name: &str) -> Result<State, String> {
        let output = self
            .checked(["container", "inspect", "--format", "{{json .State}}", name])
            .await?;
        serde_json::from_str(&output.stdout.text)
            .map_err(|error| format!("invalid Docker container state: {error}"))
    }

    pub async fn configure_buildx(&self) -> Result<(), String> {
        let config = serde_json::json!({
            "cliPluginsExtraDirs": [
                "/Applications/Docker.app/Contents/Resources/cli-plugins",
                "/opt/homebrew/lib/docker/cli-plugins",
            ]
        });
        fs::write(self.config.join("config.json"), config.to_string())
            .map_err(|error| error.to_string())?;
        self.checked(["buildx", "version"]).await.map_err(|error| {
            format!("Preparing browser images requires Docker Buildx. Install or repair Docker Desktop or the Buildx CLI plugin: {error}")
        })?;
        Ok(())
    }

    pub async fn checked(
        &self,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Result<Output, String> {
        let output = self.control(args).await?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(output.error())
        }
    }

    pub async fn control(
        &self,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Result<Output, String> {
        tokio::time::timeout(CONTROL_TIMEOUT, self.output(args, None))
            .await
            .map_err(|_| "Docker control command timed out".to_owned())?
            .map_err(|error| error.to_string())
    }

    pub async fn output(
        &self,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        archive: Option<&Path>,
    ) -> io::Result<Output> {
        self.output_with_limit(args, archive, OUTPUT_LIMIT).await
    }

    pub async fn output_with_limit(
        &self,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        archive: Option<&Path>,
        stdout_limit: usize,
    ) -> io::Result<Output> {
        let mut child = Command::new(&self.binary)
            .arg("--host")
            .arg(&self.endpoint)
            .arg("--config")
            .arg(&self.config)
            .args(args)
            .current_dir("/")
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let (stdout, stderr, status) = tokio::try_join!(
            capture(stdout, archive, stdout_limit),
            capture(stderr, None, OUTPUT_LIMIT),
            child.wait()
        )?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

impl Output {
    pub fn error(&self) -> String {
        let detail = self.stderr.text.trim();
        if detail.is_empty() {
            format!("Docker command exited with {}", self.status)
        } else {
            detail.to_owned()
        }
    }
}

async fn capture(
    mut reader: impl AsyncRead + Unpin,
    archive: Option<&Path>,
    limit: usize,
) -> io::Result<SandboxLog> {
    let mut file = archive.map(File::create_new).transpose()?;
    let mut written = 0;
    let mut retained = Vec::new();
    let mut truncated = false;
    let mut buffer = [0; 8192];
    loop {
        let count = reader.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        if let Some(file) = &mut file {
            written += count as u64;
            if written > ARCHIVE_LIMIT {
                return Err(io::Error::other("npm dependency archive exceeds 256 MiB"));
            }
            file.write_all(&buffer[..count])?;
        } else {
            let keep = count.min(limit - retained.len());
            retained.extend_from_slice(&buffer[..keep]);
            truncated |= keep < count;
        }
    }
    if let Some(file) = &mut file {
        file.flush()?;
    }
    Ok(SandboxLog {
        text: String::from_utf8_lossy(&retained).into_owned(),
        truncated,
    })
}

pub(super) fn read_only_mount(source: &Path, destination: &str) -> Result<String, String> {
    let source = source.to_str().ok_or("Docker staging path must be UTF-8")?;
    if source.contains([',', '"', '\n', '\r']) {
        return Err("Docker staging path contains a mount delimiter".into());
    }
    Ok(format!("type=bind,src={source},dst={destination},readonly"))
}

pub(super) fn prepare_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}
