use chrono::TimeDelta;
use serde_json::{Value, json};

use super::*;

const OLD: i64 = 30;
const FRESH: i64 = 1;

fn now() -> DateTime<Utc> {
    "2026-03-20T12:00:00Z".parse().unwrap()
}

fn days_ago(days: i64) -> DateTime<Utc> {
    now() - TimeDelta::days(days)
}

fn settings() -> Settings {
    Settings {
        min_age_days: 14,
        cache_limit_gb: 200,
        downloads_filter_enabled: false,
        min_downloads: 100,
    }
}

/// Upstream metadata of package `pkg` with the given versions and their ages in days.
fn packument(versions: &[(&str, i64)], tags: Value) -> Value {
    let mut packument = json!({
        "_id": "pkg",
        "name": "pkg",
        "dist-tags": tags,
        "versions": {},
        "time": { "created": days_ago(900).to_rfc3339(), "modified": days_ago(0).to_rfc3339() },
        "readme": "# pkg",
        "license": "MIT",
    });
    for (version, age) in versions {
        packument["versions"][version] = json!({
            "name": "pkg",
            "version": version,
            "dist": { "tarball": format!("https://registry.npmjs.org/pkg/-/pkg-{version}.tgz") },
        });
        packument["time"][version] = json!(days_ago(*age).to_rfc3339());
    }
    packument
}

#[test]
fn changes_tarball_addresses() {
    let mut source = packument(
        &[("1.0.0", OLD), ("1.1.0", OLD)],
        json!({ "latest": "1.1.0" }),
    );
    source["versions"]["1.0.0"]["dist"]["integrity"] = json!("sha512-x");
    let body = serde_json::to_vec(&source).unwrap();
    let relink = |body: &[u8], package: &str, links| -> Value {
        let body = relink_tarballs(body.to_vec(), package, &links).unwrap();
        serde_json::from_slice(&body).unwrap()
    };
    let proxy = || TarballLinks::Proxy("http://localhost:4873".into());

    assert_eq!(relink(&body, "pkg", TarballLinks::Upstream), source);

    let mut expected = source.clone();
    for version in ["1.0.0", "1.1.0"] {
        expected["versions"][version]["dist"]["tarball"] =
            json!(format!("http://localhost:4873/pkg/-/pkg-{version}.tgz"));
    }
    assert_eq!(relink(&body, "pkg", proxy()), expected);
    let scoped = relink(&body, "@s/pkg", proxy());
    assert_eq!(
        scoped["versions"]["1.0.0"]["dist"]["tarball"],
        "http://localhost:4873/@s/pkg/-/pkg-1.0.0.tgz"
    );

    let omitted = relink(&body, "pkg", TarballLinks::Omitted);
    assert_eq!(
        omitted["versions"]["1.0.0"]["dist"],
        json!({ "integrity": "sha512-x" })
    );

    // Unusual manifests are passed as they are.
    source["versions"] = json!({ "1.0.0": {}, "1.1.0": { "dist": { "tarball": 1 } } });
    let body = serde_json::to_vec(&source).unwrap();
    assert_eq!(relink(&body, "pkg", proxy()), source);
}

fn filter_with(
    packument: &Value,
    format: Format,
    approved: &[&str],
    downloads: Downloads,
    settings: &Settings,
) -> Filtered {
    let raw = serde_json::to_vec(packument).unwrap();
    let approved = approved.iter().map(|v| v.to_string()).collect();
    filter_packument(&raw, format, &approved, downloads, settings, now()).unwrap()
}

fn filter(packument: &Value, approved: &[&str]) -> Filtered {
    filter_with(
        packument,
        Format::Full,
        approved,
        Downloads::NotChecked,
        &settings(),
    )
}

fn body(filtered: &Filtered) -> Value {
    serde_json::from_slice(filtered.body.as_ref().expect("some versions are visible")).unwrap()
}

fn keys(object: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = object
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    keys
}

