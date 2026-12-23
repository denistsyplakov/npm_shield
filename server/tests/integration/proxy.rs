//! The registry routes of the whole server.

use axum::http::{Method, StatusCode, header};
use chrono::TimeDelta;
use futures_util::future::join_all;
use npm_shield::db::CacheKind;
use serde_json::json;

use crate::{
    fixture::{FRESH, Fixture, OLD, read},
    registry::{Failure, Hits, tarball_path},
};

const ABBREVIATED: &str = "application/vnd.npm.install-v1+json";
const UNAVAILABLE: Failure = Failure::Status(StatusCode::SERVICE_UNAVAILABLE);

#[tokio::test]
async fn serves_metadata_without_hidden_versions() {
    let f = Fixture::new().await;
    for package in ["a", "@s/a"] {
        f.publish(package);
    }
    for (path, package) in [
        ("/a", "a"),
        ("/@s/a", "@s/a"),
        ("/@s%2fa", "@s/a"),
        ("/@s%2Fa", "@s/a"),
    ] {
        let full = f.get(path).await;
        assert_eq!(full.versions(), ["1.0.0"], "{path}");
        assert_eq!(full.header(header::CONTENT_TYPE), "application/json");
        assert_eq!(full.header(header::CACHE_CONTROL), "no-cache");
        assert_eq!(full.header(header::VARY), "Accept, User-Agent");
        let body = full.json();
        assert_eq!(body["name"], package);
        assert_eq!(body["dist-tags"], json!({ "latest": "1.0.0" }));
        assert_eq!(body["time"], json!({ "1.0.0": OLD }));

        let accept = format!("{ABBREVIATED}; q=1.0, application/json; q=0.8, */*");
        let short = f.send(Method::GET, path, &[("accept", &accept)]).await;
        assert_eq!(short.versions(), ["1.0.0"], "{path}");
        assert_eq!(short.header(header::CONTENT_TYPE), ABBREVIATED);
        assert!(short.json().get("time").is_none());
        assert_ne!(short.header(header::ETAG), full.header(header::ETAG));
    }
}

#[tokio::test]
async fn sends_every_client_to_the_proxy_for_tarballs() {
    let f = Fixture::new().await;
    f.publish("@s/a");
    let public = "https://registry.npmjs.org/@s/a/-/a-1.0.0.tgz";
    let own = format!("{}/@s/a/-/a-1.0.0.tgz", f.url);
    for (client, expected) in [
        ("npm/11.21.3 node/v26.15.1 win32 x64", json!(public)),
        ("pnpm/12.30.1 npm/? node/? win32 x64", json!(own)),
        ("yarn/1.22.22 npm/? node/v26.15.1 win32 x64", json!(own)),
        // Yarn 2+
        ("got (https://github.com/sindresorhus/got)", json!(own)),
        ("Bun/1.5.0", json!(null)),
    ] {
        for accept in ["application/json", ABBREVIATED] {
            let headers = [("user-agent", client), ("accept", accept)];
            let all = f.send(Method::GET, "/@s%2fa", &headers).await.json();
            let dist = &all["versions"]["1.0.0"]["dist"];
            assert_eq!(dist["tarball"], expected, "{client}, {accept}");
            let one = f.send(Method::GET, "/@s%2fa/latest", &headers).await;
            assert_eq!(one.json()["dist"]["tarball"], expected, "{client}");
        }
    }
    assert_eq!(f.get(&own[f.url.len()..]).await.body, b"old");
}

