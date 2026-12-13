use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use aho_corasick::{AhoCorasick, MatchKind};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Error, Store};
use crate::{
    repository::{Snapshot, relative_path},
    sandbox::INPUT_LIMIT,
};

pub(super) const MAX_EVIDENCE: u64 = 256 * 1024;
pub(super) const MAX_MANIFEST: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct Blob {
    pub sha256: String,
    pub bytes: u64,
}

impl Blob {
    pub(super) fn relative_path(&self) -> String {
        format!("artifacts/{}", self.sha256)
    }
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn private_directory(path: &Path) -> Result<(), Error> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(Error::UnsafeDirectory(path.to_owned()));
    }
    Ok(())
}

pub(super) fn open_regular(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    Ok(file)
}

pub(super) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone)]
pub(super) struct Redactor(Option<AhoCorasick>);

impl Redactor {
    pub fn from_environment(explicit: &[String]) -> Result<Self, Error> {
        let values = env::vars_os()
            .filter_map(|(key, value)| {
                let key = key.to_str()?;
                let value = value.into_string().ok()?;
                let name = key.to_ascii_uppercase();
                let sensitive = explicit.iter().any(|explicit| explicit == key)
                    || (value.len() >= 8
                        && [
                            "TOKEN",
                            "PASSWORD",
                            "PASSPHRASE",
                            "SECRET",
                            "API_KEY",
                            "PRIVATE_KEY",
                            "ACCESS_KEY",
                            "CREDENTIALS",
                            "DATABASE_URL",
                        ]
                        .iter()
                        .any(|suffix| {
                            name == *suffix
                                || name
                                    .strip_suffix(suffix)
                                    .is_some_and(|prefix| prefix.ends_with('_'))
                        }));
                (sensitive && !value.is_empty()).then_some(value)
            })
            .collect::<BTreeSet<_>>();
        if values.is_empty() {
            return Ok(Self(None));
        }
        let matcher = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .build(values)
            .map_err(|_| Error::Redaction)?;
        Ok(Self(Some(matcher)))
    }

    pub fn contains(&self, bytes: &[u8]) -> bool {
        self.0
            .as_ref()
            .is_some_and(|matcher| matcher.is_match(bytes))
    }

    pub fn text(&self, text: &str) -> String {
        let Some(matcher) = &self.0 else {
            return text.to_owned();
        };
        let mut result = String::new();
        let mut from = 0;
        for found in matcher.find_iter(text) {
            result.push_str(&text[from..found.start()]);
            result.push_str("[REDACTED]");
            from = found.end();
        }
        result.push_str(&text[from..]);
        result
    }

    pub fn json(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(&text)),
            Value::Array(items) => {
                Value::Array(items.into_iter().map(|item| self.json(item)).collect())
            }
            Value::Object(items) => Value::Object(
                items
                    .into_iter()
                    .map(|(key, item)| (self.text(&key), self.json(item)))
                    .collect(),
            ),
            other => other,
        }
    }
}

