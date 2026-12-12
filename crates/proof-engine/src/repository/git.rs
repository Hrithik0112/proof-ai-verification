use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio},
};

use super::{ChangedFile, RepositoryError};

fn command(path: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(path)
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1");
    command
}

fn successful(output: Output, operation: &'static str) -> Result<Vec<u8>, RepositoryError> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(RepositoryError::Git {
            operation,
            message: String::from_utf8_lossy(&output.stderr)
                .trim_end()
                .to_owned(),
        })
    }
}

fn git_text(bytes: &[u8]) -> Result<&str, RepositoryError> {
    std::str::from_utf8(bytes).map_err(|_| RepositoryError::GitOutput("expected UTF-8"))
}

fn git_line(bytes: &[u8]) -> Result<&str, RepositoryError> {
    git_text(bytes)?
        .strip_suffix('\n')
        .ok_or(RepositoryError::GitOutput("expected one terminated line"))
}

pub(super) fn root(path: &Path) -> Result<PathBuf, RepositoryError> {
    let output = command(path)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    Ok(PathBuf::from(git_line(&successful(
        output,
        "root discovery",
    )?)?))
}

pub(super) fn head(root: &Path) -> Result<Option<String>, RepositoryError> {
    let output = command(root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Ok(Some(
        git_line(&successful(output, "HEAD discovery")?)?.to_owned(),
    ))
}

pub(super) fn changes(root: &Path) -> Result<Vec<ChangedFile>, RepositoryError> {
    let mut status = command(root);
    // Git can apply a configured clean filter when comparing files with the index.
    let drivers = command(root)
        .args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|process|required)$",
        ])
        .output()?;
    if drivers.status.code() != Some(1) {
        let keys = successful(drivers, "filter configuration discovery")?;
        for key in records(&keys) {
            let key = git_text(key)?;
            let value = if key.ends_with(".required") {
                "false"
            } else {
                ""
            };
            status.arg("-c").arg(format!("{key}={value}"));
        }
    }

    let output = status
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=dirty",
        ])
        .output()?;
    records(&successful(output, "status")?)
        .map(|record| {
            if record.get(2) != Some(&b' ') {
                return Err(RepositoryError::GitOutput("invalid status record"));
            }
            Ok(ChangedFile {
                status: git_text(&record[..2])?.to_owned(),
                path: git_text(&record[3..])?.to_owned(),
            })
        })
        .collect()
}

pub(super) fn ignored(root: &Path, path: &Path) -> Result<bool, RepositoryError> {
    let output = command(root)
        .args(["check-ignore", "--quiet", "--"])
        .arg(path)
        .output()?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => successful(output, "ignore check").map(|_| false),
    }
}

pub(super) struct TreeFile {
    pub path: PathBuf,
    pub object: String,
    pub executable: bool,
}

pub(super) fn tree(root: &Path, commit: &str) -> Result<Vec<TreeFile>, RepositoryError> {
    let output = command(root)
        .args(["ls-tree", "-r", "-z", "--full-tree", commit])
        .output()?;
    let bytes = successful(output, "tree listing")?;
    let mut files = Vec::new();
    for record in records(&bytes) {
        let record = git_text(record)?;
        let (header, path) = record
            .split_once('\t')
            .ok_or(RepositoryError::GitOutput("invalid tree record"))?;
        let mut fields = header.split(' ');
        let (Some(mode), Some(kind), Some(object), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(RepositoryError::GitOutput("invalid tree record header"));
        };
        if kind == "blob" && matches!(mode, "100644" | "100755") {
            files.push(TreeFile {
                path: PathBuf::from(path),
                object: object.to_owned(),
                executable: mode == "100755",
            });
        }
    }
    Ok(files)
}

fn records(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
}

pub(super) struct Blobs {
    process: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Blobs {
    pub fn open(root: &Path) -> Result<Self, RepositoryError> {
        let mut process = command(root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            stdin: process.stdin.take(),
            stdout: BufReader::new(process.stdout.take().expect("stdout is piped")),
            process,
        })
    }

    pub fn copy_blob(
        &mut self,
        object: &str,
        writer: &mut impl Write,
    ) -> Result<u64, RepositoryError> {
        writeln!(self.stdin.as_mut().expect("stdin is piped"), "{object}")?;
        let mut line = String::new();
        self.stdout.read_line(&mut line)?;
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [actual_object, "blob", length] = fields.as_slice() else {
            return Err(RepositoryError::GitOutput("could not read requested blob"));
        };
        if *actual_object != object {
            return Err(RepositoryError::GitOutput("unexpected blob ID"));
        }
        let length = length
            .parse()
            .map_err(|_| RepositoryError::GitOutput("invalid blob size"))?;
        let copied = io::copy(&mut (&mut self.stdout).take(length), writer)?;
        let mut separator = [0];
        self.stdout.read_exact(&mut separator)?;
        if copied != length || separator != *b"\n" {
            return Err(RepositoryError::GitOutput("incomplete blob"));
        }
        Ok(copied)
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        self.stdin.take();
        // A failed destination write can leave Git blocked on its stdout pipe.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
