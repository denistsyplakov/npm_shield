//! API of the web UI.

use std::{collections::HashMap, ops::RangeInclusive};

use axum::{
    Json, Router,
    body::{Bytes, HttpBody},
    extract::{FromRequest, Query, Request, State},
    http::{HeaderMap, StatusCode, Uri, header::CONTENT_TYPE},
    middleware::{Next, from_fn, from_fn_with_state},
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    ApiError, App,
    auth::{self, require_session},
    blocking,
};
use crate::{
    db::{ApproveOutcome, AuditAction, AuditFilter, HiddenVersion, Period, Settings},
    filter::passes_filters,
};

const DEFAULT_LIMIT: u32 = 50;
const MIN_AGE_DAYS: RangeInclusive<u64> = 0..=3650;
const CACHE_LIMIT_GB: RangeInclusive<u64> = 1..=100_000;
const MIN_DOWNLOADS: RangeInclusive<u64> = 1..=1_000_000_000;

pub(super) fn router(app: App) -> Router<App> {
    // The session is checked before the content type: without it every request gets 401.
    let protected = Router::new()
        .route("/session", get(session).delete(sign_out))
        .route("/hidden-versions", get(hidden_versions))
        .route("/approvals", get(approvals).post(approve).delete(revoke))
        .route("/settings", get(settings).put(save_settings))
        .route("/stats", get(stats))
        .route("/audit-log", get(audit_log))
        .route_layer(from_fn(require_json))
        .route_layer(from_fn_with_state(app, require_session));
    let public = Router::new()
        .route("/session", post(sign_in))
        .route_layer(from_fn(require_json));
    protected.merge(public)
}

/// Rejects bodies that a page of another site or port can send without asking the browser:
/// `SameSite` cookies do not protect from pages on other ports of the same host.
async fn require_json(request: Request, next: Next) -> Result<Response, ApiError> {
    let has_body = !request.body().is_end_stream();
    if !request.method().is_safe() && has_body && !is_json(request.headers()) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Тело запроса должно иметь тип application/json",
        ));
    }
    Ok(next.run(request).await)
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok()?.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
}

/// A JSON request body; `axum::Json` reports errors in another format and with other statuses.
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let body = Bytes::from_request(request, state)
            .await
            .map_err(|error| ApiError::new(error.status(), error.body_text()))?;
        serde_json::from_slice(&body)
            .map(Self)
            .map_err(|error| bad_request(format!("Некорректное тело запроса: {error}")))
    }
}

fn query<T: DeserializeOwned>(uri: &Uri) -> Result<T, ApiError> {
    Query::try_from_uri(uri)
        .map(|Query(query)| query)
        .map_err(|error| bad_request(format!("Некорректные параметры: {}", error.body_text())))
}

fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, message)
}

fn check_limit(limit: Option<u32>) -> Result<u32, ApiError> {
    match limit.unwrap_or(DEFAULT_LIMIT) {
        0 => Err(bad_request("limit: должно быть больше нуля")),
        limit => Ok(limit),
    }
}

// --- session ---

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

async fn sign_in(
    State(app): State<App>,
    Body(credentials): Body<Credentials>,
) -> Result<Response, ApiError> {
    auth::sign_in(&app, &credentials.username, &credentials.password)
}

async fn session(State(app): State<App>) -> Json<Value> {
    Json(json!({ "username": app.auth.username }))
}

async fn sign_out(State(app): State<App>, headers: HeaderMap) -> Response {
    auth::sign_out(&app, &headers)
}

// --- hidden versions and approvals ---

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    offset: usize,
    limit: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HiddenPage {
    packages: Vec<HiddenPackage>,
    has_more: bool,
}

