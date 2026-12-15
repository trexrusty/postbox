use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use postbox::store::Store;
use postbox::{App, router};
use serde_json::{Value, json};
use tower::ServiceExt;

fn postbox() -> Router {
    router(App::new(Store::in_memory().unwrap()))
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> Response<Body> {
    let mut request = Request::builder().method(method).uri(uri);
    if body.is_some() {
        request = request
            .header("authorization", "Bearer re_test")
            .header("content-type", "application/json");
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));

    app.clone().oneshot(request.body(body).unwrap()).await.unwrap()
}

async fn bytes(response: Response<Body>) -> Vec<u8> {
    response.into_body().collect().await.unwrap().to_bytes().to_vec()
}

async fn text(response: Response<Body>) -> String {
    String::from_utf8(bytes(response).await).unwrap()
}

async fn json(response: Response<Body>) -> Value {
    serde_json::from_slice(&bytes(response).await).unwrap()
}

async fn send(app: &Router, email: Value) -> String {
    let response = call(app, "POST", "/emails", Some(email)).await;
    assert_eq!(response.status(), StatusCode::OK);

    json(response).await["id"].as_str().unwrap().to_owned()
}

fn email(subject: &str) -> Value {
    json!({ "from": "Shop <shop@example.com>", "to": "ada@example.com", "subject": subject, "html": "<p>Hello</p>" })
}

#[tokio::test]
async fn sent_emails_appear_unread_until_opened() {
    let app = postbox();
    send(&app, email("First")).await;
    let id = send(&app, email("Second")).await;

    let list = json(call(&app, "GET", "/inbox/emails", None).await).await;
    assert_eq!(list["total"], 2);
    assert_eq!(list["unread"], 2);
    assert_eq!(list["emails"][0]["subject"], "Second");
    assert_eq!(list["emails"][0]["recipients"], "ada@example.com");
    assert_eq!(list["emails"][0]["preview"], "Hello");

    let shown = json(call(&app, "GET", &format!("/inbox/emails/{id}"), None).await).await;
    assert_eq!(shown["request"]["from"], "Shop <shop@example.com>");
    let list = json(call(&app, "GET", "/inbox/emails", None).await).await;
    assert_eq!(list["unread"], 1);
}

/// PHP encodes empty headers as `[]` and sends `null` for a missing body.
#[tokio::test]
async fn accepts_what_laravel_for_php_sends() {
    let app = postbox();
    let id = send(
        &app,
        json!({
            "from": "\"Shop\" <shop@example.com>", "to": ["ada@example.com"], "cc": [], "bcc": ["boss@example.com"],
            "reply_to": [], "headers": [], "subject": "Hi", "html": null, "text": "Plain", "attachments": [],
        }),
    )
    .await;

    let shown = json(call(&app, "GET", &format!("/inbox/emails/{id}"), None).await).await;
    assert_eq!(shown["email"]["html"], Value::Null);
    assert_eq!(shown["email"]["text"], "Plain");
}

#[tokio::test]
async fn attachments_download_and_embedded_images_display() {
    let app = postbox();
    let mut message = email("Files");
    message["html"] =
        "<html><head><title>x</title></head><img src=\"cid:logo-dark\"><img src='cid:logo'></html>".into();
    message["attachments"] = json!([
        { "filename": "logo.png", "content": "bG9nbw==", "content_id": "logo" },
        { "filename": "dark.png", "content": { "type": "Buffer", "data": [1, 2] }, "content_id": "<logo-dark>" },
        { "filename": "née \"a\".ics", "content": "BEGIN:VCALENDAR", "content_type": "text/calendar" },
        { "path": "https://example.com/files/terms.pdf?v=1" },
    ]);
    let id = send(&app, message).await;

    let shown = json(call(&app, "GET", &format!("/inbox/emails/{id}"), None).await).await;
    let files = shown["email"]["attachments"].as_array().unwrap();
    let url = |index: usize| {
        format!(
            "/inbox/emails/{id}/attachments/{}",
            files[index]["id"].as_str().unwrap()
        )
    };
    assert_eq!(files[0]["content_type"], "image/png");
    assert_eq!(files[3]["filename"], "terms.pdf");
    assert_eq!(shown["request"]["attachments"][0]["content"], "(4 bytes)");

    assert_eq!(bytes(call(&app, "GET", &url(0), None).await).await, b"logo");
    assert_eq!(bytes(call(&app, "GET", &url(1), None).await).await, [1, 2]);
    let calendar = call(&app, "GET", &url(2), None).await;
    assert_eq!(
        calendar.headers()["content-disposition"],
        "attachment; filename*=UTF-8''n%C3%A9e%20%22a%22.ics"
    );
    assert_eq!(bytes(calendar).await, b"BEGIN:VCALENDAR");
    assert_eq!(call(&app, "GET", &url(3), None).await.status(), StatusCode::NOT_FOUND);

    let html = text(call(&app, "GET", &format!("/inbox/emails/{id}/html"), None).await).await;
    assert!(html.contains(&format!("src=\"{}\"", url(1))), "{html}");
    assert!(html.contains(&format!("src='{}'", url(0))), "{html}");
    assert!(html.starts_with("<html><head><base target=\"_blank\">"), "{html}");
}

