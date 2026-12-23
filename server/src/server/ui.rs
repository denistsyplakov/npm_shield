//! Static files of the web UI.

use axum::{
    http::{
        StatusCode, Uri,
        header::{CACHE_CONTROL, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

use super::ApiError;

pub(super) const ROOT: &str = "/-/ui/";
const INDEX: &str = "index.html";
/// Names of the files here contain a hash of the content.
const HASHED_FILES: &str = "assets/";

/// The built UI; empty if it was not built before the server. Debug builds read it from the disk.
#[derive(RustEmbed)]
#[folder = "../client/dist"]
#[allow_missing = true]
pub(super) struct Client;

/// Serves a file, or the application itself at the address of any of its pages.
pub(super) async fn serve<Files: RustEmbed>(uri: Uri) -> Result<Response, ApiError> {
    let path = uri.path().strip_prefix(ROOT).unwrap_or_default();
    let (name, file) = match Files::get(path) {
        Some(file) => (path, file),
        // A missing script must not turn into a page.
        None if path.contains('.') || path.starts_with(HASHED_FILES) => {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "Файл не найден"));
        }
        None => {
            let index = Files::get(INDEX).ok_or_else(|| {
                let message = "Веб-интерфейс не включён в эту сборку прокси";
                ApiError::new(StatusCode::NOT_FOUND, message)
            })?;
            (INDEX, index)
        }
    };
    let cache_control = if name.starts_with(HASHED_FILES) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let headers = [
        (CONTENT_TYPE, file.metadata.mimetype()),
        (CACHE_CONTROL, cache_control),
    ];
    Ok((headers, file.data).into_response())
}

#[cfg(test)]
mod tests {
    use axum::body::to_bytes;

    use super::*;

    #[derive(RustEmbed)]
    #[folder = "tests/ui_stub"]
    struct Stub;

    #[derive(RustEmbed)]
    #[folder = "tests/no_such_directory"]
    #[allow_missing = true]
    struct Missing;

    /// Content type, cache control and body.
    async fn get(path: &'static str) -> (String, String, String) {
        let response = serve::<Stub>(Uri::from_static(path)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let header = |name| response.headers()[name].to_str().unwrap().to_owned();
        let (content_type, cache_control) = (header(CONTENT_TYPE), header(CACHE_CONTROL));
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(body.into()).unwrap();
        (content_type, cache_control, body)
    }

    #[tokio::test]
    async fn serves_the_application_at_every_page_address() {
        for path in [
            "/-/ui/",
            "/-/ui/index.html",
            "/-/ui/settings",
            "/-/ui/a/b?c=d.e",
        ] {
            let (content_type, cache_control, body) = get(path).await;
            assert_eq!(content_type, "text/html", "{path}");
            assert_eq!(cache_control, "no-cache");
            assert!(body.contains("<title>Stub</title>"));
        }
    }

    #[tokio::test]
    async fn serves_files() {
        let (content_type, cache_control, body) = get("/-/ui/assets/app-1a2b.js").await;
        assert_eq!(content_type, "text/javascript");
        assert!(cache_control.contains("immutable"));
        assert!(body.contains("stub"));
        for path in ["/-/ui/assets/other", "/-/ui/other.js", "/-/ui/../ui.rs"] {
            let error = serve::<Stub>(Uri::from_static(path)).await.unwrap_err();
            assert_eq!(error.status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn works_without_a_built_ui() {
        let error = serve::<Missing>(Uri::from_static(ROOT)).await.unwrap_err();
        assert_eq!(error.status, StatusCode::NOT_FOUND);
    }
}
