//! npm registry routes.

use std::hash::{DefaultHasher, Hash, Hasher};

use axum::{
    body::{Body, Bytes},
    extract::{State, rejection::BytesRejection},
    http::{
        HeaderMap, HeaderName, Method, StatusCode, Uri,
        header::{
            ACCEPT, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, ETAG, HOST,
            IF_NONE_MATCH, TRANSFER_ENCODING, USER_AGENT, VARY,
        },
    },
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use tokio_util::io::ReaderStream;

use super::{ApiError, App, blocking};
use crate::{
    filter::passes_filters,
    packument::{
        Filtered, Format, TarballLinks, TarballRef, VersionRef, filter_packument, find_manifest,
        find_tarball, relink_tarballs,
    },
    upstream::UpstreamError,
};

const ABBREVIATED_TYPE: &str = "application/vnd.npm.install-v1+json";
/// Headers that describe a connection, not the response itself.
const CONNECTION_HEADERS: [HeaderName; 3] = [
    CONNECTION,
    TRANSFER_ENCODING,
    HeaderName::from_static("keep-alive"),
];

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Packument,
    /// Version number or dist-tag.
    Manifest(String),
    /// File name.
    Tarball(String),
}

pub(super) async fn package(
    State(app): State<App>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // HEAD transfers nothing, so it affects neither the statistics nor the hidden list.
    let record = match method {
        Method::GET => true,
        Method::HEAD => false,
        _ => return Err(ApiError::unknown_address()),
    };
    let (package, target) = parse_path(uri.path()).ok_or_else(ApiError::unknown_address)?;
    match target {
        Target::Packument => metadata(app, package, None, headers, record).await,
        Target::Manifest(version) => metadata(app, package, Some(version), headers, record).await,
        Target::Tarball(file) => tarball(app, package, file, record).await,
    }
}

/// Passes an audit request to the registry and its response back.
pub(super) async fn audit(
    State(app): State<App>,
    uri: Uri,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let body = body.map_err(|error| ApiError::new(error.status(), error.body_text()))?;
    let answer = app
        .upstream
        .audit(uri.path(), headers, body)
        .await
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "Реестр npm недоступен"))?;
    let (parts, body) = axum::http::Response::from(answer).into_parts();
    let mut response = (parts.status, Body::new(body)).into_response();
    *response.headers_mut() = parts.headers;
    for name in CONNECTION_HEADERS {
        response.headers_mut().remove(name);
    }
    Ok(response)
}

/// Responds with the metadata of a package or of its single `version`.
async fn metadata(
    app: App,
    package: String,
    version: Option<String>,
    headers: HeaderMap,
    record: bool,
) -> Result<Response, ApiError> {
    let raw = upstream_packument(&app, &package).await?;
    let downloads = app.downloads.get(&package).await;
    blocking(move || {
        let format = match version {
            None if accepts_abbreviated(&headers) => Format::Abbreviated,
            _ => Format::Full,
        };
        let now = (app.clock)();
        // Read after all waiting, so that the latest changes apply.
        let settings = app.db.settings()?;
        let approved = app.db.approved_versions(&package)?;
        let filtered = filter_packument(&raw, format, &approved, downloads, &settings, now)
            .map_err(|error| bad_metadata(&package, &error))?;
        if record {
            log_failure(app.db.record_metadata(&package, &filtered, now));
        }

        let body = filtered.body.ok_or_else(|| package_not_found(&package))?;
        let body = relink_tarballs(body, &package, &tarball_links(&headers))
            .map_err(|error| bad_metadata(&package, &error))?;
        let body = match version {
            None => body,
            Some(version) => find_manifest(&body, &version)?.ok_or_else(|| {
                let message = format!("Версия {package}@{version} не найдена или скрыта прокси");
                ApiError::new(StatusCode::NOT_FOUND, message)
            })?,
        };
        Ok(metadata_response(body, format, &headers))
    })
    .await
}

