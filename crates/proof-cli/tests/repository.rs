use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

use serde_json::Value;
use tempfile::TempDir;

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .current_dir(root)
        .args([
            "-c",
            "user.email=proof@example.test",
            "-c",
            "user.name=Proof",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fixture(root: &Path, name: &str, lockfile: &str) {
    fs::create_dir(root).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name);
    for file in ["package.json", lockfile] {
        fs::copy(source.join(file), root.join(file)).unwrap();
    }
    git(root, &["init", "--quiet"]);
}

fn commit(root: &Path) {
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "fixture"]);
}

fn proof(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_proof"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn json(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn snapshot(root: &Path, output: &Path, include: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_proof"));
    command
        .current_dir(root)
        .args(["snapshot", "--output"])
        .arg(output);
    for path in include {
        command.args(["--include", path]);
    }
    command.output().unwrap()
}

#[test]
fn inspects_both_frameworks_and_reports_explicit_commands() {
    let temp = TempDir::new().unwrap();
    for (name, lockfile, framework, manager) in [
        ("vite", "package-lock.json", "vite", "npm"),
        ("next", "pnpm-lock.yaml", "next_js", "pnpm"),
    ] {
        let root = temp.path().join(name);
        fixture(&root, name, lockfile);
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/main.js"), "original").unwrap();
        commit(&root);

        let clean = json(proof(&root, &["inspect"]));
        assert_eq!(clean["dirty"], false);
        assert_eq!(clean["project"]["supported"], true);
        assert_eq!(clean["project"]["frameworks"][0], framework);
        assert_eq!(clean["project"]["package_manager"], manager);
        assert_eq!(clean["project"]["commands"]["build"][0], manager);
        assert_eq!(clean["project"]["lockfiles"][0], lockfile);
        assert_eq!(
            clean["root"],
            root.canonicalize().unwrap().to_str().unwrap()
        );

        fs::write(root.join("src/main.js"), "changed").unwrap();
        let dirty = json(proof(
            &root.join("src"),
            &[
                "inspect",
                "--command",
                r#"build=["custom-build","one argument"]"#,
            ],
        ));
        assert_eq!(dirty["dirty"], true);
        assert_eq!(dirty["head"], clean["head"]);
        assert_eq!(dirty["changed_files"][0]["path"], "src/main.js");
        assert_eq!(dirty["changed_files"][0]["status"], " M");
        assert_eq!(dirty["project"]["commands"]["build"][1], "one argument");
        assert_eq!(
            dirty["project"]["command_overrides"]["build"][0],
            "custom-build"
        );
    }

    let unsupported = temp.path().join("unsupported");
    fs::create_dir(&unsupported).unwrap();
    git(&unsupported, &["init", "--quiet"]);
    let report = json(proof(&unsupported, &["inspect"]));
    assert_eq!(report["project"]["supported"], false);
    assert!(report["head"].is_null());
    assert_eq!(
        report["project"]["issues"][0],
        "No package.json at the Git root"
    );
}

#[test]
fn snapshots_head_and_selected_worktree_files_without_mutating_repo() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("repo");
    fixture(&root, "vite", "package-lock.json");
    fs::write(root.join("main.js"), "committed").unwrap();
    fs::write(root.join("obsolete.txt"), "obsolete").unwrap();
    fs::write(root.join(".env"), "FIXTURE_SECRET=not-real").unwrap();
    fs::write(root.join(".gitignore"), "private.txt\n").unwrap();
    fs::create_dir(root.join("node_modules")).unwrap();
    fs::write(root.join("node_modules/dependency.js"), "dependency").unwrap();
    fs::write(temp.path().join("outside.txt"), "external").unwrap();
    symlink(temp.path().join("outside.txt"), root.join("linked.txt")).unwrap();
    symlink(temp.path(), root.join("external")).unwrap();
    commit(&root);

    fs::write(root.join("main.js"), "first edit").unwrap();
    fs::remove_file(root.join("obsolete.txt")).unwrap();
    let new_file = root.join("tool.sh");
    fs::write(&new_file, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&new_file, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("private.txt"), "ignored").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();

    let base = temp.path().join("base");
    let base_report = json(snapshot(&root, &base, &[]));
    assert_eq!(
        fs::read_to_string(base.join("source/main.js")).unwrap(),
        "committed"
    );
    assert!(base.join("source/obsolete.txt").exists());
    assert!(!base.join("source/tool.sh").exists());
    for excluded in [
        ".env",
        "node_modules",
        "linked.txt",
        "external",
        "private.txt",
    ] {
        assert!(
            base.join("source")
                .join(excluded)
                .symlink_metadata()
                .is_err()
        );
    }

    let selected = ["main.js", "tool.sh", "obsolete.txt"];
    let first = temp.path().join("first");
    let report = json(snapshot(&root, &first, &selected));
    assert_eq!(
        fs::read_to_string(first.join("source/main.js")).unwrap(),
        "first edit"
    );
    assert!(!first.join("source/obsolete.txt").exists());
    assert_eq!(
        fs::metadata(first.join("source/tool.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    let source_manifest: Value =
        serde_json::from_slice(&fs::read(first.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(source_manifest, report);
    assert_eq!(source_manifest["base_commit"], base_report["base_commit"]);
    assert_ne!(
        source_manifest["source_sha256"],
        base_report["source_sha256"]
    );
    let repeat = json(snapshot(&root, &temp.path().join("repeat"), &selected));
    assert_eq!(repeat, report);

    fs::write(root.join("main.js"), "second edit").unwrap();
    let next = json(snapshot(&root, &temp.path().join("changed"), &selected));
    assert_ne!(next["source_sha256"], report["source_sha256"]);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(root.join("main.js")).unwrap(),
        "second edit"
    );

    let rejected = temp.path().join("rejected");
    for path in [
        "../outside.txt",
        "external/outside.txt",
        "linked.txt",
        ".env",
        "private.txt",
        "missing.txt",
    ] {
        assert_eq!(
            snapshot(&root, &rejected, &[path]).status.code(),
            Some(2),
            "{path}"
        );
        assert!(!rejected.exists());
    }
    let inside = root.join("snapshot");
    assert_eq!(snapshot(&root, &inside, &[]).status.code(), Some(2));
    assert!(!inside.exists());
    assert_eq!(snapshot(&root, &base, &[]).status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(base.join("source/main.js")).unwrap(),
        "committed"
    );
}

#[test]
fn inspection_does_not_execute_git_clean_filters() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("repo");
    fixture(&root, "vite", "package-lock.json");
    fs::write(root.join(".gitattributes"), "main.js filter=proof\n").unwrap();
    fs::write(root.join("main.js"), "base\n").unwrap();
    commit(&root);
    git(
        &root,
        &[
            "config",
            "filter.proof.clean",
            "touch unexpected-filter; cat",
        ],
    );
    fs::write(root.join("main.js"), "edit\n").unwrap();

    assert_eq!(json(proof(&root, &["inspect"]))["dirty"], true);
    assert!(!root.join("unexpected-filter").exists());
}
