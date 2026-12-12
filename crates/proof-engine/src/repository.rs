//! Read-only Git and JavaScript project inspection, and source snapshot creation.

mod git;
mod snapshot;

use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
};

use rustix::fs::{Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use snapshot::{Snapshot, SnapshotFile};

#[derive(Debug, Error)]
pub enum RepositoryError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("Git {operation} failed: {message}")]
    Git {
        operation: &'static str,
        message: String,
    },
    #[error("invalid Git output: {0}")]
    GitOutput(&'static str),
    #[error("invalid package.json: {0}")]
    Package(#[from] serde_json::Error),
    #[error("invalid source path {0:?}: expected a relative UTF-8 file path inside the repository")]
    InvalidPath(PathBuf),
    #[error("source path {0:?} is excluded from snapshots")]
    ExcludedPath(PathBuf),
    #[error("selected untracked path {0:?} is ignored by Git")]
    IgnoredPath(PathBuf),
    #[error("could not encode source manifest: {0}")]
    Manifest(serde_json::Error),
    #[error("selected file {0:?} does not exist and is not a tracked deletion")]
    MissingSelection(PathBuf),
    #[error("snapshot destination must be outside the repository: {0}")]
    Destination(PathBuf),
    #[error("snapshot contains no eligible source files")]
    EmptySnapshot,
}

#[derive(Debug)]
pub struct Repository {
    root: PathBuf,
    directory: fs::File,
    head: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Inspection<'a> {
    pub root: &'a Path,
    pub head: Option<&'a str>,
    pub dirty: bool,
    pub changed_files: Vec<ChangedFile>,
    pub project: Project,
}

#[derive(Debug, Serialize)]
pub struct ChangedFile {
    pub path: String,
    pub status: String,
}

#[derive(Debug, Serialize)]
pub struct Project {
    pub frameworks: Vec<Framework>,
    pub package_manager: Option<PackageManager>,
    pub lockfiles: Vec<&'static str>,
    pub scripts: BTreeMap<String, String>,
    pub commands: BTreeMap<String, Vec<String>>,
    pub command_overrides: BTreeMap<String, Vec<String>>,
    pub supported: bool,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Framework {
    NextJs,
    Vite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl fmt::Display for PackageManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Yarn => "yarn",
            Self::Bun => "bun",
        })
    }
}

const LOCKFILES: &[(&str, PackageManager)] = &[
    ("package-lock.json", PackageManager::Npm),
    ("npm-shrinkwrap.json", PackageManager::Npm),
    ("pnpm-lock.yaml", PackageManager::Pnpm),
    ("yarn.lock", PackageManager::Yarn),
    ("bun.lock", PackageManager::Bun),
    ("bun.lockb", PackageManager::Bun),
];

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Package {
    package_manager: Option<String>,
    scripts: BTreeMap<String, String>,
    dependencies: BTreeMap<String, String>,
    dev_dependencies: BTreeMap<String, String>,
}

impl Repository {
    pub fn discover(path: &Path) -> Result<Self, RepositoryError> {
        let root = git::root(path)?.canonicalize()?;
        let directory = fs::File::open(&root)?;
        let head = git::head(&root)?;
        Ok(Self {
            root,
            directory,
            head,
        })
    }

