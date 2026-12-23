//! A fake npm registry.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{
        Method, StatusCode,
        header::{CONTENT_ENCODING, CONTENT_TYPE, ETAG, IF_NONE_MATCH},
    },
    response::{IntoResponse, Response},
};
use futures_util::stream;
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Every request gets this status.
    Status(StatusCode),
    /// The connection breaks in the middle of the body.
    BrokenBody,
    /// A web page with the status 200, like that of a captive portal.
    HtmlPage,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Status(status) => status.into_response(),
            Self::BrokenBody => {
                let parts = [Ok("{\"name\":"), Err("broken connection")];
                Body::from_stream(stream::iter(parts)).into_response()
            }
            Self::HtmlPage => "<html></html>".into_response(),
        }
    }
}

/// Requests received so far, failed ones included.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hits {
    pub packuments: usize,
    /// How many of the metadata requests were answered with 304.
    pub not_modified: usize,
    pub tarballs: usize,
}

#[derive(Default)]
struct Registry {
    packages: HashMap<String, Vec<Version>>,
    failure: Option<Failure>,
    hits: Hits,
}

struct Version {
    version: String,
    published_at: String,
    dependencies: Value,
    tarball: Vec<u8>,
}

pub struct FakeRegistry {
    pub url: String,
    state: Arc<Mutex<Registry>>,
}

impl FakeRegistry {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(Registry::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(handle).with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, state }
    }

    pub fn publish(&self, package: &str, version: &str, published_at: &str, tarball: &[u8]) {
        self.add(
            package,
            Version {
                version: version.into(),
                published_at: published_at.into(),
                dependencies: json!({}),
                tarball: tarball.into(),
            },
        );
    }

    /// Publishes a version with a real tarball, which npm can install.
    pub fn publish_installable(
        &self,
        package: &str,
        version: &str,
        published_at: &str,
        dependencies: &[(&str, &str)],
    ) {
        let dependencies: Value = dependencies
            .iter()
            .map(|(name, range)| ((*name).to_owned(), json!(range)))
            .collect::<serde_json::Map<_, _>>()
            .into();
        let manifest = json!({ "name": package, "version": version, "dependencies": dependencies });
        self.add(
            package,
            Version {
                version: version.into(),
                published_at: published_at.into(),
                tarball: package_tarball(&manifest.to_string()),
                dependencies,
            },
        );
    }

    fn add(&self, package: &str, version: Version) {
        let mut state = self.state();
        state
            .packages
            .entry(package.into())
            .or_default()
            .push(version);
    }

    pub fn unpublish(&self, package: &str) {
        self.state().packages.remove(package);
    }

    /// `None` makes the registry work again.
    pub fn fail(&self, failure: Option<Failure>) {
        self.state().failure = failure;
    }

    pub fn hits(&self) -> Hits {
        self.state().hits
    }

    fn state(&self) -> MutexGuard<'_, Registry> {
        self.state.lock().unwrap()
    }
}

/// A package that consists of `package.json` only. npm also accepts archives without compression.
fn package_tarball(manifest: &str) -> Vec<u8> {
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest.len() as u64);
    header.set_mode(0o644);
    let mut archive = tar::Builder::new(Vec::new());
    archive
        .append_data(&mut header, "package/package.json", manifest.as_bytes())
        .unwrap();
    archive.into_inner().unwrap()
}

/// The path of a tarball in the registry.
pub fn tarball_path(package: &str, version: &str) -> String {
    let name = package.rsplit('/').next().unwrap();
    format!("/{package}/-/{name}-{version}.tgz")
}

async fn handle(State(state): State<Arc<Mutex<Registry>>>, request: Request) -> Response {
    if request.method() == Method::POST {
        return echo(request).await;
    }
    let mut registry = state.lock().unwrap();
    let path = request.uri().path();
    let is_tarball = path.contains("/-/");
    if is_tarball {
        registry.hits.tarballs += 1;
    } else {
        registry.hits.packuments += 1;
    }
    if let Some(failure) = registry.failure {
        return failure.into_response();
    }
    if is_tarball {
        return tarball(&registry, path);
    }

    // Like the real registry, it expects the slash of a scoped name to be encoded.
    let package = path[1..].replace("%2F", "/");
    let Some(versions) = registry.packages.get(&package) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = format!("\"{package}-{}\"", versions.len());
    let known = request.headers().get(IF_NONE_MATCH);
    if known.is_some_and(|known| known == etag.as_str()) {
        registry.hits.not_modified += 1;
        return StatusCode::NOT_MODIFIED.into_response();
    }
    ([(ETAG, etag)], packument(&package, versions)).into_response()
}

fn packument(package: &str, versions: &[Version]) -> String {
    let mut time = serde_json::Map::new();
    let mut manifests = serde_json::Map::new();
    for version in versions {
        let number = &version.version;
        time.insert(number.clone(), json!(version.published_at));
        let tarball = tarball_path(package, number);
        manifests.insert(
            number.clone(),
            json!({
                "name": package,
                "version": number,
                "dependencies": version.dependencies,
                // The real address, wherever the registry is actually running.
                "dist": { "tarball": format!("https://registry.npmjs.org{tarball}") },
            }),
        );
    }
    let latest = versions.last().map(|version| &version.version);
    json!({
        "name": package,
        "dist-tags": { "latest": latest },
        "versions": manifests,
        "time": time,
    })
    .to_string()
}

fn tarball(registry: &Registry, path: &str) -> Response {
    let found = registry.packages.iter().find_map(|(package, versions)| {
        versions
            .iter()
            .find(|version| tarball_path(package, &version.version) == path)
    });
    match found {
        Some(version) => version.tarball.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Audit: returns the body with its headers and an unusual status.
async fn echo(request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let mut response = (StatusCode::ACCEPTED, body).into_response();
    for name in [CONTENT_TYPE, CONTENT_ENCODING] {
        if let Some(value) = parts.headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}
