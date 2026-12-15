//! Resend's webhook API, and what the inbox page needs on top of it to send test events.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::events::{EXAMPLES, Event, SentEmail};
use crate::receiving;
use crate::resend::{Rejection, authorize, error, parse};
use crate::store::{Cursor, Page, Paged, WebhookChanges};
use crate::{App, Failure};

type Answer = Result<Response, Failure>;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/webhooks", get(index).post(create))
        .route("/webhooks/{webhook}", get(show).patch(update).delete(destroy))
        .route("/webhooks/{webhook}/signing-secret/rotate", post(rotate))
        .route("/webhooks/{webhook}/events", get(events))
        .route("/webhooks/{webhook}/events/{event}", get(event))
        .route("/webhooks/{webhook}/events/{event}/replay", post(replay))
        .route("/webhooks/{webhook}/events/{event}/attempts", get(attempts))
        .route("/inbox/events", get(examples))
        .route("/inbox/webhooks/{webhook}/events", post(send_example))
        .route("/inbox/emails/{email}/events", post(send_for_email))
}

async fn create(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Answer {
    let changes = match authorize(&headers).and_then(|()| changes(&body)) {
        Ok(changes) => changes,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let Some(endpoint) = changes.endpoint else {
        return Ok(Rejection::missing("`endpoint`").into_response());
    };
    let Some(events) = changes.events else {
        return Ok(Rejection::missing("`events`").into_response());
    };
    let (id, secret) = app.store().create_webhook(&endpoint, &events)?;
    app.changed();

    let webhook = json!({ "object": "webhook", "id": id, "signing_secret": secret });

    Ok((StatusCode::CREATED, Json(webhook)).into_response())
}

async fn index(State(app): State<App>, headers: HeaderMap, Query(query): Query<Paging>) -> Answer {
    let page = match authorize(&headers).and_then(|()| query.page()) {
        Ok(page) => page,
        Err(rejection) => return Ok(rejection.into_response()),
    };

    Ok(list(app.store().webhooks(&page)?))
}

async fn show(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>) -> Answer {
    if let Err(rejection) = authorize(&headers) {
        return Ok(rejection.into_response());
    }
    let Some(webhook) = app.store().webhook(&id)? else {
        return Ok(missing("Webhook"));
    };

    Ok(object("webhook", &webhook))
}

async fn update(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>, body: Bytes) -> Answer {
    let changes = match authorize(&headers).and_then(|()| changes(&body)) {
        Ok(changes) => changes,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    if !app.store().update_webhook(&id, &changes)? {
        return Ok(missing("Webhook"));
    }
    // Enabling a webhook sends what was waiting for it...
    app.queued.notify_one();
    app.changed();

    Ok(object("webhook", &json!({ "id": id })))
}

async fn destroy(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>) -> Answer {
    if let Err(rejection) = authorize(&headers) {
        return Ok(rejection.into_response());
    }
    if !app.store().delete_webhook(&id)? {
        return Ok(missing("Webhook"));
    }
    app.changed();

    Ok(object("webhook", &json!({ "id": id, "deleted": true })))
}

async fn rotate(State(app): State<App>, headers: HeaderMap, Path(id): Path<String>) -> Answer {
    if let Err(rejection) = authorize(&headers) {
        return Ok(rejection.into_response());
    }
    let Some(secret) = app.store().rotate_secret(&id)? else {
        return Ok(missing("Webhook"));
    };
    app.changed();

    Ok(object("webhook", &json!({ "id": id, "signing_secret": secret })))
}

async fn events(
    State(app): State<App>,
    headers: HeaderMap,
    Path(webhook): Path<String>,
    Query(query): Query<Paging>,
) -> Answer {
    let page = match authorize(&headers).and_then(|()| query.forward_page()) {
        Ok(page) => page,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let store = app.store();
    if store.webhook(&webhook)?.is_none() {
        return Ok(missing("Webhook"));
    }

    Ok(list(store.webhook_events(&webhook, &page)?))
}

async fn event(State(app): State<App>, headers: HeaderMap, Path((webhook, id)): Path<(String, String)>) -> Answer {
    if let Err(rejection) = authorize(&headers) {
        return Ok(rejection.into_response());
    }
    let Some(event) = app.store().webhook_event(&webhook, &id)? else {
        return Ok(missing("Webhook event"));
    };

    Ok(object("webhook_event", &event))
}

async fn replay(State(app): State<App>, headers: HeaderMap, Path((webhook, id)): Path<(String, String)>) -> Answer {
    if let Err(rejection) = authorize(&headers) {
        return Ok(rejection.into_response());
    }
    if !app.store().replay(&webhook, &id)? {
        return Ok(missing("Webhook event"));
    }
    app.queued.notify_one();

    Ok(object("webhook_event", &json!({ "id": id })))
}

async fn attempts(
    State(app): State<App>,
    headers: HeaderMap,
    Path((webhook, id)): Path<(String, String)>,
    Query(query): Query<Paging>,
) -> Answer {
    let page = match authorize(&headers).and_then(|()| query.forward_page()) {
        Ok(page) => page,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let store = app.store();
    if store.webhook_event(&webhook, &id)?.is_none() {
        return Ok(missing("Webhook event"));
    }

    Ok(list(store.attempts(&webhook, &id, &page)?))
}

async fn examples() -> Response {
    Json(&*EXAMPLES).into_response()
}

#[derive(Deserialize)]
struct Example {
    #[serde(rename = "type")]
    kind: String,
    data: Value,
}

// `Json` insists on a JSON content type, which keeps other websites from posting to these two...
async fn send_example(State(app): State<App>, Path(webhook): Path<String>, Json(example): Json<Example>) -> Answer {
    if !EXAMPLES.contains_key(&example.kind) || !example.data.is_object() {
        return Ok(Rejection::invalid("Choose one of Resend's events, with an object as its data.").into_response());
    }
    let id = {
        let store = app.store();
        if store.webhook(&webhook)?.is_none() {
            return Ok(missing("Webhook"));
        }
        store.publish_to(&webhook, &Event::new(&example.kind, &example.data))?
    };
    app.queued.notify_one();
    app.changed();

    Ok(Json(json!({ "id": id })).into_response())
}

#[derive(Deserialize)]
struct Kind {
    #[serde(rename = "type")]
    kind: String,
}

async fn send_for_email(State(app): State<App>, Path(email): Path<String>, Json(Kind { kind }): Json<Kind>) -> Answer {
    let Some(email) = app.store().find(&email)? else {
        return Ok(missing("Email"));
    };
    let event = if email.received {
        (kind == "email.received")
            .then(|| receiving::event(&email))
            .transpose()?
    } else {
        SentEmail {
            id: &email.id,
            created_at: email.created_at.parse()?,
            request: &serde_json::from_str(&email.request)?,
        }
        .event(&kind)
    };
    let Some(event) = event else {
        return Ok(Rejection::invalid(format!("`{kind}` isn't an event for this email.")).into_response());
    };
    let webhooks = app.publish(&[event])?;
    app.changed();

    Ok(Json(json!({ "webhooks": webhooks })).into_response())
}

/// Read and check the body of a request that creates or updates a webhook.
fn changes(body: &[u8]) -> Result<WebhookChanges, Rejection> {
    #[derive(Deserialize)]
    struct Request {
        endpoint: Option<String>,
        events: Option<Vec<String>>,
        status: Option<String>,
    }

    let mut request: Request = parse(body)?;

    if let Some(endpoint) = &request.endpoint {
        let is_url = endpoint
            .parse::<Uri>()
            .is_ok_and(|url| matches!(url.scheme_str(), Some("http" | "https")) && url.host().is_some());
        if !is_url {
            return Err(Rejection::invalid("The `endpoint` must be an http or https URL."));
        }
    }
    if let Some(events) = &mut request.events {
        if events.is_empty() {
            return Err(Rejection::invalid("The `events` must have at least one event type."));
        }
        if let Some(unknown) = events.iter().find(|kind| !EXAMPLES.contains_key(*kind)) {
            return Err(Rejection::invalid(format!(
                "`{unknown}` isn't one of Resend's event types."
            )));
        }
        let mut seen = std::collections::HashSet::new();
        events.retain(|kind| seen.insert(kind.clone()));
    }
    if let Some(status) = &request.status
        && !["enabled", "disabled"].contains(&status.as_str())
    {
        return Err(Rejection::invalid("The `status` must be `enabled` or `disabled`."));
    }

    Ok(WebhookChanges {
        endpoint: request.endpoint,
        events: request.events,
        status: request.status,
    })
}

#[derive(Deserialize)]
pub(crate) struct Paging {
    limit: Option<String>,
    after: Option<String>,
    before: Option<String>,
}

impl Paging {
    pub(crate) fn page(self) -> Result<Page, Rejection> {
        let limit = match self.limit {
            None => 20,
            Some(limit) => limit
                .parse()
                .ok()
                .filter(|limit| (1..=100).contains(limit))
                .ok_or_else(|| Rejection::invalid("The `limit` must be a number between 1 and 100."))?,
        };
        let cursor = match (self.after, self.before) {
            (None, None) => Cursor::Start,
            (Some(id), None) => Cursor::After(id),
            (None, Some(id)) => Cursor::Before(id),
            (Some(_), Some(_)) => return Err(Rejection::invalid("Use either `after` or `before`, not both.")),
        };

        Ok(Page { limit, cursor })
    }

    /// Events and attempts can't be paged backwards.
    fn forward_page(self) -> Result<Page, Rejection> {
        if self.before.is_some() {
            return Err(Rejection::invalid("The `before` parameter is not supported here."));
        }

        self.page()
    }
}

pub(crate) fn object(name: &str, value: &impl Serialize) -> Response {
    #[derive(Serialize)]
    struct Object<'a, T> {
        object: &'a str,
        #[serde(flatten)]
        value: &'a T,
    }

    Json(Object { object: name, value }).into_response()
}

pub(crate) fn list<T: Serialize>(page: Option<Paged<T>>) -> Response {
    match page {
        Some(page) => object("list", &page),
        None => Rejection::invalid("The `after` or `before` ID doesn't exist.").into_response(),
    }
}

pub(crate) fn missing(what: &str) -> Response {
    error(StatusCode::NOT_FOUND, "not_found", format!("{what} not found"))
}