    pub fn inspect(
        &self,
        command_overrides: BTreeMap<String, Vec<String>>,
    ) -> Result<Inspection<'_>, RepositoryError> {
        let changed_files = git::changes(&self.root)?;
        let project = self.project(command_overrides)?;
        Ok(Inspection {
            root: &self.root,
            head: self.head.as_deref(),
            dirty: !changed_files.is_empty(),
            changed_files,
            project,
        })
    }

    pub(crate) fn project(
        &self,
        command_overrides: BTreeMap<String, Vec<String>>,
    ) -> Result<Project, RepositoryError> {
        let file = self.open_file(Path::new("package.json"))?;
        let (has_package, package) = match file {
            Some(file) => (true, serde_json::from_reader(file)?),
            None => (false, Package::default()),
        };

        let mut lockfiles = Vec::new();
        let mut lockfile_managers = Vec::new();
        for &(file, manager) in LOCKFILES {
            if self.open_file(Path::new(file))?.is_some() {
                lockfiles.push(file);
                if !lockfile_managers.contains(&manager) {
                    lockfile_managers.push(manager);
                }
            }
        }

        let mut frameworks = Vec::new();
        for (framework, dependency, config) in [
            (Framework::NextJs, "next", "next.config"),
            (Framework::Vite, "vite", "vite.config"),
        ] {
            if package.dependencies.contains_key(dependency)
                || package.dev_dependencies.contains_key(dependency)
                || self.has_framework_config(config)?
            {
                frameworks.push(framework);
            }
        }

        let mut issues = Vec::new();
        if !has_package {
            issues.push("No package.json at the Git root".to_owned());
        }
        if frameworks.is_empty() {
            issues.push("No Vite or Next.js project detected at the Git root".to_owned());
        }
        let package_manager = if has_package {
            detect_manager(
                package.package_manager.as_deref(),
                &lockfile_managers,
                &mut issues,
            )
        } else {
            None
        };
        let mut commands = BTreeMap::new();
        if let Some(manager) = package_manager {
            for script in package.scripts.keys() {
                commands.insert(
                    script.clone(),
                    vec![manager.to_string(), "run".into(), script.clone()],
                );
            }
        }
        commands.extend(command_overrides.clone());

        Ok(Project {
            frameworks,
            package_manager,
            lockfiles,
            scripts: package.scripts,
            commands,
            command_overrides,
            supported: issues.is_empty(),
            issues,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    fn has_framework_config(&self, stem: &str) -> Result<bool, RepositoryError> {
        for extension in ["js", "cjs", "mjs", "ts", "cts", "mts"] {
            if self
                .open_file(Path::new(&format!("{stem}.{extension}")))?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn open_file(&self, path: &Path) -> Result<Option<fs::File>, RepositoryError> {
        // Traverse with directory descriptors so a symlink at any depth cannot redirect a read.
        let mut components = path.components().peekable();
        let mut directory = self.directory.try_clone()?;
        while let Some(Component::Normal(component)) = components.next() {
            let is_file = components.peek().is_none();
            let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            if !is_file {
                flags |= OFlags::DIRECTORY;
            }
            let descriptor = match openat(&directory, component, flags, Mode::empty()) {
                Ok(descriptor) => descriptor,
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(error) => {
                    return Err(io::Error::new(
                        io::Error::from(error).kind(),
                        format!("cannot open source path {path:?}: {error}"),
                    )
                    .into());
                }
            };
            directory = fs::File::from(descriptor);
            if is_file && directory.metadata()?.is_file() {
                return Ok(Some(directory));
            }
        }
        Err(RepositoryError::InvalidPath(path.to_owned()))
    }
}

fn detect_manager(
    declared: Option<&str>,
    lockfiles: &[PackageManager],
    issues: &mut Vec<String>,
) -> Option<PackageManager> {
    if let Some(declared) = declared {
        return match declared.split('@').next() {
            Some("npm") => Some(PackageManager::Npm),
            Some("pnpm") => Some(PackageManager::Pnpm),
            Some("yarn") => Some(PackageManager::Yarn),
            Some("bun") => Some(PackageManager::Bun),
            _ => {
                issues.push(format!("Unsupported packageManager value {declared:?}"));
                None
            }
        };
    }
    match lockfiles {
        [] => Some(PackageManager::Npm),
        [manager] => Some(*manager),
        _ => {
            issues.push(
                "Multiple package managers detected; set packageManager in package.json".into(),
            );
            None
        }
    }
}

pub(crate) fn relative_path(path: &Path) -> Result<PathBuf, RepositoryError> {
    if path.as_os_str().is_empty()
        || path.to_str().is_none()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(RepositoryError::InvalidPath(path.to_owned()));
    }
    Ok(path.components().collect())
}
