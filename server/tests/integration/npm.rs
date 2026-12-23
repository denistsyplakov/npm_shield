//! Installations with the real npm client. Node.js must be installed.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::fixture::{FRESH, Fixture, OLD};

/// Nothing listens here: a request that bypasses the proxy fails instead of reaching the internet.
const DEAD_END: &str = "http://127.0.0.1:1";

/// An npm client with its own cache.
struct Npm {
    dir: TempDir,
    registry: String,
}

/// A directory with a `package.json`.
struct Project(PathBuf);

impl Npm {
    fn new(f: &Fixture) -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            registry: f.url.clone(),
        }
    }

    /// Runs npm with the arguments in the project.
    async fn run(&self, project: &Project, args: &[&str]) -> Output {
        // Rust does not look for batch files by itself.
        let mut command = Command::new(if cfg!(windows) { "npm.cmd" } else { "npm" });
        // The settings of whoever runs the tests must not matter.
        for (name, _) in env::vars_os() {
            let lower = name.to_string_lossy().to_lowercase();
            if lower.starts_with("npm_") || lower.ends_with("_proxy") {
                command.env_remove(name);
            }
        }
        command
            .args(args)
            .current_dir(&project.0)
            .env("npm_config_registry", &self.registry)
            .env("npm_config_cache", self.dir.path().join("cache"))
            .env("npm_config_userconfig", self.dir.path().join("user"))
            .env("npm_config_globalconfig", self.dir.path().join("global"))
            .env("npm_config_audit", "false")
            .env("npm_config_fund", "false")
            .env("npm_config_update_notifier", "false")
            .env("npm_config_fetch_retries", "0")
            .env("HTTP_PROXY", DEAD_END)
            .env("HTTPS_PROXY", DEAD_END)
            .env("NO_PROXY", "127.0.0.1");
        // The servers run on the thread of the test, so it must stay free.
        tokio::task::spawn_blocking(move || command.output())
            .await
            .unwrap()
            .expect("npm must be installed")
    }

    async fn succeed(&self, project: &Project, args: &[&str]) {
        let output = self.run(project, args).await;
        assert!(output.status.success(), "{}", stderr(&output));
    }

    /// Checks that npm fails and returns its error message.
    async fn fail(&self, project: &Project, args: &[&str]) -> String {
        let output = self.run(project, args).await;
        assert!(!output.status.success());
        stderr(&output)
    }
}

impl Project {
    /// Creates a project in the directory of the client.
    fn new(npm: &Npm, name: &str, dependencies: Value) -> Self {
        let dir = npm.dir.path().join(name);
        fs::create_dir(&dir).unwrap();
        let manifest = json!({ "name": name, "version": "1.0.0", "dependencies": dependencies });
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        Self(dir)
    }

    /// The version that is really in `node_modules`.
    fn installed(&self, package: &str) -> String {
        let manifest = read_json(
            &self
                .0
                .join("node_modules")
                .join(package)
                .join("package.json"),
        );
        assert_eq!(manifest["name"], package);
        manifest["version"].as_str().unwrap().to_owned()
    }

