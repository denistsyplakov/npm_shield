//! A fake npm downloads API.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use axum::{
    Router,
    extract::State,
    http::{StatusCode, Uri, header::RETRY_AFTER},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::registry::Failure;

/// A received request, failed ones included.
#[derive(Debug, Clone)]
pub struct Call {
    pub at: Instant,
    pub packages: Vec<String>,
}

#[derive(Default)]
struct Api {
    counts: HashMap<String, u64>,
    failure: Option<Failure>,
    /// How many of the next requests get 429, and its `Retry-After`.
    throttled: usize,
    retry_after: Option<u64>,
    calls: Vec<Call>,
}

pub struct FakeDownloadsApi {
    pub url: String,
    state: Arc<Mutex<Api>>,
}

impl FakeDownloadsApi {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(Api::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("http://{address}/downloads/point/last-week");
        let app = Router::new().fallback(handle).with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, state }
    }

    pub fn set(&self, package: &str, count: u64) {
        self.state().counts.insert(package.into(), count);
    }

    /// `None` makes the API work again.
    pub fn fail(&self, failure: Option<Failure>) {
        self.state().failure = failure;
    }

    /// Answers the next `times` requests with 429.
    pub fn throttle(&self, times: usize, retry_after: Option<u64>) {
        let mut state = self.state();
        state.throttled = times;
        state.retry_after = retry_after;
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state().calls.clone()
    }

    fn state(&self) -> MutexGuard<'_, Api> {
        self.state.lock().unwrap()
    }
}

async fn handle(State(state): State<Arc<Mutex<Api>>>, uri: Uri) -> Response {
    let Some(names) = uri.path().strip_prefix("/downloads/point/last-week/") else {
        return StatusCode::IM_A_TEAPOT.into_response();
    };
    let names = names.replace("%2F", "/");
    let packages: Vec<String> = names.split(',').map(str::to_owned).collect();
    let mut api = state.lock().unwrap();
    api.calls.push(Call {
        at: Instant::now(),
        packages: packages.clone(),
    });
    if api.throttled > 0 {
        api.throttled -= 1;
        let mut response = StatusCode::TOO_MANY_REQUESTS.into_response();
        if let Some(seconds) = api.retry_after {
            response.headers_mut().insert(RETRY_AFTER, seconds.into());
        }
        return response;
    }
    if let Some(failure) = api.failure {
        return failure.into_response();
    }

    let point = |package: &String| {
        let count = api.counts.get(package)?;
        Some(json!({ "downloads": count, "package": package }))
    };
    if let [package] = &packages[..] {
        return match point(package) {
            Some(point) => point.to_string().into_response(),
            None => {
                let error = json!({ "error": format!("package {package} not found") });
                (StatusCode::NOT_FOUND, error.to_string()).into_response()
            }
        };
    }
    if packages.len() > 128 || packages.iter().any(|package| package.starts_with('@')) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let points: serde_json::Map<String, Value> = packages
        .iter()
        .map(|package| (package.clone(), point(package).into()))
        .collect();
    Value::from(points).to_string().into_response()
}