fn names(versions: &[VersionRef]) -> Vec<&str> {
    versions.iter().map(|v| v.version.as_str()).collect()
}

/// `latest` after filtering metadata where it points to `latest` upstream.
fn new_latest(packument: &Value) -> Value {
    body(&filter(packument, &[]))["dist-tags"]["latest"].clone()
}

#[test]
fn hidden_versions_are_not_mentioned() {
    let mut source = packument(
        &[("1.0.0", OLD), ("1.1.0", OLD), ("2.0.0", FRESH)],
        json!({ "latest": "2.0.0", "next": "2.0.0", "old": "1.0.0" }),
    );
    source["readme"] = json!("Now with 2.0.0");
    source["versions"]["1.0.0"]["readme"] = json!("See 2.0.0");
    source["versions"]["1.0.0"]["main"] = json!("index.js");

    let filtered = filter(&source, &[]);
    let body = body(&filtered);
    assert!(!body.to_string().contains("2.0.0"));
    assert_eq!(keys(&body["versions"]), ["1.0.0", "1.1.0"]);
    assert_eq!(
        keys(&body["time"]),
        ["1.0.0", "1.1.0", "created", "modified"]
    );
    assert_eq!(
        body["dist-tags"],
        json!({ "latest": "1.1.0", "old": "1.0.0" })
    );
    assert!(body.get("readme").is_none());
    assert!(body["versions"]["1.0.0"].get("readme").is_none());

    // Everything else stays as it was.
    assert_eq!(body["license"], "MIT");
    assert_eq!(body["versions"]["1.0.0"]["main"], "index.js");
    assert_eq!(body["versions"]["1.1.0"], source["versions"]["1.1.0"]);

    assert_eq!(filtered.passing, ["1.0.0", "1.1.0"]);
    assert_eq!(filtered.approved, []);
    assert_eq!(
        filtered.hidden,
        [VersionRef {
            version: "2.0.0".into(),
            published_at: Some(days_ago(FRESH)),
        }]
    );
}

#[test]
fn time_keeps_only_existing_versions() {
    let mut source = packument(&[("1.0.0", OLD)], json!({ "latest": "1.0.0" }));
    source["time"]["0.9.0"] = json!(days_ago(OLD).to_rfc3339());
    source["time"]["unpublished"] = json!({ "versions": ["0.9.0"] });

    let body = body(&filter(&source, &[]));
    assert_eq!(keys(&body["time"]), ["1.0.0", "created", "modified"]);
}

#[test]
fn version_without_a_readable_date_is_hidden() {
    let mut source = packument(
        &[("1.0.0", OLD), ("1.0.1", OLD), ("1.0.2", OLD)],
        json!({ "latest": "1.0.0" }),
    );
    source["time"].as_object_mut().unwrap().remove("1.0.1");
    source["time"]["1.0.2"] = json!("yesterday");

    let filtered = filter(&source, &[]);
    assert_eq!(names(&filtered.hidden), ["1.0.1", "1.0.2"]);
    assert!(filtered.hidden.iter().all(|v| v.published_at.is_none()));
}

#[test]
fn approval_shows_only_that_version() {
    let source = packument(
        &[("1.0.0", OLD), ("2.0.0", FRESH), ("2.0.1", FRESH)],
        json!({ "latest": "2.0.0" }),
    );

    // Approving a version that passes anyway changes nothing.
    let filtered = filter(&source, &["1.0.0", "2.0.0"]);
    assert_eq!(filtered.passing, ["1.0.0"]);
    assert_eq!(names(&filtered.approved), ["2.0.0"]);
    assert_eq!(names(&filtered.hidden), ["2.0.1"]);

    let body = body(&filtered);
    assert_eq!(keys(&body["versions"]), ["1.0.0", "2.0.0"]);
    assert_eq!(body["dist-tags"]["latest"], "2.0.0");
}