#[derive(Serialize)]
struct HiddenPackage {
    package: String,
    versions: Vec<HiddenItem>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HiddenItem {
    version: String,
    published_at: Option<DateTime<Utc>>,
    status: &'static str,
}

async fn hidden_versions(State(app): State<App>, uri: Uri) -> Result<Json<HiddenPage>, ApiError> {
    let page: Page = query(&uri)?;
    let limit = check_limit(page.limit)? as usize;
    blocking(move || {
        let list = listed_versions(&app)?;
        let mut packages = list
            .chunk_by(|a, b| a.package == b.package)
            .skip(page.offset);
        let packages_on_page = packages.by_ref().take(limit).map(hidden_package).collect();
        Ok(Json(HiddenPage {
            packages: packages_on_page,
            has_more: packages.next().is_some(),
        }))
    })
    .await
}

/// `versions` belong to one package.
fn hidden_package(versions: &[HiddenVersion]) -> HiddenPackage {
    HiddenPackage {
        package: versions[0].package.clone(),
        versions: versions
            .iter()
            .map(|item| HiddenItem {
                version: item.version.clone(),
                published_at: item.published_at,
                status: if item.approved { "approved" } else { "hidden" },
            })
            .collect(),
    }
}

/// The list of hidden versions without those that have come to pass the filters since the last
/// request. Uses only stored download counts, so it does not wait for the downloads API.
fn listed_versions(app: &App) -> Result<Vec<HiddenVersion>, ApiError> {
    let now = (app.clock)();
    let settings = app.db.settings()?;
    let mut list = app.db.hidden_versions(now)?;
    let mut downloads = HashMap::new();
    list.retain(|item| {
        let downloads = *downloads
            .entry(item.package.clone())
            .or_insert_with(|| app.downloads.stored(&item.package));
        !passes_filters(item.published_at, downloads, &settings, now)
    });
    Ok(list)
}

async fn approvals(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    blocking(move || Ok(Json(json!({ "approvals": app.db.approvals()? })))).await
}

#[derive(Deserialize)]
struct VersionId {
    package: String,
    version: String,
}

async fn approve(
    State(app): State<App>,
    Body(VersionId { package, version }): Body<VersionId>,
) -> Result<StatusCode, ApiError> {
    blocking(move || {
        let is_target = |item: &HiddenVersion| item.package == package && item.version == version;
        let outcome = if app.db.approved_versions(&package)?.contains(&version) {
            ApproveOutcome::AlreadyApproved
        } else if listed_versions(&app)?.iter().any(is_target) {
            let now = (app.clock)();
            app.db
                .approve(&package, &version, &app.auth.username, now)?
        } else {
            ApproveOutcome::NotHidden
        };
        match outcome {
            ApproveOutcome::Approved => Ok(StatusCode::CREATED),
            ApproveOutcome::NotHidden => Err(ApiError::new(
                StatusCode::NOT_FOUND,
                format!("Версии {package}@{version} нет в списке скрытых"),
            )),
            ApproveOutcome::AlreadyApproved => Err(ApiError::new(
                StatusCode::CONFLICT,
                format!("Версия {package}@{version} уже одобрена"),
            )),
        }
    })
    .await
}

async fn revoke(State(app): State<App>, uri: Uri) -> Result<StatusCode, ApiError> {
    let VersionId { package, version } = query(&uri)?;
    blocking(move || {
        let now = (app.clock)();
        if app.db.revoke(&package, &version, &app.auth.username, now)? {
            return Ok(StatusCode::NO_CONTENT);
        }
        let message = format!("У версии {package}@{version} нет одобрения");
        Err(ApiError::new(StatusCode::NOT_FOUND, message))
    })
    .await
}

// --- settings ---

async fn settings(State(app): State<App>) -> Result<Json<Settings>, ApiError> {
    blocking(move || Ok(Json(app.db.settings()?))).await
}

async fn save_settings(
    State(app): State<App>,
    Body(settings): Body<Settings>,
) -> Result<Json<Settings>, ApiError> {
    for (name, value, allowed) in [
        ("minAgeDays", settings.min_age_days.into(), MIN_AGE_DAYS),
        (
            "cacheLimitGb",
            settings.cache_limit_gb.into(),
            CACHE_LIMIT_GB,
        ),
        ("minDownloads", settings.min_downloads, MIN_DOWNLOADS),
    ] {
        if !allowed.contains(&value) {
            return Err(bad_request(format!(
                "{name}: допустимы целые числа от {} до {}",
                allowed.start(),
                allowed.end()
            )));
        }
    }
    let cache = app.cache.clone();
    let saved = blocking(move || {
        app.db.save_settings(&settings)?;
        Ok(Json(app.db.settings()?))
    })
    .await?;
    // Deleting many files takes long, so the answer does not wait for it.
    tokio::spawn(async move { cache.enforce_limit().await });
    Ok(saved)
}

// --- statistics and audit log ---

#[derive(Deserialize)]
struct StatsQuery {
    period: Period,
}

async fn stats(State(app): State<App>, uri: Uri) -> Result<Json<Value>, ApiError> {
    let StatsQuery { period } = query(&uri)?;
    blocking(move || {
        let stats = app.db.stats(period, (app.clock)())?;
        let limit = app.db.settings()?.cache_limit_bytes();
        Ok(Json(json!({
            "served": { "count": stats.served_count, "bytes": stats.served_bytes },
            "servedFromCache": { "count": stats.served_from_cache },
            "fetched": { "count": stats.fetched_count, "bytes": stats.fetched_bytes },
            "hidden": { "versions": stats.hidden_versions, "packages": stats.hidden_packages },
            "blocked": { "count": stats.blocked_count },
            "cache": { "usedBytes": stats.cache_used_bytes, "limitBytes": limit },
            "series": stats.series,
            "topBlocked": stats.top_blocked,
        })))
    })
    .await
}

#[derive(Deserialize)]
struct AuditQuery {
    package: Option<String>,
    action: Option<AuditAction>,
    before: Option<i64>,
    limit: Option<u32>,
}

async fn audit_log(State(app): State<App>, uri: Uri) -> Result<Json<Value>, ApiError> {
    let query: AuditQuery = query(&uri)?;
    let limit = check_limit(query.limit)?;
    let filter = AuditFilter {
        package: query.package,
        action: query.action,
        before: query.before,
    };
    blocking(move || {
        let (entries, has_more) = app.db.audit_log(&filter, limit)?;
        Ok(Json(json!({ "entries": entries, "hasMore": has_more })))
    })
    .await
}