#[tokio::test]
async fn answers_304_until_the_metadata_changes() {
    let f = Fixture::new().await;
    f.publish("a");
    let first = f.get("/a").await;
    let etag = first.header(header::ETAG);

    for known in [etag, &format!("\"x\", W/{etag}"), "*"] {
        let reply = f.send(Method::GET, "/a", &[("if-none-match", known)]).await;
        assert_eq!(reply.status, StatusCode::NOT_MODIFIED, "{known}");
        assert_eq!(reply.header(header::ETAG), etag);
        assert_eq!(reply.header(header::CACHE_CONTROL), "no-cache");
        assert_eq!(reply.header(header::VARY), "Accept, User-Agent");
        // The client would take a zero length for that of its copy.
        assert!(!reply.headers.contains_key(header::CONTENT_LENGTH));
        assert!(reply.body.is_empty());
    }

    f.approve("a", "2.0.0");
    let changed = f.send(Method::GET, "/a", &[("if-none-match", etag)]).await;
    assert_eq!(changed.versions(), ["1.0.0", "2.0.0"]);
}

#[tokio::test]
async fn serves_a_single_version_or_tag() {
    let f = Fixture::new().await;
    f.publish("a");
    f.publish("@s/a");
    for path in [
        "/a/1.0.0",
        "/a/latest",
        "/@s/a/1.0.0",
        "/@s%2fa/1.0.0",
        "/@s%2fa/latest",
    ] {
        let reply = f.get(path).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        assert_eq!(reply.json()["version"], "1.0.0");
        assert!(reply.json()["dist"]["tarball"].is_string());
    }
    for path in ["/a/2.0.0", "/a/3.0.0", "/a/beta", "/@s%2fa/2.0.0"] {
        f.get(path).await.error(StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn head_is_like_get_but_is_not_recorded() {
    let f = Fixture::new().await;
    f.publish("a");
    // For npm the metadata does not depend on the address of the proxy.
    let npm = [("user-agent", "npm/11.21.3")];
    let old = tarball_path("a", "1.0.0");
    let fresh = tarball_path("a", "2.0.0");
    for path in ["/a", "/a/latest", &old, &fresh, "/missing"] {
        let head = f.send(Method::HEAD, path, &npm).await;
        assert!(head.body.is_empty());
        assert_eq!(f.hidden(), [""; 0], "{path}");
        let stats = f.stats();
        assert_eq!((stats.served_count, stats.fetched_count), (0, 0));
        assert_eq!((stats.hidden_versions, stats.blocked_count), (0, 0));

        // A separate proxy, so that GET does not affect the checks above.
        let other = Fixture::new().await;
        other.publish("a");
        let get = other.send(Method::GET, path, &npm).await;
        assert_eq!(head.status, get.status, "{path}");
        for name in [header::CONTENT_LENGTH, header::CONTENT_TYPE] {
            assert_eq!(head.header(name.clone()), get.header(name), "{path}");
        }
        assert_eq!(
            head.headers.get(header::ETAG),
            get.headers.get(header::ETAG)
        );
    }
}

#[tokio::test]
async fn reports_missing_packages_and_upstream_failures() {
    let f = Fixture::new().await;
    f.registry.publish("fresh", "1.0.0", FRESH, b"1");
    let hidden = f.get("/fresh").await.error(StatusCode::NOT_FOUND);
    let missing = f.get("/absent").await.error(StatusCode::NOT_FOUND);
    // The proxy does not reveal that the package exists.
    assert_eq!(hidden.replace("fresh", "absent"), missing);
    assert_eq!(f.hidden(), ["fresh@1.0.0"]);
    f.get("/absent/-/absent-1.0.0.tgz")
        .await
        .error(StatusCode::NOT_FOUND);
    f.get("/fresh/-/other.tgz")
        .await
        .error(StatusCode::NOT_FOUND);

    f.registry.fail(Some(UNAVAILABLE));
    for path in ["/b", "/b/latest", "/b/-/b-1.0.0.tgz"] {
        f.get(path).await.error(StatusCode::BAD_GATEWAY);
    }
}

#[tokio::test]
async fn rejects_other_requests_without_asking_the_registry() {
    let f = Fixture::new().await;
    for path in [
        "/-/ping",
        "/-/v1/search?text=a",
        "/-/whoami",
        "/-/npm/v1/security/audits",
        "/@s",
        "/favicon.ico",
    ] {
        f.get(path).await.error(StatusCode::NOT_FOUND);
    }
    for (method, path) in [
        (Method::PUT, "/a"),
        (Method::DELETE, "/a/-/a-1.0.0.tgz"),
        (Method::PUT, "/-/user/org.couchdb.user:u"),
        (Method::POST, "/"),
        (Method::POST, "/-/npm/v1/tokens"),
    ] {
        f.send(method, path, &[]).await.error(StatusCode::NOT_FOUND);
    }
    assert_eq!(f.registry.hits(), Hits::default());

    let root = f.get("/").await;
    assert!(root.status.is_redirection());
    assert_eq!(root.header(header::LOCATION), "/-/ui/");
}

#[tokio::test]
async fn passes_audit_requests_through() {
    let f = Fixture::new().await;
    // Larger than the default body limit of the web framework.
    let body = vec![0x1f; 3_000_000];
    for path in [
        "/-/npm/v1/security/advisories/bulk",
        "/-/npm/v1/security/audits",
        "/-/npm/v1/security/audits/quick",
    ] {
        let request = f
            .client
            .post(format!("{}{path}", f.url))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_ENCODING, "gzip")
            .body(body.clone());
        let reply = read(request).await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{path}");
        assert_eq!(reply.header(header::CONTENT_TYPE), "application/json");
        assert_eq!(reply.header(header::CONTENT_ENCODING), "gzip");
        assert!(reply.body == body);
    }

    // Nothing listens on this port.
    let offline = Fixture::with_upstream(f.registry, "http://127.0.0.1:1".into()).await;
    offline
        .send(Method::POST, "/-/npm/v1/security/audits", &[])
        .await
        .error(StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn serves_tarballs_and_counts_them() {
    let f = Fixture::new().await;
    f.publish("a");
    f.publish("@s/a");
    let first = f.get_tarball("a", "1.0.0").await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.body, b"old");
    assert_eq!(
        first.header(header::CONTENT_TYPE),
        "application/octet-stream"
    );
    assert_eq!(first.header(header::CONTENT_LENGTH), "3");
    assert_eq!(f.get_tarball("a", "1.0.0").await.body, b"old");

    // Simultaneous requests share one download.
    let replies = join_all(["/@s/a", "/@s%2fa", "/@s/a"].map(async |package| {
        let path = format!("{package}/-/a-1.0.0.tgz");
        f.get(&path).await.body
    }));
    assert_eq!(replies.await, [b"old"; 3]);

    assert_eq!(f.registry.hits().tarballs, 2);
    let stats = f.stats();
    assert_eq!((stats.served_count, stats.served_bytes), (5, 15));
    assert_eq!(stats.served_from_cache, 3);
    assert_eq!((stats.fetched_count, stats.fetched_bytes), (2, 6));
    assert_eq!(stats.blocked_count, 0);
}

#[tokio::test]
async fn blocks_tarballs_of_hidden_versions_even_if_cached() {
    let f = Fixture::new().await;
    f.publish("a");
    f.change_settings(|settings| settings.min_age_days = 0);
    assert_eq!(f.get_tarball("a", "2.0.0").await.body, b"fresh");
    let key = tarball_path("a", "2.0.0");
    let cached = f.db.cache_entry(CacheKind::Tarball, &key).unwrap();
    assert!(cached.is_some());
    assert_eq!(f.hidden(), [""; 0]);

    f.change_settings(|settings| settings.min_age_days = 14);
    let message = f
        .get_tarball("a", "2.0.0")
        .await
        .error(StatusCode::FORBIDDEN);
    assert!(message.contains("a@2.0.0"));
    assert_eq!(f.hidden(), ["a@2.0.0"]);
    let stats = f.stats();
    assert_eq!((stats.blocked_count, stats.served_count), (1, 1));
    // Only versions removed from metadata count as hidden.
    assert_eq!(stats.hidden_versions, 0);

    f.approve("a", "2.0.0");
    assert_eq!(f.get_tarball("a", "2.0.0").await.body, b"fresh");
    f.revoke("a", "2.0.0");
    f.get_tarball("a", "2.0.0")
        .await
        .error(StatusCode::FORBIDDEN);
    assert_eq!(f.stats().blocked_count, 2);
}

#[tokio::test]
async fn does_not_serve_a_cached_tarball_without_metadata() {
    let f = Fixture::new().await;
    f.publish("a");
    assert_eq!(f.get_tarball("a", "1.0.0").await.status, StatusCode::OK);
    f.registry.fail(Some(UNAVAILABLE));

    // Outdated metadata is enough.
    f.advance(TimeDelta::hours(1));
    assert_eq!(f.get_tarball("a", "1.0.0").await.status, StatusCode::OK);

    f.db.delete_cache_entry(CacheKind::Packument, "a").unwrap();
    f.get_tarball("a", "1.0.0")
        .await
        .error(StatusCode::BAD_GATEWAY);
    let stats = f.stats();
    assert_eq!((stats.served_count, stats.blocked_count), (2, 0));
}

#[tokio::test]
async fn keeps_the_list_of_hidden_versions() {
    let f = Fixture::new().await;
    f.publish("a");
    f.publish("b");
    f.get("/a").await;
    f.get("/b/latest").await;
    assert_eq!(f.stats().hidden_versions, 2);

    f.approve("a", "2.0.0");
    assert_eq!(f.get("/a").await.versions(), ["1.0.0", "2.0.0"]);
    assert_eq!(f.get("/b").await.versions(), ["1.0.0"]);
    f.revoke("a", "2.0.0");
    assert_eq!(f.get("/a").await.versions(), ["1.0.0"]);
    f.approve("a", "2.0.0");

    // An approved version stays in the list while it is requested, even if only its tarball is.
    f.advance(TimeDelta::days(4));
    f.get_tarball("a", "2.0.0").await;
    f.advance(TimeDelta::days(4));
    assert_eq!(f.hidden(), ["a@2.0.0+"]);
    f.get("/a").await;
    f.advance(TimeDelta::days(4));
    assert_eq!(f.hidden(), ["a@2.0.0+"]);

    // The version becomes old enough: published on the 19th, now it is April 3.
    f.advance(TimeDelta::days(2));
    assert_eq!(f.hidden(), ["a@2.0.0+"]);
    f.get("/a").await;
    assert_eq!(f.hidden(), [""; 0]);
    f.revoke("a", "2.0.0");
    assert_eq!(f.get("/a").await.versions(), ["1.0.0", "2.0.0"]);
}

#[tokio::test]
async fn applies_the_downloads_filter_without_a_restart() {
    let f = Fixture::new().await;
    f.publish("rare");
    f.publish("popular");
    f.publish("unknown");
    f.downloads.set("rare", 99);
    f.downloads.set("popular", 100);
    assert_eq!(f.get("/rare").await.versions(), ["1.0.0"]);
    assert!(f.downloads.calls().is_empty());

    f.change_settings(|settings| settings.downloads_filter_enabled = true);
    assert_eq!(f.get("/popular").await.versions(), ["1.0.0"]);
    f.get("/rare").await.error(StatusCode::NOT_FOUND);
    f.get_tarball("rare", "1.0.0")
        .await
        .error(StatusCode::FORBIDDEN);
    f.approve("rare", "1.0.0");
    assert_eq!(f.get("/rare").await.versions(), ["1.0.0"]);
    assert_eq!(f.get_tarball("rare", "1.0.0").await.body, b"old");

    f.downloads.fail(Some(UNAVAILABLE));
    f.get("/unknown").await.error(StatusCode::NOT_FOUND);
    f.approve("unknown", "1.0.0");
    assert_eq!(f.get("/unknown").await.versions(), ["1.0.0"]);

    f.revoke("rare", "1.0.0");
    f.get("/rare").await.error(StatusCode::NOT_FOUND);
    f.change_settings(|settings| settings.min_downloads = 99);
    assert_eq!(f.get("/rare").await.versions(), ["1.0.0"]);
}
