//! Sign-in and sessions of the web UI. Sessions live in memory, so a restart ends them all.

use std::{
    collections::HashSet,
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::{Result, anyhow};
use axum::{
    extract::{Request, State},
    http::{
        HeaderMap, StatusCode,
        header::{COOKIE, SET_COOKIE},
    },
    middleware::Next,
    response::{AppendHeaders, IntoResponse, Response},
};
use subtle::ConstantTimeEq;

use super::{ApiError, App};

const COOKIE_NAME: &str = "npm_shield_session";
// Without `Secure`: the proxy works over plain HTTP.
const COOKIE_ATTRIBUTES: &str = "HttpOnly; SameSite=Strict; Path=/-/";

// No `Debug`: it would make it easy to log the password.
pub(super) struct Auth {
    pub username: String,
    password: String,
    /// Tokens of the active sessions.
    sessions: Mutex<HashSet<String>>,
}

impl Auth {
    pub fn new(username: String, password: String) -> Self {
        Self {
            username,
            password,
            sessions: Mutex::default(),
        }
    }

    /// Starts a session and returns its token, `None` if the credentials are wrong.
    fn sign_in(&self, username: &str, password: &str) -> Result<Option<String>> {
        // Both are always compared, in constant time, so that timing reveals nothing.
        let is_username = username.as_bytes().ct_eq(self.username.as_bytes());
        let is_password = password.as_bytes().ct_eq(self.password.as_bytes());
        if !bool::from(is_username & is_password) {
            return Ok(None);
        }
        let mut token = [0; 32];
        getrandom::fill(&mut token)
            .map_err(|error| anyhow!("не удалось создать сессию: {error}"))?;
        let token: String = token.iter().map(|byte| format!("{byte:02x}")).collect();
        self.sessions().insert(token.clone());
        Ok(Some(token))
    }

    fn is_signed_in(&self, headers: &HeaderMap) -> bool {
        let sessions = self.sessions();
        tokens(headers).any(|token| sessions.contains(token))
    }

    fn sign_out(&self, headers: &HeaderMap) {
        let mut sessions = self.sessions();
        for token in tokens(headers) {
            sessions.remove(token);
        }
    }

    fn sessions(&self) -> MutexGuard<'_, HashSet<String>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Lets only signed-in users through.
pub(super) async fn require_session(
    State(app): State<App>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if !app.auth.is_signed_in(request.headers()) {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "Требуется вход"));
    }
    Ok(next.run(request).await)
}

pub(super) fn sign_in(app: &App, username: &str, password: &str) -> Result<Response, ApiError> {
    let token = app.auth.sign_in(username, password)?.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Неверное имя пользователя или пароль",
        )
    })?;
    let cookie = format!("{COOKIE_NAME}={token}; {COOKIE_ATTRIBUTES}");
    Ok(no_content(cookie))
}

pub(super) fn sign_out(app: &App, headers: &HeaderMap) -> Response {
    app.auth.sign_out(headers);
    no_content(format!("{COOKIE_NAME}=; {COOKIE_ATTRIBUTES}; Max-Age=0"))
}

fn no_content(cookie: String) -> Response {
    let headers = AppendHeaders([(SET_COOKIE, cookie)]);
    (StatusCode::NO_CONTENT, headers).into_response()
}

/// Session tokens from the cookies of a request.
fn tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(COOKIE)
        .into_iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE_NAME)
        .map(|(_, token)| token)
}
