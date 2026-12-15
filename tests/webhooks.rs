use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use http_body_util::BodyExt;
use postbox::store::Store;
use postbox::{App, delivery, router};
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Clone)]
struct Received {
    id: String,
    timestamp: i64,
    signature: String,
    body: String,
}

impl Received {
    fn event(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

/// An application's webhook endpoint, which answers with the statuses it's given and then 200.
#[derive(Clone, Default)]
struct Endpoint {
    received: Arc<Mutex<Vec<Received>>>,
    statuses: Arc<Mutex<Vec<u16>>>,
}

impl Endpoint {
    async fn start(&self) -> String {
        let endpoint = self.clone();
        let app = Router::new().route(
            "/hook",
            post(move |headers: HeaderMap, body: Bytes| async move {
                let header = |name: &str| headers[name].to_str().unwrap().to_owned();
                endpoint.received.lock().unwrap().push(Received {
                    id: header("svix-id"),
                    timestamp: header("svix-timestamp").parse().unwrap(),
                    signature: header("svix-signature"),
                    body: String::from_utf8(body.to_vec()).unwrap(),
                });
                let status = endpoint.statuses.lock().unwrap().pop().unwrap_or(200);

                (StatusCode::from_u16(status).unwrap(), "answer")
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, app).await.unwrap() });

        url
    }

    async fn wait_for(&self, count: usize) -> Vec<Received> {
        for _ in 0..1000 {
            let received = self.received.lock().unwrap().clone();
            if received.len() >= count {
                return received;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        panic!("expected {count} events, got {}", self.received.lock().unwrap().len());
    }
}

fn postbox() -> Router {
    let app = App::new(Store::in_memory().unwrap());
    tokio::spawn(delivery::run(app.clone()));

    router(app)
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", "Bearer re_test")
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();

    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn add(app: &Router, endpoint: &str, events: &[&str]) -> (String, String) {
    let (status, webhook) = call(
        app,
        "POST",
        "/webhooks",
        Some(json!({ "endpoint": endpoint, "events": events })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{webhook}");

    (
        webhook["id"].as_str().unwrap().to_owned(),
        webhook["signing_secret"].as_str().unwrap().to_owned(),
    )
}

async fn send(app: &Router, to: Value) -> String {
    let email = json!({
        "from": "Shop <shop@example.com>", "to": to, "subject": "Hi", "text": "Hello",
        "tags": [{ "name": "category", "value": "order" }],
    });
    let (status, sent) = call(app, "POST", "/emails", Some(email)).await;
    assert_eq!(status, StatusCode::OK);

    sent["id"].as_str().unwrap().to_owned()
}

/// Wait for an event's status, since it's saved just after the endpoint answers.
async fn wait_for_status(app: &Router, uri: &str, status: &str) -> Value {
    let mut event = Value::Null;
    for _ in 0..500 {
        event = call(app, "GET", uri, None).await.1;
        if event["status"] == status {
            return event;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    panic!("expected {status}: {event}");
}

#[tokio::test]
async fn sending_an_email_delivers_signed_events_in_order() {
    let (app, endpoint) = (postbox(), Endpoint::default());
    let (_, secret) = add(&app, &endpoint.start().await, &["email.sent", "email.delivered"]).await;
    let id = send(&app, json!("ada@example.com")).await;

    let received = endpoint.wait_for(2).await;
    let event = received[0].event();
    assert_eq!(event["type"], "email.sent");
    assert_eq!(received[1].event()["type"], "email.delivered");
    assert_eq!(event["data"]["email_id"], id);
    assert_eq!(event["data"]["to"], json!(["ada@example.com"]));
    assert_eq!(event["data"]["tags"], json!({ "category": "order" }));
    assert_ne!(received[0].id, received[1].id);
    for message in received {
        let expected = delivery::sign(&secret, &message.id, message.timestamp, &message.body);
        assert_eq!(message.signature, expected);
    }
}

#[tokio::test]
async fn resends_test_addresses_cause_their_events() {
    let (app, endpoint) = (postbox(), Endpoint::default());
    let all = [
        "email.sent",
        "email.delivered",
        "email.bounced",
        "email.complained",
        "email.suppressed",
    ];
    add(&app, &endpoint.start().await, &all).await;

    send(
        &app,
        json!([
            "Ada <ada@example.com>",
            "B <bounced+one@resend.dev>",
            "complained@resend.dev"
        ]),
    )
    .await;
    let events: Vec<Value> = endpoint.wait_for(4).await.iter().map(Received::event).collect();
    let outcome = |kind: &str| &events.iter().find(|event| event["type"] == kind).unwrap()["data"];
    assert_eq!(
        outcome("email.delivered")["to"],
        json!(["Ada <ada@example.com>", "complained@resend.dev"])
    );
    assert_eq!(outcome("email.bounced")["to"], json!(["B <bounced+one@resend.dev>"]));
    assert_eq!(outcome("email.bounced")["bounce"]["type"], "Permanent");
    assert_eq!(outcome("email.complained")["to"], json!(["complained@resend.dev"]));

    send(&app, json!("suppressed@resend.dev")).await;
    let last = endpoint.wait_for(5).await[4].event();
    assert_eq!(last["type"], "email.suppressed");
    assert!(last["data"].get("message_id").is_none());
}

#[tokio::test]
async fn failed_deliveries_are_retried_and_can_be_replayed() {
    let (app, endpoint) = (postbox(), Endpoint::default());
    endpoint.statuses.lock().unwrap().push(500);
    let (webhook, _) = add(&app, &endpoint.start().await, &["email.sent"]).await;
    send(&app, json!("ada@example.com")).await;

    let first = endpoint.wait_for(1).await;
    let uri = format!("/webhooks/{webhook}/events/{}", first[0].id);
    let event = wait_for_status(&app, &uri, "attempting").await;
    assert!(event["next_attempt_at"].is_string());
    assert_eq!(event["payload"], first[0].event());

    // The first retry comes after five seconds...
    let received = endpoint.wait_for(2).await;
    assert_eq!(received[1].id, received[0].id);
    assert!(received[1].timestamp - received[0].timestamp >= 4);
    let event = wait_for_status(&app, &uri, "success").await;
    assert_eq!(event["next_attempt_at"], Value::Null);

    let (_, replayed) = call(&app, "POST", &format!("{uri}/replay"), None).await;
    assert_eq!(
        replayed,
        json!({ "object": "webhook_event", "id": received[0].id.clone() })
    );
    endpoint.wait_for(3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (_, attempts) = call(&app, "GET", &format!("{uri}/attempts"), None).await;
    let statuses: Vec<&Value> = attempts["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|attempt| &attempt["http_status_code"])
        .collect();
    assert_eq!(statuses, [200, 200, 500]);
    assert_eq!(attempts["data"][0]["response"], "answer");
}

#[tokio::test]
async fn unreachable_endpoints_are_recorded() {
    let app = postbox();
    let (webhook, _) = add(&app, "http://127.0.0.1:1/hook", &["email.sent"]).await;
    send(&app, json!("ada@example.com")).await;

    let (_, events) = call(&app, "GET", &format!("/webhooks/{webhook}/events"), None).await;
    let uri = format!(
        "/webhooks/{webhook}/events/{}",
        events["data"][0]["id"].as_str().unwrap()
    );
    wait_for_status(&app, &uri, "attempting").await;
    let (_, attempts) = call(&app, "GET", &format!("{uri}/attempts"), None).await;
    assert_eq!(attempts["data"][0]["http_status_code"], 0);
}

#[tokio::test]
async fn a_rotated_secret_signs_alongside_the_old_one() {
    let (app, endpoint) = (postbox(), Endpoint::default());
    let (webhook, old) = add(&app, &endpoint.start().await, &["email.sent"]).await;
    let (_, rotated) = call(
        &app,
        "POST",
        &format!("/webhooks/{webhook}/signing-secret/rotate"),
        None,
    )
    .await;
    let new = rotated["signing_secret"].as_str().unwrap();
    assert_ne!(new, old);
    send(&app, json!("ada@example.com")).await;

    let message = &endpoint.wait_for(1).await[0];
    let sign = |secret| delivery::sign(secret, &message.id, message.timestamp, &message.body);
    assert_eq!(message.signature, format!("{} {}", sign(new), sign(&old)));
}

#[tokio::test]
async fn webhooks_can_be_managed_like_resends() {
    let app = postbox();
    let (first, secret) = add(&app, "https://example.com/a", &["email.sent", "email.sent"]).await;
    let (second, _) = add(&app, "https://example.com/b", &["topic.created"]).await;
    let uri = format!("/webhooks/{first}");

    let (_, shown) = call(&app, "GET", &uri, None).await;
    assert_eq!(shown["object"], "webhook");
    assert_eq!(shown["events"], json!(["email.sent"]));
    assert_eq!(shown["signing_secret"], secret);

    let (_, page) = call(&app, "GET", "/webhooks?limit=1", None).await;
    assert_eq!(page["has_more"], true);
    assert_eq!(page["data"][0]["id"], second);
    let (_, page) = call(&app, "GET", &format!("/webhooks?after={second}"), None).await;
    assert_eq!(page["data"][0]["id"], first);
    let (_, page) = call(&app, "GET", &format!("/webhooks?before={first}"), None).await;
    assert_eq!(page["data"][0]["id"], second);

    let (_, updated) = call(&app, "PATCH", &uri, Some(json!({ "status": "disabled" }))).await;
    assert_eq!(updated, json!({ "object": "webhook", "id": first }));
    send(&app, json!("ada@example.com")).await;
    let (_, shown) = call(&app, "GET", &uri, None).await;
    assert_eq!(shown["status"], "disabled");
    assert_eq!(shown["endpoint"], "https://example.com/a");
    let (_, events) = call(&app, "GET", &format!("{uri}/events"), None).await;
    assert_eq!(events, json!({ "object": "list", "has_more": false, "data": [] }));

    let (_, deleted) = call(&app, "DELETE", &uri, None).await;
    assert_eq!(deleted, json!({ "object": "webhook", "id": first, "deleted": true }));
    assert_eq!(call(&app, "GET", &uri, None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mistakes_are_rejected() {
    let app = postbox();
    for body in [
        json!({ "endpoint": "https://example.com" }),
        json!({ "events": ["email.sent"] }),
        json!({ "endpoint": "example.com/hook", "events": ["email.sent"] }),
        json!({ "endpoint": "https://example.com", "events": [] }),
        json!({ "endpoint": "https://example.com", "events": ["email.snet"] }),
    ] {
        let (status, _) = call(&app, "POST", "/webhooks", Some(body.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    let (status, _) = call(&app, "GET", "/webhooks?limit=0", None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

/// A website open in the same browser can post here, but only without these headers.
#[tokio::test]
async fn other_websites_cannot_add_webhooks_or_send_events() {
    let app = postbox();
    let (webhook, _) = add(&app, "https://example.com", &["email.sent"]).await;

    for uri in ["/webhooks".to_owned(), format!("/inbox/webhooks/{webhook}/events")] {
        let request = Request::post(uri)
            .header("content-type", "text/plain")
            .body(Body::from(
                r#"{"endpoint":"https://evil.example","events":["email.sent"],"type":"email.sent","data":{}}"#,
            ))
            .unwrap();
        let status = app.clone().oneshot(request).await.unwrap().status();
        assert!(status.is_client_error(), "{status}");
    }
    let (_, webhooks) = call(&app, "GET", "/webhooks", None).await;
    assert_eq!(webhooks["data"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn every_event_can_be_sent_by_hand() {
    let (app, endpoint) = (postbox(), Endpoint::default());
    let (webhook, _) = add(&app, &endpoint.start().await, &["email.opened"]).await;
    let (_, examples) = call(&app, "GET", "/inbox/events", None).await;
    let examples = examples.as_object().unwrap();
    assert_eq!(examples.len(), 37);

    for (kind, data) in examples {
        let body = json!({ "type": kind, "data": data });
        let (status, _) = call(&app, "POST", &format!("/inbox/webhooks/{webhook}/events"), Some(body)).await;
        assert_eq!(status, StatusCode::OK);
    }
    for (message, (kind, data)) in endpoint.wait_for(37).await.iter().zip(examples) {
        assert_eq!(&message.event()["type"], kind);
        assert_eq!(&message.event()["data"], data);
    }

    let email = send(&app, json!("ada@example.com")).await;
    let uri = format!("/inbox/emails/{email}/events");
    let (_, sent) = call(&app, "POST", &uri, Some(json!({ "type": "email.opened" }))).await;
    assert_eq!(sent, json!({ "webhooks": 1 }));
    assert_eq!(endpoint.wait_for(38).await[37].event()["data"]["email_id"], email);
    let (status, _) = call(&app, "POST", &uri, Some(json!({ "type": "email.received" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
