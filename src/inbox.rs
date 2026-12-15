//! The inbox page and the endpoints it reads.

use std::convert::Infallible;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::BroadcastStream;

use crate::store::{Attachment, Email};
use crate::{App, Failure, receiving, resend};

const PAGE_POLICY: &str =
    "default-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// An email may come from anywhere, so it gets no scripts, no forms, and no access to the inbox.
const EMAIL_POLICY: &str = "sandbox allow-popups allow-popups-to-escape-sandbox; default-src 'none'; \
     img-src * data:; media-src *; font-src * data:; style-src * 'unsafe-inline'; frame-ancestors 'self'";

pub fn routes() -> Router<App> {
    Router::new()
        .route("/", get(page))
        .route("/inbox/app.css", get(stylesheet))
        .route("/inbox/app.js", get(script))
        .route("/inbox/compose.js", get(compose_script))
        .route("/inbox/webhooks.js", get(webhooks_script))
        .route("/inbox/changes", get(changes))
        .route("/inbox/emails", get(index).delete(clear))
        .route("/inbox/emails/{email}", get(show).delete(destroy))
        .route("/inbox/emails/{email}/html", get(html))
        .route("/inbox/emails/{email}/attachments/{attachment}", get(download))
}

async fn page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, PAGE_POLICY),
        ],
        include_str!("../ui/index.html"),
    )
}

async fn stylesheet() -> impl IntoResponse {
    asset("text/css; charset=utf-8", include_str!("../ui/app.css"))
}

async fn script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_str!("../ui/app.js"))
}

async fn compose_script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_str!("../ui/compose.js"))
}

async fn webhooks_script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_str!("../ui/webhooks.js"))
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

async fn changes(State(app): State<App>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    // A page that fell behind only needs to know that something changed...
    let changes = BroadcastStream::new(app.changes.subscribe()).map(|_| Ok(Event::default().data("changed")));

    Sse::new(changes).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
    received: Option<bool>,
}

async fn index(State(app): State<App>, Query(search): Query<Search>) -> Result<Response, Failure> {
    let list = app.store().list(search.q.trim(), search.received)?;

    Ok(Json(list).into_response())
}

async fn show(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>) -> Result<Response, Failure> {
    let (email, was_unread) = {
        let store = app.store();
        (store.find(&id)?, store.mark_read(&id)?)
    };
    let Some(email) = email else {
        return Ok(missing());
    };
    if was_unread {
        app.changed();
    }

    let conversation = app.store().conversation(&email.thread)?;
    // What the application sees: its own request, or what the API answers for an email it receives...
    let api: Value = if email.received {
        receiving::describe(&email, &headers)?
    } else {
        serde_json::from_str(&email.request)?
    };

    Ok(Json(json!({ "email": email, "api": api, "conversation": conversation })).into_response())
}

async fn destroy(State(app): State<App>, Path(id): Path<String>) -> Result<Response, Failure> {
    if !app.store().delete(&id)? {
        return Ok(missing());
    }
    app.changed();

    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn clear(State(app): State<App>) -> Result<Response, Failure> {
    app.store().clear()?;
    app.changed();

    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn html(State(app): State<App>, Path(id): Path<String>) -> Result<Response, Failure> {
    let Some(email) = app.store().find(&id)? else {
        return Ok(missing());
    };
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, EMAIL_POLICY),
        (header::REFERRER_POLICY, "no-referrer"),
    ];

    Ok((headers, displayable(&email)).into_response())
}

async fn download(
    State(app): State<App>,
    Path((email, attachment)): Path<(String, String)>,
) -> Result<Response, Failure> {
    let Some(file) = app.store().file(&email, &attachment)? else {
        return Ok(missing());
    };
    let content_type = header::HeaderValue::from_str(&file.content_type)
        .unwrap_or(header::HeaderValue::from_static("application/octet-stream"));
    let encoded: String = file
        .filename
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect();
    let disposition = header::HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{encoded}"))?;

    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, disposition),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                header::HeaderValue::from_static("nosniff"),
            ),
        ],
        file.content,
    )
        .into_response())
}

fn missing() -> Response {
    resend::error(StatusCode::NOT_FOUND, "not_found", "Email not found")
}

/// The email's HTML with embedded images pointing at its attachments and links opening in a tab.
fn displayable(email: &Email) -> String {
    let mut html = email.html.clone().unwrap_or_default();

    let mut embedded: Vec<(&str, &Attachment)> = email
        .attachments
        .iter()
        .filter_map(|file| Some((file.content_id.as_deref()?, file)))
        .collect();
    // Longest first, so `logo` doesn't replace the start of `logo-dark`...
    embedded.sort_by_key(|(id, _)| std::cmp::Reverse(id.len()));
    for (content_id, file) in embedded {
        let url = match &file.url {
            Some(url) => url.replace('&', "&amp;").replace('"', "&quot;").replace('\'', "&#39;"),
            None => format!("/inbox/emails/{}/attachments/{}", email.id, file.id),
        };
        html = html.replace(&format!("cid:{content_id}"), &url);
    }

    const BASE: &str = "<base target=\"_blank\">";
    let lower = html.to_ascii_lowercase();
    let head = lower.find("<head>").map(|at| at + "<head>".len()).or_else(|| {
        lower
            .find("<head ")
            .and_then(|at| Some(at + lower[at..].find('>')? + 1))
    });
    match head {
        Some(at) => html.insert_str(at, BASE),
        None if lower.contains("<html") || lower.contains("<!doctype") => html.push_str(BASE),
        None => html.insert_str(0, BASE),
    }

    html
}