#[test]
fn downloads_filter_hides_all_but_approved_versions() {
    let source = packument(
        &[("1.0.0", OLD), ("1.1.0", OLD)],
        json!({ "latest": "1.1.0" }),
    );
    let settings = Settings {
        downloads_filter_enabled: true,
        ..settings()
    };
    let filter =
        |approved, downloads| filter_with(&source, Format::Full, approved, downloads, &settings);

    assert_eq!(
        filter(&[], Downloads::Known(100)).passing,
        ["1.0.0", "1.1.0"]
    );
    for downloads in [Downloads::Known(99), Downloads::Unavailable] {
        assert!(filter(&[], downloads).body.is_none());
        let filtered = filter(&["1.0.0"], downloads);
        assert_eq!(keys(&body(&filtered)["versions"]), ["1.0.0"]);
        assert_eq!(names(&filtered.hidden), ["1.1.0"]);
    }
}

#[test]
fn no_body_when_nothing_is_visible() {
    let filtered = filter(
        &packument(&[("1.0.0", FRESH)], json!({ "latest": "1.0.0" })),
        &[],
    );
    assert!(filtered.body.is_none());
    assert_eq!(names(&filtered.hidden), ["1.0.0"]);

    // A package fully removed from npm has no `versions` at all.
    let filtered = filter(&json!({ "name": "pkg", "time": {} }), &[]);
    assert!(filtered.body.is_none());
    assert!(filtered.hidden.is_empty());
}

#[test]
fn latest_moves_to_the_highest_stable_version_below() {
    let mut source = packument(
        &[
            ("1.9.0", OLD),
            ("1.10.0", OLD),
            ("1.11.0", OLD),
            ("1.12.0-rc.1", OLD),
            ("2.0.0", FRESH),
            ("3.0.0", OLD),
        ],
        json!({ "latest": "2.0.0" }),
    );
    source["versions"]["1.10.0"]["deprecated"] = json!("");
    source["versions"]["1.11.0"]["deprecated"] = json!("broken");
    assert_eq!(new_latest(&source), "1.10.0");
}

#[test]
fn latest_falls_back_to_the_highest_visible_version() {
    let tags = json!({ "latest": "2.0.0" });

    let above = [("2.0.0", FRESH), ("3.0.0", OLD), ("3.1.0-beta.1", OLD)];
    assert_eq!(new_latest(&packument(&above, tags.clone())), "3.1.0-beta.1");

    let mut deprecated = packument(&[("1.0.0", OLD), ("1.1.0", OLD), ("2.0.0", FRESH)], tags);
    deprecated["versions"]["1.0.0"]["deprecated"] = json!("old");
    deprecated["versions"]["1.1.0"]["deprecated"] = json!("old");
    assert_eq!(new_latest(&deprecated), "1.1.0");
}

#[test]
fn visible_latest_is_kept() {
    let source = packument(
        &[("1.0.0", OLD), ("2.0.0", OLD), ("3.0.0", FRESH)],
        json!({ "latest": "1.0.0" }),
    );
    assert_eq!(new_latest(&source), "1.0.0");
}

#[test]
fn abbreviated_format_has_the_same_fields_as_npm() {
    let mut source = packument(
        &[("1.0.0", OLD), ("2.0.0", FRESH)],
        json!({ "latest": "2.0.0" }),
    );
    let kept = json!({
        "name": "pkg",
        "version": "1.0.0",
        "deprecated": "use another package",
        "dependencies": { "a": "^1.0.0" },
        "optionalDependencies": { "b": "1" },
        "devDependencies": { "c": "1" },
        "bundleDependencies": ["a"],
        "peerDependencies": { "d": "1" },
        "peerDependenciesMeta": { "d": { "optional": true } },
        "bin": { "pkg": "cli.js" },
        "directories": { "lib": "lib" },
        "dist": { "tarball": "https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz", "shasum": "0" },
        "engines": { "node": ">=20" },
        "_hasShrinkwrap": true,
        "cpu": ["x64"],
        "os": ["linux"],
        "funding": "https://example.com",
    });
    let mut full = kept.clone();
    full["scripts"] = json!({ "postinstall": "node install.js" });
    full["description"] = json!("text");
    full["license"] = json!("MIT");
    full["readme"] = json!("text");
    source["versions"]["1.0.0"] = full;

    let filtered = filter_with(
        &source,
        Format::Abbreviated,
        &[],
        Downloads::NotChecked,
        &settings(),
    );
    let mut manifest = kept;
    manifest["hasInstallScript"] = json!(true);
    assert_eq!(
        body(&filtered),
        json!({
            "name": "pkg",
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": manifest },
            "modified": source["time"]["modified"],
        })
    );
}

