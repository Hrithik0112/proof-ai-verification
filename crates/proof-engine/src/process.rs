use std::{future::Future, io, os::unix::process::ExitStatusExt, pin::Pin};
use std::{
    process::{ExitStatus, Stdio},
    time::Instant,
};

use proof_core::{CheckReason, CheckResult, Evidence, Verdict};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

use crate::{Verifier, plan::PreparedCheck};

const OUTPUT_LIMIT: usize = 64 * 1024;

pub(crate) struct ProcessVerifier;

impl Verifier for ProcessVerifier {
    async fn verify(
        &self,
        check: &PreparedCheck,
        cancellation: Pin<&mut dyn Future<Output = ()>>,
    ) -> CheckResult {
        let started = Instant::now();
        let mut stdout = Capture::default();
        let mut stderr = Capture::default();
        let outcome = run_process(check, cancellation, &mut stdout, &mut stderr).await;

        let mut evidence = vec![
            Evidence::Stdout {
                text: stdout.text(),
                truncated: stdout.truncated,
            },
            Evidence::Stderr {
                text: stderr.text(),
                truncated: stderr.truncated,
            },
        ];

        let (verdict, reason) = match outcome {
            Ok((status, interruption)) => {
                let code = status.code();
                evidence.push(Evidence::ExitStatus { code });
                match interruption {
                    Some(reason) => (Verdict::Inconclusive, Some(reason)),
                    None => match code {
                        Some(0) => (Verdict::Passed, None),
                        Some(_) => (Verdict::Failed, Some(CheckReason::NonZeroExit)),
                        None => (
                            Verdict::Inconclusive,
                            status
                                .signal()
                                .map(|signal| CheckReason::Signaled { signal }),
                        ),
                    },
                }
            }
            Err(error) => (
                Verdict::Blocked,
                Some(CheckReason::ProcessError {
                    message: error.to_string(),
                }),
            ),
        };

        CheckResult {
            check_id: check.id.clone(),
            verdict,
            duration_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
            reason,
            evidence,
        }
    }
}

async fn run_process(
    check: &PreparedCheck,
    cancellation: Pin<&mut dyn Future<Output = ()>>,
    stdout: &mut Capture,
    stderr: &mut Capture,
) -> io::Result<(ExitStatus, Option<CheckReason>)> {
    let mut child = Command::new("/bin/sh")
        .arg("-s")
        .current_dir("/")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group_id = child.id().expect("newly spawned child has a PID") as libc::pid_t;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");

    let execution = async {
        let send_script = async move { stdin.write_all(check.script).await };
        tokio::try_join!(
            send_script,
            stdout.read(&mut stdout_pipe),
            stderr.read(&mut stderr_pipe),
        )?;
        // Keep the leader unreaped while its descendants can still hold the pipes open.
        child.wait().await
    };

    let interruption = tokio::select! {
        biased;
        _ = cancellation => CheckReason::Cancelled,
        _ = tokio::time::sleep(check.timeout) => CheckReason::TimedOut,
        result = execution => match result {
            Ok(status) => return Ok((status, None)),
            Err(error) => {
                kill_group_and_wait(&mut child, group_id).await?;
                return Err(error);
            }
        },
    };

    let status = kill_group_and_wait(&mut child, group_id).await?;
    tokio::try_join!(stdout.read(&mut stdout_pipe), stderr.read(&mut stderr_pipe))?;
    Ok((status, Some(interruption)))
}

async fn kill_group_and_wait(child: &mut Child, group_id: libc::pid_t) -> io::Result<ExitStatus> {
    // The child is the leader of a new process group. A negative PID targets that group.
    if unsafe { libc::kill(-group_id, libc::SIGKILL) } == -1 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    child.wait().await
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    async fn read(&mut self, reader: &mut (impl AsyncRead + Unpin)) -> io::Result<()> {
        let mut buffer = [0; 8192];
        loop {
            let count = reader.read(&mut buffer).await?;
            if count == 0 {
                return Ok(());
            }
            let retained = count.min(OUTPUT_LIMIT - self.bytes.len());
            self.bytes.extend_from_slice(&buffer[..retained]);
            self.truncated |= retained < count;
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capture_drains_output_past_its_limit() {
        let mut output = vec![b'a'; OUTPUT_LIMIT];
        output.extend_from_slice(b"discarded");
        let mut reader = output.as_slice();
        let mut capture = Capture::default();

        capture.read(&mut reader).await.unwrap();

        assert!(reader.is_empty());
        assert!(capture.truncated);
        assert_eq!(capture.bytes, output[..OUTPUT_LIMIT]);
    }
}