impl Store {
    pub(super) fn put(&self, bytes: &[u8], limit: u64) -> Result<Blob, Error> {
        let blob = Blob {
            sha256: sha256(bytes),
            bytes: bytes.len() as u64,
        };
        if blob.bytes > limit {
            return Err(Error::Size(limit));
        }
        let mut temp = tempfile::NamedTempFile::new_in(self.artifact_directory())?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        let path = self.root.join(blob.relative_path());
        if let Err(error) = temp.persist_noclobber(path) {
            if error.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error.error.into());
            }
            self.get(&blob, limit)?;
        }
        Ok(blob)
    }

    pub(super) fn get(&self, blob: &Blob, limit: u64) -> Result<Vec<u8>, Error> {
        if !valid_digest(&blob.sha256) || blob.bytes > limit {
            return Err(Error::CorruptArtifact(blob.sha256.clone()));
        }
        let path = self.root.join(blob.relative_path());
        let file = open_regular(&path).map_err(|_| Error::CorruptArtifact(blob.sha256.clone()))?;
        let mut data = Vec::new();
        file.take(blob.bytes + 1)
            .read_to_end(&mut data)
            .map_err(|_| Error::CorruptArtifact(blob.sha256.clone()))?;
        if data.len() as u64 != blob.bytes || sha256(&data) != blob.sha256 {
            return Err(Error::CorruptArtifact(blob.sha256.clone()));
        }
        Ok(data)
    }

    pub fn archive_snapshot(
        &self,
        path: &Path,
        snapshot: &Snapshot,
    ) -> Result<Option<Blob>, Error> {
        let manifest = serde_json::to_value(snapshot)?;
        if self.redactor.json(manifest.clone()) != manifest {
            return Ok(None);
        }
        let mut remaining = INPUT_LIMIT;
        for entry in &snapshot.files {
            if entry.bytes > remaining {
                return Err(Error::Size(INPUT_LIMIT));
            }
            remaining -= entry.bytes;
            let name = relative_path(&entry.path)?;
            let mut data = Vec::new();
            open_regular(&path.join("source").join(name))?
                .take(entry.bytes + 1)
                .read_to_end(&mut data)?;
            if data.len() as u64 != entry.bytes || sha256(&data) != entry.sha256 {
                return Err(Error::CorruptArtifact(entry.sha256.clone()));
            }
            if self.redactor.contains(&data) {
                return Ok(None);
            }
            self.put(&data, INPUT_LIMIT)?;
        }
        Ok(Some(
            self.put(&serde_json::to_vec(&manifest)?, MAX_MANIFEST)?,
        ))
    }

    pub fn restore_snapshot(
        &self,
        manifest: &Blob,
        digest: &str,
        output: &Path,
    ) -> Result<Snapshot, Error> {
        let snapshot = self.read_snapshot(manifest, digest)?;
        let source = output.join("source");
        fs::create_dir_all(&source)?;
        self.visit_snapshot_files(&snapshot, |entry, path, data| {
            let path = source.join(path);
            fs::create_dir_all(path.parent().expect("snapshot file has a parent"))?;
            let mut file = fs::File::create_new(&path)?;
            file.write_all(data)?;
            file.set_permissions(fs::Permissions::from_mode(if entry.executable {
                0o755
            } else {
                0o644
            }))?;
            Ok(())
        })?;
        Ok(snapshot)
    }

    pub(super) fn verify_snapshot(&self, manifest: &Blob, digest: &str) -> Result<(), Error> {
        self.visit_snapshot_files(&self.read_snapshot(manifest, digest)?, |_, _, _| Ok(()))
    }

    fn read_snapshot(&self, manifest: &Blob, digest: &str) -> Result<Snapshot, Error> {
        let snapshot: Snapshot = serde_json::from_slice(&self.get(manifest, MAX_MANIFEST)?)?;
        if snapshot.schema_version != 1
            || snapshot.source_sha256 != digest
            || Snapshot::digest(snapshot.schema_version, &snapshot.files)? != digest
        {
            return Err(Error::CorruptArtifact(manifest.sha256.clone()));
        }
        Ok(snapshot)
    }

    fn visit_snapshot_files(
        &self,
        snapshot: &Snapshot,
        mut visit: impl FnMut(&crate::repository::SnapshotFile, PathBuf, &[u8]) -> io::Result<()>,
    ) -> Result<(), Error> {
        let mut remaining = INPUT_LIMIT;
        for entry in &snapshot.files {
            if entry.bytes > remaining {
                return Err(Error::Size(INPUT_LIMIT));
            }
            remaining -= entry.bytes;
            let path = relative_path(&entry.path)?;
            let blob = Blob {
                sha256: entry.sha256.clone(),
                bytes: entry.bytes,
            };
            visit(entry, path, &self.get(&blob, INPUT_LIMIT)?)?;
        }
        Ok(())
    }

    pub(super) fn artifact_directory(&self) -> PathBuf {
        self.root.join("artifacts")
    }
}
