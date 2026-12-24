//! Stateless conversion worker. It has no authentication, so keep it on a
//! private network. The host (BeatMods) owns queues, storage and policy.

use std::{env, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bundle_fairy::{Error, Limits, TRANSLATOR_REVISION, TargetProfile, convert, inspect};
use serde::Deserialize;
use serde_json::json;
use tokio::{net::TcpListener, sync::Semaphore};

#[derive(Clone)]
struct App {
    limits: Limits,
    /// Bounds concurrent conversions, and so peak memory.
    slots: Arc<Semaphore>,
}

#[derive(Deserialize)]
struct ConvertQuery {
    target: String,
}

struct ApiError(StatusCode, &'static str, String);

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        let (status, code) = match &error {
            Error::Malformed(_) => (StatusCode::BAD_REQUEST, "malformed"),
            Error::Unsupported(_) => (StatusCode::UNPROCESSABLE_ENTITY, "unsupported"),
            Error::LimitExceeded(_) => (StatusCode::PAYLOAD_TOO_LARGE, "limit_exceeded"),
            Error::UnknownProfile(_) => (StatusCode::BAD_REQUEST, "unknown_profile"),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        Self(status, code, error.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let Self(status, code, message) = self;
        (status, Json(json!({ "code": code, "message": message }))).into_response()
    }
}

fn router(limits: Limits, slots: usize) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/info", get(info))
        .route("/v1/inspect", post(inspect_asset))
        .route("/v1/convert", post(convert_asset))
        .layer(DefaultBodyLimit::max(limits.max_input_bytes as usize))
        .with_state(App {
            limits,
            slots: Arc::new(Semaphore::new(slots)),
        })
}

async fn info() -> impl IntoResponse {
    Json(json!({
        "translator_revision": TRANSLATOR_REVISION,
        "profiles": TargetProfile::ALL,
    }))
}

async fn inspect_asset(State(app): State<App>, body: Bytes) -> Result<Response, ApiError> {
    let limits = app.limits;
    let result = run(&app, move || inspect(&body, &limits)).await?;
    Ok(Json(result).into_response())
}

async fn convert_asset(
    State(app): State<App>,
    Query(query): Query<ConvertQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let target = TargetProfile::by_id(&query.target)?;
    let limits = app.limits;
    let output = run(&app, move || convert(&body, target, &limits)).await?;
    let report = serde_json::to_string(&output.report).map_err(internal)?;
    // Header values must be ASCII; object names need not be.
    let mut ascii = String::new();
    for unit in report.encode_utf16() {
        match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii() => ascii.push(char::from(byte)),
            _ => ascii.push_str(&format!("\\u{unit:04x}")),
        }
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        "x-bundle-fairy-report",
        HeaderValue::from_str(&ascii).map_err(internal)?,
    );
    Ok((headers, output.bytes).into_response())
}

async fn run<T: Send + 'static>(
    app: &App,
    work: impl FnOnce() -> bundle_fairy::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let permit = app.slots.clone().acquire_owned().await.map_err(internal)?;
    let task = tokio::task::spawn_blocking(move || {
        // Held by the work itself, so a dropped request cannot free it early.
        let _permit = permit;
        work()
    });
    Ok(task.await.map_err(internal)??)
}

fn internal(error: impl std::fmt::Display) -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        error.to_string(),
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let address = env::var("BUNDLE_FAIRY_LISTEN").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let slots = match env::var("BUNDLE_FAIRY_CONCURRENCY") {
        Ok(value) => value.parse::<std::num::NonZeroUsize>()?.get(),
        Err(_) => 2,
    };
    let listener = TcpListener::bind(&address).await?;
    println!("listening on {}", listener.local_addr()?);
    axum::serve(listener, router(Limits::default(), slots))
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    use super::*;

    async fn post_status(uri: &str, body: &'static str) -> StatusCode {
        let request = Request::post(uri).body(Body::from(body)).unwrap();
        router(Limits::default(), 1)
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn maps_errors_to_statuses() {
        let bad_profile = post_status("/v1/convert?target=nope", "").await;
        assert_eq!(bad_profile, StatusCode::BAD_REQUEST);
        let unknown = post_status("/v1/inspect", "junk").await;
        assert_eq!(unknown, StatusCode::UNPROCESSABLE_ENTITY);
        let broken = post_status("/v1/inspect", "PK\x03\x04junk").await;
        assert_eq!(broken, StatusCode::BAD_REQUEST);
    }
}
