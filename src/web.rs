//! Authenticated HTTP adapter for bounded public-site retrieval.

use crate::{
    crawler::scope::{DestinationPolicy, validate_redirect_origin},
    retrieval::{
        MAX_REDIRECT_ORIGINS, MAX_REQUEST_BYTES, RetrievalRequest, RetrievalResponse, retrieve,
    },
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Serialize;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

#[derive(Clone)]
struct AppState {
    token: Arc<str>,
    redirect_origins: Arc<HashSet<String>>,
    permits: Arc<Semaphore>,
    requests: Arc<Mutex<VecDeque<Instant>>>,
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

/// Create a router with an API token of at least 32 bytes.
/// Deploy behind TLS and an appropriate network access boundary.
pub fn router(token: &str) -> Result<Router, &'static str> {
    router_with_redirect_origins(token, &[])
}

/// Configure the maximum set of redirect origins HTTP callers may request.
pub fn router_with_redirect_origins(
    token: &str,
    origins: &[String],
) -> Result<Router, &'static str> {
    if origins.len() > MAX_REDIRECT_ORIGINS {
        return Err("too many configured redirect origins");
    }
    let redirect_origins = origins
        .iter()
        .map(|origin| validate_redirect_origin(origin, DestinationPolicy::PublicOnly))
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|_| "invalid configured redirect origin")?;
    if token.len() < 32 {
        return Err("API token must contain at least 32 bytes");
    }
    let state = AppState {
        token: Arc::from(token),
        redirect_origins: Arc::new(redirect_origins),
        permits: Arc::new(Semaphore::new(8)),
        requests: Arc::new(Mutex::new(VecDeque::new())),
    };
    Ok(Router::new()
        .route("/retrieve", post(retrieve_handler))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), authenticate))
        .with_state(state))
}

async fn authenticate(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let authorized = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(state.token.as_bytes())));
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ErrorBody {
                error: "unauthorized".into(),
            }),
        )
            .into_response();
    }
    {
        let mut requests = state.requests.lock().expect("rate limit lock");
        let now = Instant::now();
        while requests
            .front()
            .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(60))
        {
            requests.pop_front();
        }
        if requests.len() >= 60 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(ErrorBody {
                    error: "request rate exceeded".into(),
                }),
            )
                .into_response();
        }
        requests.push_back(now);
    }
    let Ok(_permit) = state.permits.clone().try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(ErrorBody {
                error: "retrieval capacity exceeded".into(),
            }),
        )
            .into_response();
    };
    next.run(request).await
}

async fn retrieve_handler(
    State(state): State<AppState>,
    Json(request): Json<RetrievalRequest>,
) -> Result<Json<RetrievalResponse>, (StatusCode, Json<ErrorBody>)> {
    if request.redirect_origins.len() > MAX_REDIRECT_ORIGINS
        || request.redirect_origins.iter().any(|origin| {
            origin.len() > 2048
                || validate_redirect_origin(origin, DestinationPolicy::PublicOnly)
                    .map_or(true, |canonical| {
                        !state.redirect_origins.contains(&canonical)
                    })
        })
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: "redirect origin is not server-approved".into(),
            }),
        ));
    }
    retrieve(request).await.map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: error.to_string(),
            }),
        )
    })
}
