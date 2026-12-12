use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufWriter, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Repository, RepositoryError, git, relative_path};

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema_version: u32,
    pub base_commit: Option<String>,
    pub source_sha256: String,
    pub worktree_paths: Vec<PathBuf>,
    pub files: Vec<SnapshotFile>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SnapshotFile {
    pub path: PathBuf,
    pub bytes: u64,
    pub executable: bool,
    pub sha256: String,
}

impl Snapshot {
    pub(crate) fn digest(
        schema_version: u32,
        files: &[SnapshotFile],
    ) -> Result<String, serde_json::Error> {
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(schema_version, files))?)
        ))
    }
}

enum Source {
    Git { object: String, executable: bool },
    Worktree(File),
}

impl Repository {
    pub fn snapshot(
        &self,
        output: &Path,
        include: &[PathBuf],
    ) -> Result<Snapshot, RepositoryError> {
        self.snapshot_with_limit(output, include, u64::MAX)
    }

    pub(crate) fn snapshot_with_limit(
        &self,
        output: &Path,
        include: &[PathBuf],
        max_bytes: u64,
    ) -> Result<Snapshot, RepositoryError> {
        let output = self.destination(output)?;
        let selections: BTreeSet<_> = include
            .iter()
            .map(|path| relative_path(path))
            .collect::<Result<_, _>>()?;
        let sources = self.sources(&selections)?;
        if sources.is_empty() {
            return Err(RepositoryError::EmptySnapshot);
        }

        let parent = output.parent().expect("validated destination has a parent");
        let staging = tempfile::Builder::new()
            .prefix(".proof-snapshot-")
            .tempdir_in(parent)?;
        let source_root = staging.path().join("source");
        fs::create_dir(&source_root)?;
        let mut blobs = git::Blobs::open(&self.root)?;
        let mut files = Vec::with_capacity(sources.len());
        let mut remaining = max_bytes;
        for (path, source) in sources {
            let file = write_source(&source_root, path, source, &mut blobs, remaining)?;
            remaining -= file.bytes;
            files.push(file);
        }

        let schema_version = 1;
        let snapshot = Snapshot {
            schema_version,
            base_commit: self.head.clone(),
            source_sha256: Snapshot::digest(schema_version, &files)
                .map_err(RepositoryError::Manifest)?,
            worktree_paths: selections.into_iter().collect(),
            files,
        };
        let mut manifest = BufWriter::new(File::create(staging.path().join("manifest.json"))?);
        serde_json::to_writer_pretty(&mut manifest, &snapshot)
            .map_err(RepositoryError::Manifest)?;
        writeln!(manifest)?;
        manifest.flush()?;
        drop(manifest);

        // Reserve the destination without replacing anything another process created.
        fs::create_dir(&output)?;
        if let Err(error) = fs::rename(staging.path(), &output) {
            let _ = fs::remove_dir(&output);
            return Err(error.into());
        }
        let _ = staging.keep();
        Ok(snapshot)
    }

    fn destination(&self, output: &Path) -> Result<PathBuf, RepositoryError> {
        let name = output
            .file_name()
            .ok_or_else(|| RepositoryError::Destination(output.to_owned()))?;
        let parent = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = parent.canonicalize()?;
        let output = parent.join(name);
        let repository = self.directory.metadata()?;
        for ancestor in parent.ancestors() {
            let metadata = ancestor.metadata()?;
            if (metadata.dev(), metadata.ino()) == (repository.dev(), repository.ino()) {
                return Err(RepositoryError::Destination(output));
            }
        }
        match fs::symlink_metadata(&output) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(output),
            Err(error) => Err(error.into()),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("snapshot destination already exists: {}", output.display()),
            )
            .into()),
        }
    }

    fn sources(
        &self,
        selections: &BTreeSet<PathBuf>,
    ) -> Result<BTreeMap<PathBuf, Source>, RepositoryError> {
        let mut sources = BTreeMap::new();
        if let Some(head) = &self.head {
            for file in git::tree(&self.root, head)? {
                let path = relative_path(&file.path)?;
                if !excluded(&path) {
                    sources.insert(
                        path,
                        Source::Git {
                            object: file.object,
                            executable: file.executable,
                        },
                    );
                }
            }
        }

        let mut files = Vec::new();
        for path in selections {
            if excluded(path) {
                return Err(RepositoryError::ExcludedPath(path.clone()));
            }
            match self.open_file(path)? {
                Some(file) => {
                    if !sources.contains_key(path) && git::ignored(&self.root, path)? {
                        return Err(RepositoryError::IgnoredPath(path.clone()));
                    }
                    files.push((path.clone(), file));
                }
                None if sources.remove(path).is_some() => {}
                None => return Err(RepositoryError::MissingSelection(path.clone())),
            }
        }

        for (path, file) in files {
            // A selected worktree file can replace a directory or one of its ancestors in HEAD.
            sources.retain(|candidate, _| {
                !candidate.starts_with(&path) && !path.starts_with(candidate)
            });
            sources.insert(path, Source::Worktree(file));
        }
        Ok(sources)
    }
}

fn excluded(path: &Path) -> bool {
    let yarn_artifact = path
        .iter()
        .zip(path.iter().skip(1))
        .any(|(directory, entry)| {
            directory.to_string_lossy().eq_ignore_ascii_case(".yarn")
                && ["cache", "unplugged", "install-state.gz", "build-state.yml"]
                    .iter()
                    .any(|artifact| entry.to_string_lossy().eq_ignore_ascii_case(artifact))
        });
    if yarn_artifact {
        return true;
    }
    path.iter().any(|part| {
        let name = part.to_string_lossy().to_ascii_lowercase();
        matches!(
            name.as_str(),
            ".git"
                | "node_modules"
                | "bower_components"
                | ".pnpm-store"
                | ".next"
                | ".turbo"
                | ".aws"
                | ".ssh"
                | ".gnupg"
                | ".docker"
                | ".npmrc"
                | ".netrc"
                | ".git-credentials"
                | "credentials.json"
                | "secrets"
                | "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "id_dsa"
        ) || name.starts_with(".env")
            || name.starts_with("secrets.")
            || [".pem", ".key", ".p12", ".pfx", ".jks"]
                .iter()
                .any(|extension| name.ends_with(extension))
    })
}

fn write_source(
    source_root: &Path,
    path: PathBuf,
    source: Source,
    blobs: &mut git::Blobs,
    remaining: u64,
) -> Result<SnapshotFile, RepositoryError> {
    let destination = source_root.join(&path);
    fs::create_dir_all(destination.parent().expect("snapshot file has a parent"))?;
    let mut writer = HashWriter {
        file: File::create_new(&destination)?,
        digest: Sha256::new(),
        remaining,
    };
    let (bytes, executable) = match source {
        Source::Git { object, executable } => (blobs.copy_blob(&object, &mut writer)?, executable),
        Source::Worktree(mut file) => {
            let executable = file.metadata()?.permissions().mode() & 0o111 != 0;
            (io::copy(&mut file, &mut writer)?, executable)
        }
    };
    let mode = if executable { 0o755 } else { 0o644 };
    writer
        .file
        .set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(SnapshotFile {
        path,
        bytes,
        executable,
        sha256: format!("{:x}", writer.digest.finalize()),
    })
}

struct HashWriter {
    file: File,
    digest: Sha256,
    remaining: u64,
}

impl Write for HashWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.len() as u64 > self.remaining {
            return Err(io::Error::other("snapshot exceeds the source size limit"));
        }
        let written = self.file.write(buffer)?;
        self.remaining -= written as u64;
        self.digest.update(&buffer[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