#[tokio::test]
async fn email_html_cannot_run_scripts() {
    let app = postbox();
    let id = send(&app, email("Hostile")).await;

    let response = call(&app, "GET", &format!("/inbox/emails/{id}/html"), None).await;
    let policy = response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();

    assert!(policy.starts_with("sandbox "), "{policy}");
    assert!(
        !policy.contains("allow-scripts") && !policy.contains("allow-same-origin"),
        "{policy}"
    );
    assert!(
        policy.contains("default-src 'none'") && !policy.contains("script-src"),
        "{policy}"
    );
}

#[tokio::test]
async fn batches_are_stored_whole_or_not_at_all() {
    let app = postbox();

    let response = call(
        &app,
        "POST",
        "/emails/batch",
        Some(json!([email("One"), { "to": "x@example.com" }])),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json(call(&app, "GET", "/inbox/emails", None).await).await["total"], 0);

    let sent = json(call(&app, "POST", "/emails/batch", Some(json!([email("One"), email("Two")]))).await).await;
    assert_eq!(sent["data"].as_array().unwrap().len(), 2);
    assert_eq!(json(call(&app, "GET", "/inbox/emails", None).await).await["total"], 2);
}

#[tokio::test]
async fn mistakes_get_errors_shaped_like_resends() {
    let app = postbox();

    let request = Request::post("/emails")
        .body(Body::from(email("No key").to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(json(response).await["name"], "missing_api_key");

    let mut no_recipient = email("No recipient");
    no_recipient["to"] = json!([]);
    let error = json(call(&app, "POST", "/emails", Some(no_recipient)).await).await;
    assert_eq!(
        error,
        json!({ "statusCode": 422, "name": "missing_required_field", "message": "Missing `to` field." })
    );

    let response = call(&app, "GET", "/domains", None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        json(response).await["message"],
        "Postbox doesn't support GET /domains yet"
    );
}

#[tokio::test]
async fn search_matches_text_literally() {
    let app = postbox();
    send(&app, email("50% off")).await;
    send(&app, email("500 points")).await;

    let found = json(call(&app, "GET", "/inbox/emails?q=50%25", None).await).await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["emails"][0]["subject"], "50% off");
    let found = json(call(&app, "GET", "/inbox/emails?q=ADA%40example", None).await).await;
    assert_eq!(found["total"], 2);
}

#[tokio::test]
async fn emails_can_be_deleted_one_at_a_time_or_all_at_once() {
    let app = postbox();
    let id = send(&app, email("One")).await;
    send(&app, email("Two")).await;
    let uri = format!("/inbox/emails/{id}");

    assert_eq!(call(&app, "DELETE", &uri, None).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(call(&app, "DELETE", &uri, None).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(json(call(&app, "GET", "/inbox/emails", None).await).await["total"], 1);

    assert_eq!(
        call(&app, "DELETE", "/inbox/emails", None).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(json(call(&app, "GET", "/inbox/emails", None).await).await["total"], 0);
}
