use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use postbox::store::Store;
use postbox::{App, router};
use serde_json::{Value, json};
use tower::ServiceExt;

fn postbox() -> Router {
    router(App::new(Store::in_memory().unwrap()))
}

async fn fetch(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Bytes) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "postbox:8026")
        .header("authorization", "Bearer re_test")
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();

    (
        response.status(),
        response.into_body().collect().await.unwrap().to_bytes(),
    )
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (status, bytes) = fetch(app, method, uri, body).await;

    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn get(app: &Router, uri: &str) -> Value {
    let (status, answer) = call(app, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {answer}");

    answer
}

async fn create(app: &Router, uri: &str, body: Value) -> String {
    let (status, answer) = call(app, "POST", uri, Some(body)).await;
    assert!(status.is_success(), "{answer}");

    answer["id"].as_str().unwrap().to_owned()
}

fn draft(subject: &str) -> Value {
    json!({ "from": "Ada <ada@example.com>", "to": "Support <support@shop.test>, sales@shop.test",
        "cc": "grace@example.com", "subject": subject, "text": "Hello <there>\nAda" })
}

#[tokio::test]
async fn written_emails_reach_the_application() {
    let app = postbox();
    let hook = json!({ "endpoint": "http://localhost:1/hook", "events": ["email.received"] });
    let webhook = create(&app, "/webhooks", hook).await;
    let mut email = draft("Help");
    email["attachments"] = json!([{ "filename": "note é.txt", "content": "aGk=" }]);
    let (_, answer) = call(&app, "POST", "/inbox/received", Some(email)).await;
    assert_eq!(answer["webhooks"], 1);
    let id = answer["id"].as_str().unwrap();

    let events = get(&app, &format!("/webhooks/{webhook}/events")).await;
    let event = events["data"][0]["id"].as_str().unwrap();
    let event = get(&app, &format!("/webhooks/{webhook}/events/{event}")).await;
    let payload = event["payload"]
        .as_str()
        .map_or(event["payload"].clone(), |text| serde_json::from_str(text).unwrap());
    assert_eq!(payload["type"], "email.received");
    let data = &payload["data"];
    assert_eq!(data["email_id"], id);
    assert_eq!(data["from"], "ada@example.com");
    assert_eq!(data["to"], json!(["support@shop.test", "sales@shop.test"]));
    assert_eq!(data["attachments"][0]["filename"], "note é.txt");
    assert!(data["attachments"][0].get("size").is_none());

    let received = get(&app, &format!("/emails/receiving/{id}")).await;
    assert_eq!(received["object"], "email");
    assert_eq!(received["from"], "ada@example.com");
    assert_eq!(received["cc"], json!(["grace@example.com"]));
    assert_eq!(received["headers"]["from"], "Ada <ada@example.com>");
    assert_eq!(received["headers"]["message-id"], received["message_id"]);
    assert_eq!(received["message_id"], data["message_id"]);
    assert_eq!(received["text"], "Hello <there>\nAda");
    assert!(received["html"].as_str().unwrap().contains("Hello &lt;there&gt;<br>"));
    assert_eq!(received["attachments"][0]["size"], 2);

    let files = get(&app, &format!("/emails/receiving/{id}/attachments")).await;
    let file = &files["data"][0];
    let one = get(
        &app,
        &format!("/emails/receiving/{id}/attachments/{}", file["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(one["object"], "attachment");
    assert_eq!(one["download_url"], file["download_url"]);
    let path = file["download_url"]
        .as_str()
        .unwrap()
        .strip_prefix("http://postbox:8026")
        .unwrap();
    assert_eq!(fetch(&app, "GET", path, None).await.1, "hi");

    let path = received["raw"]["download_url"]
        .as_str()
        .unwrap()
        .strip_prefix("http://postbox:8026")
        .unwrap();
    let raw = String::from_utf8(fetch(&app, "GET", path, None).await.1.to_vec()).unwrap();
    assert!(
        raw.contains("Subject: Help\r\n") && raw.contains(received["message_id"].as_str().unwrap()),
        "{raw}"
    );
}

#[tokio::test]
async fn replies_quote_the_original_and_keep_the_conversation_together() {
    let app = postbox();
    let sent = create(
        &app,
        "/emails",
        json!({ "from": "Shop <shop@shop.test>", "to": "ada@example.com",
        "subject": "Order", "html": "<html><head><style>p{}</style></head><body><p>On its way</p></body></html>" }),
    )
    .await;
    let mut reply = draft("Re: Order");
    reply["in_reply_to"] = json!(sent);
    let reply = create(&app, "/inbox/received", reply).await;

    let received = get(&app, &format!("/emails/receiving/{reply}")).await;
    let original = format!("<{sent}@postbox.local>");
    assert_eq!(received["headers"]["in-reply-to"], original);
    assert_eq!(received["headers"]["references"], original);
    let text = received["text"].as_str().unwrap();
    assert!(text.contains("Shop <shop@shop.test> wrote:\n> On its way"), "{text}");
    let html = received["html"].as_str().unwrap();
    assert!(
        html.contains("><p>On its way</p></blockquote>") && !html.contains("<style>"),
        "{html}"
    );

    // The application answers with the header Resend's documentation says to use...
    let answer = create(
        &app,
        "/emails",
        json!({ "from": "shop@shop.test", "to": "ada@example.com", "subject": "Re: Order",
        "text": "Thanks", "headers": { "In-Reply-To": received["message_id"] } }),
    )
    .await;
    create(
        &app,
        "/emails",
        json!({ "from": "shop@shop.test", "to": "ada@example.com", "subject": "Re: Order",
        "text": "Not a reply" }),
    )
    .await;
    let opened = get(&app, &format!("/inbox/emails/{answer}")).await;
    let ids: Vec<&str> = opened["conversation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [&sent, &reply, &answer]);

    let mut again = draft("Re: Order");
    again["in_reply_to"] = json!(answer);
    let again = create(&app, "/inbox/received", again).await;
    let received = get(&app, &format!("/emails/receiving/{again}")).await;
    let references = received["headers"]["references"].as_str().unwrap();
    assert!(
        references.ends_with(&format!("<{answer}@postbox.local>")) && references.contains(&reply),
        "{references}"
    );
}

#[tokio::test]
async fn received_emails_are_listed_apart_from_sent_ones() {
    let app = postbox();
    let sent = create(
        &app,
        "/emails",
        json!({ "from": "a@b.c", "to": "d@e.f", "subject": "Sent", "text": "x" }),
    )
    .await;
    let first = create(&app, "/inbox/received", draft("First")).await;
    let mut other = draft("Second");
    other["to"] = json!("other@shop.test");
    let second = create(&app, "/inbox/received", other).await;

    let subjects = |list: &Value, key: &str| -> Vec<String> {
        list[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| it["subject"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        subjects(&get(&app, "/inbox/emails?received=false").await, "emails"),
        ["Sent"]
    );
    let received = get(&app, "/inbox/emails?received=true").await;
    assert_eq!(subjects(&received, "emails"), ["Second", "First"]);
    assert_eq!(received["unread"], 1);

    let page = get(&app, "/emails/receiving?limit=1").await;
    assert_eq!(
        (subjects(&page, "data"), &page["has_more"]),
        (vec!["Second".to_owned()], &json!(true))
    );
    let page = get(&app, &format!("/emails/receiving?limit=1&after={second}")).await;
    assert_eq!(
        (subjects(&page, "data"), &page["has_more"]),
        (vec!["First".to_owned()], &json!(false))
    );
    let filtered = get(&app, "/emails/receiving?to=nobody@shop.test,sales@shop.test").await;
    assert_eq!(filtered["data"][0]["id"], json!(first));
    assert_eq!(filtered["data"].as_array().unwrap().len(), 1);

    let today = jiff::Timestamp::now().strftime("%Y-%m-%d").to_string();
    for (query, count) in [
        (format!("start_date={today}&end_date={today}"), 2),
        (format!("start_date={today}T00:00:00%2B00:00"), 2),
        ("end_date=2020-01-01".to_owned(), 0),
        ("start_date=2999-01-01T10:00:00Z".to_owned(), 0),
    ] {
        let found = get(&app, &format!("/emails/receiving?{query}")).await;
        assert_eq!(found["data"].as_array().unwrap().len(), count, "{query}");
    }

    let (status, _) = call(&app, "GET", &format!("/emails/receiving/{sent}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for query in ["start_date=soon", "limit=0", &format!("after={sent}")] {
        let (status, _) = call(&app, "GET", &format!("/emails/receiving?{query}"), None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
    }
}

#[tokio::test]
async fn mistakes_in_a_draft_are_explained() {
    let app = postbox();
    for (field, value, message) in [
        ("from", "ada", "`ada` isn't an email address."),
        ("from", "", "Say who the email is from, with one address."),
        ("to", " ", "Say who the email is to."),
        ("in_reply_to", "gone", "The email you're replying to was deleted."),
    ] {
        let mut email = draft("Help");
        email[field] = json!(value);
        let (status, answer) = call(&app, "POST", "/inbox/received", Some(email)).await;
        assert!(status.is_client_error());
        assert_eq!(answer["message"], message);
    }
    assert_eq!(get(&app, "/inbox/emails").await["total"], 0);
}
