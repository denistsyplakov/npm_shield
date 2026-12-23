//! HTTP server.

mod api;
mod auth;
mod registry;
mod ui;

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde_json::json;

use self::auth::Auth;
use crate::{
    cache::Cache,
    config::{Clock, Config},
    db::Db,
    downloads::DownloadCounts,
    upstream::Upstream,
};

/// Audit requests of large projects exceed the default limit of 2 MB.
const MAX_AUDIT_BODY: usize = 100_000_000;

/// Everything request handlers need.
#[derive(Clone)]
pub struct App {
    pub db: Arc<Db>,
    cache: Cache,
    upstream: Upstream,
    downloads: DownloadCounts,
    auth: Arc<Auth>,
    clock: Clock,
}

impl App {
    pub fn new(config: &Config, clock: Clock) -> Result<Self> {
        let db = Arc::new(Db::open(&config.data_dir)?);
        let cache = Cache::open(&config.data_dir, db.clone())?;
        Ok(Self {
            upstream: Upstream::new(config, cache.clone(), clock.clone())?,
            cache,
            downloads: DownloadCounts::new(config, db.clone(), clock.clone())?,
            auth: Arc::new(Auth::new(config.username.clone(), config.password.clone())),
            db,
            clock,
        })
    }
}

pub fn router(app: App) -> Router {
    let audit = post(registry::audit).layer(DefaultBodyLimit::max(MAX_AUDIT_BODY));
    Router::new()
        .route("/", get(async || Redirect::temporary(ui::ROOT)))
        .route("/-/npm/v1/security/advisories/bulk", audit.clone())
        .route("/-/npm/v1/security/audits", audit.clone())
        .route("/-/npm/v1/security/audits/quick", audit)
        .nest("/-/api", api::router(app.clone()))
        .route("/-/ui", get(async || Redirect::temporary(ui::ROOT)))
        .route(ui::ROOT, get(ui::serve::<ui::Client>))
        .route("/-/ui/{*path}", get(ui::serve::<ui::Client>))
        .method_not_allowed_fallback(async || ApiError::unknown_address())
        // Package addresses do not fit route patterns: a scoped name takes one or two segments.
        .fallback(registry::package)
        .with_state(app)
}

/// An error response with the body `{"error": "<message>"}`. npm shows the message to the user.
#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn unknown_address() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Адрес не поддерживается прокси")
    }
}

/// An unexpected failure: the cause goes to the log, not to the client.
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(error: E) -> Self {
        eprintln!("Внутренняя ошибка: {:#}", error.into());
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Внутренняя ошибка прокси",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// Runs blocking or long work outside the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work).await?
}