#[test]
fn abbreviated_format_omits_empty_values() {
    let mut source = packument(&[("1.0.0", OLD)], json!({ "latest": "1.0.0" }));
    let short = source["versions"]["1.0.0"].clone();
    let manifest = &mut source["versions"]["1.0.0"];
    manifest["directories"] = json!({});
    manifest["dependencies"] = json!({});
    manifest["deprecated"] = json!(false);
    manifest["_hasShrinkwrap"] = json!(false);

    let filtered = filter_with(
        &source,
        Format::Abbreviated,
        &[],
        Downloads::NotChecked,
        &settings(),
    );
    assert_eq!(body(&filtered)["versions"]["1.0.0"], short);
}

#[test]
fn install_script_is_detected_by_script_name() {
    let has_install_script = |scripts: Value| {
        let mut source = packument(&[("1.0.0", OLD)], json!({ "latest": "1.0.0" }));
        source["versions"]["1.0.0"]["scripts"] = scripts;
        let filtered = filter_with(
            &source,
            Format::Abbreviated,
            &[],
            Downloads::NotChecked,
            &settings(),
        );
        body(&filtered)["versions"]["1.0.0"]
            .get("hasInstallScript")
            .cloned()
    };
    for name in ["preinstall", "install", "postinstall"] {
        assert_eq!(has_install_script(json!({ name: "x" })), Some(json!(true)));
    }
    assert_eq!(has_install_script(json!({ "test": "x" })), None);
    assert_eq!(has_install_script(json!({ "install": "" })), None);
    assert_eq!(has_install_script(json!("x")), None);
}

#[test]
fn finds_the_version_of_a_tarball() {
    let mut source = packument(&[("1.0.0", OLD), ("2.0.0", FRESH)], json!({}));
    source["versions"]["0.1.0"] = json!({ "name": "pkg", "version": "0.1.0" });
    source["versions"]["1.0.0"]["dist"]["tarball"] =
        json!("http://mirror.example:8080/@scope/pkg/-/custom.tgz?a=/b#c");
    let raw = serde_json::to_vec(&source).unwrap();
    let find = |file_name| find_tarball(&raw, file_name).unwrap();

    assert_eq!(
        find("pkg-2.0.0.tgz"),
        Some(TarballRef {
            version: "2.0.0".into(),
            published_at: Some(days_ago(FRESH)),
            path: "/pkg/-/pkg-2.0.0.tgz".into(),
        })
    );
    // The metadata decides, not the file name.
    let custom = find("custom.tgz").unwrap();
    assert_eq!(custom.version, "1.0.0");
    assert_eq!(custom.path, "/@scope/pkg/-/custom.tgz");
    assert_eq!(find("pkg-1.0.0.tgz"), None);
    assert_eq!(find("pkg-0.1.0.tgz"), None);
}

#[test]
fn malformed_metadata_is_an_error() {
    for raw in ["", "[]", r#"{"versions": 1}"#] {
        let raw = raw.as_bytes();
        let filtered = filter_packument(
            raw,
            Format::Full,
            &HashSet::new(),
            Downloads::NotChecked,
            &settings(),
            now(),
        );
        assert!(filtered.is_err());
        assert!(find_tarball(raw, "pkg-1.0.0.tgz").is_err());
    }
}