    fn lock_file(&self) -> Value {
        read_json(&self.0.join("package-lock.json"))
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[tokio::test]
async fn installs_visible_versions_without_signing_in() {
    let f = Fixture::new().await;
    let publish = |package, version, at, dependencies| {
        f.registry
            .publish_installable(package, version, at, dependencies);
    };
    publish("plain", "1.0.0", OLD, &[]);
    publish("plain", "1.1.0", OLD, &[]);
    publish("@s/dep", "1.0.0", OLD, &[]);
    publish("@s/dep", "1.1.0", FRESH, &[]);
    publish("app", "1.0.0", OLD, &[("@s/dep", "^1.0.0")]);
    publish("app", "2.0.0", FRESH, &[]);

    let npm = Npm::new(&f);
    let project = Project::new(&npm, "project", json!({}));
    npm.succeed(&project, &["install", "plain", "app"]).await;
    assert_eq!(project.installed("plain"), "1.1.0");
    // `latest` is hidden, so it points to the older version.
    assert_eq!(project.installed("app"), "1.0.0");
    // The range also matches the hidden 1.1.0.
    assert_eq!(project.installed("@s/dep"), "1.0.0");
    assert_eq!(f.registry.hits().tarballs, 3);

    // The lock file also works without the proxy.
    let lock = project.lock_file();
    assert_eq!(
        lock["packages"]["node_modules/@s/dep"]["resolved"],
        "https://registry.npmjs.org/@s/dep/-/dep-1.0.0.tgz"
    );
}

#[tokio::test]
async fn reports_no_matching_version_if_the_range_has_only_hidden_ones() {
    let f = Fixture::new().await;
    f.registry.publish_installable("dep", "1.0.0", OLD, &[]);
    f.registry.publish_installable("dep", "2.0.0", FRESH, &[]);
    f.registry
        .publish_installable("app", "1.0.0", OLD, &[("dep", "^2.0.0")]);

    let npm = Npm::new(&f);
    let project = Project::new(&npm, "project", json!({}));
    let message = npm.fail(&project, &["install", "app"]).await;
    assert!(message.contains("ETARGET"), "{message}");
    assert!(
        message.contains("No matching version found for dep@^2.0.0"),
        "{message}"
    );
    assert_eq!(f.hidden(), ["dep@2.0.0"]);
}

#[tokio::test]
async fn blocks_a_hidden_tarball_from_a_lock_file() {
    let f = Fixture::new().await;
    f.registry.publish_installable("a", "1.0.0", OLD, &[]);
    f.registry.publish_installable("a", "2.0.0", FRESH, &[]);

    // The lock file is created while the version is visible.
    f.change_settings(|settings| settings.min_age_days = 0);
    let author = Npm::new(&f);
    let project = Project::new(&author, "project", json!({ "a": "^2.0.0" }));
    author.succeed(&project, &["install"]).await;
    assert_eq!(project.installed("a"), "2.0.0");
    f.change_settings(|settings| settings.min_age_days = 14);

    // Another client does not have the tarball in its cache.
    let npm = Npm::new(&f);
    let message = npm.fail(&project, &["ci"]).await;
    assert!(message.contains("E403"), "{message}");
    assert!(
        message.contains("Версия a@2.0.0 скрыта прокси"),
        "{message}"
    );
    assert_eq!(f.hidden(), ["a@2.0.0"]);
    assert_eq!(f.stats().blocked_count, 1);

    f.approve("a", "2.0.0");
    npm.succeed(&project, &["ci"]).await;
    assert_eq!(project.installed("a"), "2.0.0");
}

#[tokio::test]
async fn approvals_and_revocations_apply_with_a_warm_client_cache() {
    let f = Fixture::new().await;
    f.registry.publish_installable("a", "1.0.0", OLD, &[]);
    f.registry
        .publish_installable("a", "2.0.0", FRESH, &[("dep", "^2.0.0")]);
    f.registry.publish_installable("a", "3.0.0", FRESH, &[]);
    f.registry.publish_installable("dep", "1.0.0", OLD, &[]);
    f.registry.publish_installable("dep", "2.0.0", FRESH, &[]);

    // One client, so all the installations after the first have cached metadata.
    let npm = Npm::new(&f);
    let install = ["install", "a"];
    let before = Project::new(&npm, "before", json!({}));
    npm.succeed(&before, &install).await;
    assert_eq!(before.installed("a"), "1.0.0");

    // The approval of a version does not cover its dependencies.
    f.approve("a", "2.0.0");
    let approved = Project::new(&npm, "approved", json!({}));
    let message = npm.fail(&approved, &install).await;
    assert!(
        message.contains("No matching version found for dep@^2.0.0"),
        "{message}"
    );
    f.approve("dep", "2.0.0");
    npm.succeed(&approved, &install).await;
    // 3.0.0 is still hidden.
    assert_eq!(approved.installed("a"), "2.0.0");
    assert_eq!(approved.installed("dep"), "2.0.0");

    f.revoke("a", "2.0.0");
    let revoked = Project::new(&npm, "revoked", json!({}));
    npm.succeed(&revoked, &install).await;
    assert_eq!(revoked.installed("a"), "1.0.0");
}