fn metadata_response(body: Vec<u8>, format: Format, request: &HeaderMap) -> Response {
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    let etag = format!("\"{:016x}\"", hasher.finish());
    let is_known = matches_etag(request, &etag);

    let headers = [
        (ETAG, etag.as_str()),
        (CACHE_CONTROL, "no-cache"),
        (VARY, "Accept, User-Agent"),
    ];
    if is_known {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let content_type = match format {
        Format::Full => "application/json",
        Format::Abbreviated => ABBREVIATED_TYPE,
    };
    (headers, [(CONTENT_TYPE, content_type)], body).into_response()
}

async fn tarball(
    app: App,
    package: String,
    file: String,
    record: bool,
) -> Result<Response, ApiError> {
    // Without metadata the age is unknown, so even a cached tarball is not served.
    let raw = upstream_packument(&app, &package).await?;
    let name = package.clone();
    let found = blocking(move || {
        find_tarball(&raw, &file)
            .map_err(|error| bad_metadata(&name, &error))?
            .ok_or_else(|| tarball_not_found(&name))
    })
    .await?;

    if !is_visible(&app, &package, &found, record).await? {
        let message = format!(
            "Версия {package}@{} скрыта прокси: она слишком новая или пакет редко скачивают. \
             Одобрить её можно в веб-интерфейсе прокси",
            found.version
        );
        return Err(ApiError::new(StatusCode::FORBIDDEN, message));
    }

    let content = app
        .upstream
        .tarball(&package, &found)
        .await
        .map_err(|error| match error {
            UpstreamError::NotFound => tarball_not_found(&package),
            UpstreamError::Unavailable => unavailable(&package),
        })?;
    if record {
        blocking(move || {
            let now = (app.clock)();
            log_failure(app.db.record_served(content.size, content.from_cache, now));
            Ok(())
        })
        .await?;
    }
    let headers = [
        (CONTENT_TYPE, "application/octet-stream".to_owned()),
        (CONTENT_LENGTH, content.size.to_string()),
    ];
    let body = Body::from_stream(ReaderStream::new(content.file));
    Ok((headers, body).into_response())
}

/// Decides whether the tarball of a version may be served and updates the hidden list.
async fn is_visible(
    app: &App,
    package: &str,
    tarball: &TarballRef,
    record: bool,
) -> Result<bool, ApiError> {
    let downloads = app.downloads.get(package).await;
    let app = app.clone();
    let package = package.to_owned();
    let version = VersionRef {
        version: tarball.version.clone(),
        published_at: tarball.published_at,
    };
    blocking(move || {
        let now = (app.clock)();
        let settings = app.db.settings()?;
        let mut seen = Filtered::default();
        if passes_filters(version.published_at, downloads, &settings, now) {
            seen.passing.push(version.version);
        } else if app
            .db
            .approved_versions(&package)?
            .contains(&version.version)
        {
            seen.approved.push(version);
        } else {
            if record {
                log_failure(app.db.record_blocked(&package, &version, now));
            }
            return Ok(false);
        }
        // An installation from a lock file requests only tarballs, never the metadata.
        if record {
            log_failure(app.db.record_metadata(&package, &seen, now));
        }
        Ok(true)
    })
    .await
}

async fn upstream_packument(app: &App, package: &str) -> Result<Bytes, ApiError> {
    let result = app.upstream.packument(package).await;
    result.map_err(|error| match error {
        UpstreamError::NotFound => package_not_found(package),
        UpstreamError::Unavailable => unavailable(package),
    })
}

/// The same for a missing package and for one with all versions hidden.
fn package_not_found(package: &str) -> ApiError {
    let message = format!("Пакет {package} не найден или все его версии скрыты прокси");
    ApiError::new(StatusCode::NOT_FOUND, message)
}

fn tarball_not_found(package: &str) -> ApiError {
    let message = format!("У пакета {package} нет такого тарбола");
    ApiError::new(StatusCode::NOT_FOUND, message)
}

fn unavailable(package: &str) -> ApiError {
    let message = format!("Реестр npm недоступен, а в кэше нет данных пакета {package}");
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

fn bad_metadata(package: &str, error: &anyhow::Error) -> ApiError {
    eprintln!("Не удалось обработать метаданные {package}: {error:#}");
    let message = format!("Реестр npm вернул некорректные метаданные пакета {package}");
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

/// A failure to update the statistics must not break an installation.
fn log_failure(result: rusqlite::Result<()>) {
    if let Err(error) = result {
        eprintln!("Не удалось записать статистику: {error}");
    }
}

/// Chooses tarball addresses that make the client download through the proxy. Where the client
/// allows it, the lock file does not mention the proxy and works without it.
fn tarball_links(headers: &HeaderMap) -> TarballLinks {
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let client = text(USER_AGENT).unwrap_or_default().to_ascii_lowercase();
    // npm itself replaces the public address with that of its registry.
    if client.starts_with("npm/") {
        return TarballLinks::Upstream;
    }
    // Bun writes any other address to the lock file.
    if client.starts_with("bun/") {
        return TarballLinks::Omitted;
    }
    // pnpm and Yarn 2+ leave out of the lock file an address that belongs to their registry.
    // Yarn 1 always writes the address, but otherwise it would bypass the proxy.
    match text(HOST) {
        Some(host) => TarballLinks::Proxy(format!("http://{host}")),
        None => TarballLinks::Upstream,
    }
}

fn accepts_abbreviated(headers: &HeaderMap) -> bool {
    header_items(headers, ACCEPT)
        .filter_map(|item| item.split(';').next())
        .any(|media_type| media_type.trim_end().eq_ignore_ascii_case(ABBREVIATED_TYPE))
}

fn matches_etag(headers: &HeaderMap, etag: &str) -> bool {
    header_items(headers, IF_NONE_MATCH)
        .any(|item| item == "*" || item.strip_prefix("W/").unwrap_or(item) == etag)
}

/// Items of a header that holds a comma-separated list.
fn header_items(headers: &HeaderMap, name: HeaderName) -> impl Iterator<Item = &str> {
    headers
        .get_all(name)
        .into_iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
}

/// Splits a request path into a package name and what is requested from the package.
fn parse_path(path: &str) -> Option<(String, Target)> {
    // The slash of a scoped name may be encoded; after decoding both forms are the same.
    let path = percent_decode_str(path.strip_prefix('/')?)
        .decode_utf8()
        .ok()?;
    let mut segments = path.split('/');
    let mut package = segments.next()?.to_owned();
    if package.starts_with('@') {
        package = format!("{package}/{}", segments.next()?);
    }
    if !is_package_name(&package) {
        return None;
    }
    let target = match segments.collect::<Vec<_>>()[..] {
        [] => Target::Packument,
        ["-", file] if file.ends_with(".tgz") => Target::Tarball(file.into()),
        [version] if !version.is_empty() => Target::Manifest(version.into()),
        _ => return None,
    };
    Some((package, target))
}

/// Rejects names that cannot exist in the registry: they must not get into upstream addresses.
/// Old packages may have capital letters and some punctuation in their names.
fn is_package_name(name: &str) -> bool {
    let is_valid_part = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, name)| is_valid_part(scope) && is_valid_part(name)),
        // `-` starts service addresses, and browsers ask for `favicon.ico`.
        None => {
            is_valid_part(name)
                && !name.starts_with('_')
                && !["-", "favicon.ico", "node_modules"].contains(&name)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_package_addresses() {
        let manifest = |version: &str| Target::Manifest(version.into());
        let tarball = |file: &str| Target::Tarball(file.into());
        for (path, package, target) in [
            ("/a", "a", Target::Packument),
            ("/JSONStream", "JSONStream", Target::Packument),
            ("/@s/a", "@s/a", Target::Packument),
            ("/@s%2fa", "@s/a", Target::Packument),
            ("/%40s%2Fa", "@s/a", Target::Packument),
            ("/a/latest", "a", manifest("latest")),
            ("/a/1.0.0%2Bb", "a", manifest("1.0.0+b")),
            ("/@s/a/1.0.0", "@s/a", manifest("1.0.0")),
            ("/@s%2fa/1.0.0", "@s/a", manifest("1.0.0")),
            ("/a/-/a-1.0.0.tgz", "a", tarball("a-1.0.0.tgz")),
            ("/@s/a/-/a-1.0.0.tgz", "@s/a", tarball("a-1.0.0.tgz")),
            ("/@s%2fa/-/a-1.0.0.tgz", "@s/a", tarball("a-1.0.0.tgz")),
        ] {
            assert_eq!(parse_path(path), Some((package.into(), target)), "{path}");
        }
    }

    #[test]
    fn rejects_other_addresses() {
        for path in [
            "/",
            "/-",
            "/-/ping",
            "/-/v1/search",
            "/-/package/a/dist-tags",
            "/@s",
            "/@s/",
            "/@/a",
            "/..",
            "/%2e%2e/a",
            "/@s/..",
            "/_session",
            "/favicon.ico",
            "/a,b",
            "/a%3Fb",
            "/a%252fb",
            "/%ff",
            "/a/",
            "/a/1.0.0/x",
            "/a/-/a-1.0.0.zip",
            "/a/-/x/a-1.0.0.tgz",
        ] {
            assert_eq!(parse_path(path), None, "{path}");
        }
    }
}
