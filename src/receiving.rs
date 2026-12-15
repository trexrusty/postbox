//! Emails for the application to receive: writing them, and the part of Resend's API that reads them.

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use mail_builder::MessageBuilder;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::address::Address;
use crate::events::{Event, message_id, timestamp};
use crate::resend::{MAX_BODY, Rejection, authorize, references, snippet, visible_text};
use crate::store::{Attachment, Cursor, Email, NewAttachment, NewEmail, Paged, ReceivedFilter};
use crate::webhooks::{Paging, list, missing, object};
use crate::{App, Failure};

type Answer = Result<Response, Failure>;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/inbox/received", post(receive).layer(DefaultBodyLimit::max(MAX_BODY)))
        .route("/inbox/emails/{email}/raw", get(raw))
        .route("/emails/receiving", get(index))
        .route("/emails/receiving/{email}", get(show))
        .route("/emails/receiving/{email}/attachments", get(attachments))
        .route("/emails/receiving/{email}/attachments/{attachment}", get(attachment))
}

/// An email as someone writes it in the inbox page.
#[derive(Deserialize)]
struct Draft {
    from: String,
    to: String,
    #[serde(default)]
    cc: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    text: String,
    /// The ID of the email this one answers, which is quoted below the text.
    in_reply_to: Option<String>,
    #[serde(default)]
    attachments: Vec<File>,
}

#[derive(Deserialize)]
struct File {
    filename: String,
    #[serde(default)]
    content_type: String,
    /// In base64.
    content: String,
}

// `Json` insists on a JSON content type, which keeps other websites from posting here...
async fn receive(State(app): State<App>, Json(draft): Json<Draft>) -> Answer {
    let original = match &draft.in_reply_to {
        None => None,
        Some(id) => match app.store().find(id)? {
            Some(email) => Some(email),
            None => return Ok(Rejection::invalid("The email you're replying to was deleted.").into_response()),
        },
    };
    let email = match write(draft, original.as_ref())? {
        Ok(email) => email,
        Err(rejection) => return Ok(rejection.into_response()),
    };

    let (id, email) = {
        let mut store = app.store();
        let id = store.add(&[email])?.remove(0);
        let email = store.find(&id)?.ok_or("the email was just stored")?;
        (id, email)
    };
    let webhooks = app.publish(&[event(&email)?])?;
    app.changed();

    Ok(Json(json!({ "id": id, "webhooks": webhooks })).into_response())
}

fn write(draft: Draft, original: Option<&Email>) -> Result<Result<NewEmail, Rejection>, Failure> {
    let invalid = |part: String| Rejection::invalid(format!("`{part}` isn't an email address."));
    let addresses = || -> Result<_, Rejection> {
        let mut from = Address::parse_list(&draft.from).map_err(invalid)?;
        if from.len() != 1 {
            return Err(Rejection::invalid("Say who the email is from, with one address."));
        }
        let to = Address::parse_list(&draft.to).map_err(invalid)?;
        if to.is_empty() {
            return Err(Rejection::invalid("Say who the email is to."));
        }

        Ok((from.remove(0), to, Address::parse_list(&draft.cc).map_err(invalid)?))
    };
    let (from, to, cc) = match addresses() {
        Ok(addresses) => addresses,
        Err(rejection) => return Ok(Err(rejection)),
    };

    let mut files = Vec::with_capacity(draft.attachments.len());
    for file in draft.attachments {
        let Ok(content) = STANDARD.decode(&file.content) else {
            return Ok(Err(Rejection::invalid(format!(
                "The content of `{}` isn't valid base64.",
                file.filename
            ))));
        };
        files.push(NewAttachment {
            content_type: if file.content_type.is_empty() {
                mime_guess::from_path(&file.filename)
                    .first_or_octet_stream()
                    .to_string()
            } else {
                file.content_type
            },
            filename: file.filename,
            content_id: None,
            url: None,
            content,
        });
    }

    let joined = |addresses: &[Address]| addresses.iter().map(Address::to_string).collect::<Vec<_>>().join(", ");
    let bare = |addresses: &[Address]| addresses.iter().map(|it| it.email.clone()).collect::<Vec<_>>();
    let subject = draft.subject.split_whitespace().collect::<Vec<_>>().join(" ");

    let mut headers = Map::new();
    headers.insert("from".into(), from.to_string().into());
    headers.insert("to".into(), joined(&to).into());
    if !cc.is_empty() {
        headers.insert("cc".into(), joined(&cc).into());
    }
    headers.insert("subject".into(), subject.clone().into());

    let message = draft.text.replace("\r\n", "\n");
    let mut text = message.clone();
    let mut html = format!("<div dir=\"ltr\">{}</div>", escape(&message).replace('\n', "<br>\n"));
    let mut answers = Vec::new();

    if let Some(original) = original {
        let request: Value = serde_json::from_str(&original.request)?;
        let direct = message_id(&original.id);
        let chain = match earlier(&request) {
            Some(earlier) => format!("{earlier} {direct}"),
            None => direct.clone(),
        };
        answers = references(Some(&direct), Some(&chain));
        headers.insert("in-reply-to".into(), direct.into());
        headers.insert("references".into(), chain.into());

        let sent_at = original
            .created_at
            .parse::<Timestamp>()?
            .to_zoned_datetime(TimeZone::system());
        let introduction = format!(
            "On {}, {} wrote:",
            sent_at.strftime("%-d %B %Y at %H:%M"),
            request["from"].as_str().unwrap_or("someone")
        );
        let quoted = readable(original);
        let lines: Vec<String> = quoted
            .lines()
            .map(|line| format!("> {line}").trim_end().to_owned())
            .collect();
        text = format!("{message}\n\n{introduction}\n{}", lines.join("\n"));

        let quoted = match &original.html {
            Some(html) => body(html).to_owned(),
            None => escape(&quoted).replace('\n', "<br>\n"),
        };
        html += &format!(
            "<br>\n<div class=\"gmail_quote\"><div dir=\"ltr\">{}<br></div>\n<blockquote class=\"gmail_quote\" \
             style=\"margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex\">{quoted}</blockquote></div>",
            escape(&introduction)
        );
    }

    Ok(Ok(NewEmail {
        sender: from.to_string(),
        recipients: to.iter().chain(&cc).map(Address::to_string).collect(),
        subject,
        preview: snippet(&message),
        html: Some(html),
        text: Some(text),
        request: json!({ "from": from.to_string(), "to": bare(&to), "cc": bare(&cc), "headers": headers }).to_string(),
        received: true,
        references: answers,
        attachments: files,
    }))
}

/// The `References` an email was sent or received with.
fn earlier(request: &Value) -> Option<&str> {
    let headers = request["headers"].as_object()?;
    let find = |wanted: &str| headers.iter().find(|(name, _)| name.eq_ignore_ascii_case(wanted));

    find("references").or_else(|| find("in-reply-to"))?.1.as_str()
}

/// The email as plain text, for quoting.
fn readable(email: &Email) -> String {
    if let Some(text) = &email.text {
        return text.trim_end().replace("\r\n", "\n");
    }
    let text = visible_text(email.html.as_deref().unwrap_or_default());
    let lines = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "));

    lines.filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

/// What is inside `<body>`, or all of it when there is no such tag.
fn body(html: &str) -> &str {
    let lower = html.to_ascii_lowercase();
    let start = lower
        .find("<body")
        .and_then(|at| Some(at + lower[at..].find('>')? + 1))
        .unwrap_or(0);
    let end = lower.rfind("</body").filter(|end| *end >= start).unwrap_or(html.len());

    &html[start..end]
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The event that tells the application about an email it received.
pub fn event(email: &Email) -> Result<Event, Failure> {
    let mut data = summary(email)?;
    let id = data.shift_remove("id");
    data.shift_remove("reply_to");
    let files = data.get_mut("attachments").and_then(Value::as_array_mut);
    for file in files.into_iter().flatten().filter_map(Value::as_object_mut) {
        file.shift_remove("size");
    }

    let mut described = Map::new();
    described.insert("email_id".into(), id.into());
    described.append(&mut data);

    Ok(Event::new("email.received", &described.into()))
}

/// What Resend's list of received emails says about each one.
fn summary(email: &Email) -> Result<Map<String, Value>, Failure> {
    let request: Value = serde_json::from_str(&email.request)?;
    let from = request["from"].as_str().unwrap_or_default();
    let files: Vec<Value> = email.attachments.iter().map(file).collect();

    let summary = json!({
        "id": email.id,
        "to": request["to"],
        // The name is only in the headers, as in Resend...
        "from": Address::parse(from).map_or_else(|| from.to_owned(), |address| address.email),
        "created_at": timestamp(email.created_at.parse()?),
        "subject": email.subject,
        "bcc": [],
        "cc": request["cc"],
        "reply_to": [],
        "received_for": request["to"],
        "message_id": message_id(&email.id),
        "attachments": files,
    });

    Ok(serde_json::from_value(summary)?)
}

fn file(file: &Attachment) -> Value {
    json!({
        "id": file.id,
        "filename": file.filename,
        "content_type": file.content_type,
        "content_disposition": "attachment",
        "content_id": file.content_id,
        "size": file.size,
    })
}

/// A received email as Resend's API returns it.
pub fn describe(email: &Email, caller: &HeaderMap) -> Result<Value, Failure> {
    let request: Value = serde_json::from_str(&email.request)?;
    let sent_at: Timestamp = email.created_at.parse()?;

    let mut headers = request["headers"].as_object().cloned().unwrap_or_default();
    headers.insert("message-id".into(), message_id(&email.id).into());
    headers.insert(
        "date".into(),
        sent_at.strftime("%a, %d %b %Y %H:%M:%S +0000").to_string().into(),
    );
    headers.insert("mime-version".into(), "1.0".into());

    let mut described = json!({ "object": "email" });
    let fields = described.as_object_mut().ok_or("an object")?;
    fields.append(&mut summary(email)?);
    fields.insert("html".into(), email.html.clone().into());
    fields.insert("html_format".into(), "data_uri".into());
    fields.insert("text".into(), email.text.clone().into());
    fields.insert("headers".into(), headers.into());
    fields.insert(
        "authentication".into(),
        json!({ "spf": "pass", "dkim": "pass", "dmarc": "pass" }),
    );
    fields.insert("raw".into(), link(caller, &format!("{}/raw", email.id)));

    Ok(described)
}

/// Where to download something, at the address the application reached Postbox on.
fn link(caller: &HeaderMap, path: &str) -> Value {
    let host = caller
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or("localhost:8026");

    json!({
        "download_url": format!("http://{host}/inbox/emails/{path}"),
        "expires_at": timestamp(Timestamp::now() + 1.hour()),
    })
}

#[derive(Deserialize)]
struct Filter {
    to: Option<String>,
    start_date: Option<String>,
    end_date: Option<String>,
}

impl Filter {
    fn read(self) -> Result<ReceivedFilter, Rejection> {
        let to = self.to.map(|to| {
            to.split(',')
                .map(|address| address.trim().to_owned())
                .filter(|address| !address.is_empty())
                .collect::<Vec<_>>()
        });
        if to.as_ref().is_some_and(|to| to.len() > 20) {
            return Err(Rejection::invalid("The `to` parameter accepts up to 20 addresses."));
        }

        Ok(ReceivedFilter {
            to,
            from: self
                .start_date
                .map(|date| boundary("start_date", &date, false))
                .transpose()?,
            until: self
                .end_date
                .map(|date| boundary("end_date", &date, true))
                .transpose()?,
        })
    }
}

/// The start of a date or time, or the first second after it.
fn boundary(name: &str, text: &str, is_end: bool) -> Result<String, Rejection> {
    let parse = || -> Result<Timestamp, jiff::Error> {
        if let Ok(time) = text.parse::<Timestamp>() {
            return if is_end { time.checked_add(1.second()) } else { Ok(time) };
        }
        // Without an offset it's UTC. `Date` would ignore a time of day, so try that first...
        if text.contains(['T', ' ']) {
            let time = text
                .parse::<jiff::civil::DateTime>()?
                .to_zoned_datetime(TimeZone::UTC)?
                .timestamp();
            return if is_end { time.checked_add(1.second()) } else { Ok(time) };
        }
        let date: Date = text.parse()?;
        let date = if is_end { date.tomorrow()? } else { date };

        Ok(date.to_zoned_datetime(TimeZone::UTC)?.timestamp())
    };

    parse()
        .map(|time| time.strftime("%Y-%m-%dT%H:%M:%S").to_string())
        .map_err(|_| {
            Rejection::invalid(format!(
                "The `{name}` must be a date such as `2026-09-01`, or an ISO 8601 timestamp."
            ))
        })
}

async fn index(
    State(app): State<App>,
    headers: HeaderMap,
    Query(paging): Query<Paging>,
    Query(filter): Query<Filter>,
) -> Answer {
    let query = authorize(&headers).and_then(|()| Ok((filter.read()?, paging.page()?)));
    let (filter, page) = match query {
        Ok(query) => query,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let Some(found) = app.store().received(&filter, &page)? else {
        return Ok(list::<Value>(None));
    };
    let data = found.data.iter().map(summary).collect::<Result<Vec<_>, _>>()?;

    Ok(list(Some(Paged {
        has_more: found.has_more,
        data,
    })))
}

/// A received email, or the answer to give when there isn't one.
fn find(app: &App, headers: &HeaderMap, id: &str) -> Result<Result<Email, Response>, Failure> {
    if let Err(rejection) = authorize(headers) {
        return Ok(Err(rejection.into_response()));
    }

    Ok(app
        .store()
        .find(id)?
        .filter(|email| email.received)
        .ok_or_else(|| missing("Email")))
}

#[derive(Deserialize)]
struct Format {
    html_format: Option<String>,
}

async fn show(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(Format { html_format }): Query<Format>,
) -> Answer {
    let email = match find(&app, &headers, &id)? {
        Ok(email) => email,
        Err(answer) => return Ok(answer),
    };
    let mut described = describe(&email, &headers)?;
    match html_format.as_deref() {
        None | Some("data_uri") => {}
        // Nothing written in Postbox has embedded images, so the HTML is the same...
        Some("cid") => described["html_format"] = "cid".into(),
        Some(_) => return Ok(Rejection::invalid("The `html_format` must be `data_uri` or `cid`.").into_response()),
    }

    Ok(Json(described).into_response())
}

/// An attachment with its download link.
fn downloadable(email: &Email, attachment: &Attachment, caller: &HeaderMap) -> Value {
    let mut described = file(attachment);
    let link = link(caller, &format!("{}/attachments/{}", email.id, attachment.id));
    described["download_url"] = link["download_url"].clone();
    described["expires_at"] = link["expires_at"].clone();

    described
}

async fn attachments(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(paging): Query<Paging>,
) -> Answer {
    let email = match find(&app, &headers, &id)? {
        Ok(email) => email,
        Err(answer) => return Ok(answer),
    };
    let page = match paging.page() {
        Ok(page) => page,
        Err(rejection) => return Ok(rejection.into_response()),
    };

    let files = &email.attachments;
    let position = |id: &str| files.iter().position(|file| file.id == id);
    let (found, has_more) = match &page.cursor {
        Cursor::Start => (&files[..files.len().min(page.limit)], files.len() > page.limit),
        Cursor::After(id) => match position(id) {
            None => return Ok(list::<Value>(None)),
            Some(at) => {
                let rest = &files[at + 1..];
                (&rest[..rest.len().min(page.limit)], rest.len() > page.limit)
            }
        },
        Cursor::Before(id) => match position(id) {
            None => return Ok(list::<Value>(None)),
            Some(at) => (&files[at.saturating_sub(page.limit)..at], at > page.limit),
        },
    };

    Ok(list(Some(Paged {
        has_more,
        data: found.iter().map(|file| downloadable(&email, file, &headers)).collect(),
    })))
}

async fn attachment(State(app): State<App>, headers: HeaderMap, Path((email, id)): Path<(String, String)>) -> Answer {
    let email = match find(&app, &headers, &email)? {
        Ok(email) => email,
        Err(answer) => return Ok(answer),
    };
    let Some(file) = email.attachments.iter().find(|file| file.id == id) else {
        return Ok(missing("Attachment"));
    };

    Ok(object("attachment", &downloadable(&email, file, &headers)))
}

/// The whole email in the format mail servers exchange.
async fn raw(State(app): State<App>, Path(id): Path<String>) -> Answer {
    let store = app.store();
    let Some(email) = store.find(&id)?.filter(|email| email.received) else {
        return Ok(missing("Email"));
    };
    let request: Value = serde_json::from_str(&email.request)?;
    let header = |name: &str| request["headers"][name].as_str().unwrap_or_default();
    let addresses = |name: &str| -> Vec<mail_builder::headers::address::Address> {
        Address::parse_list(header(name))
            .unwrap_or_default()
            .into_iter()
            .map(|it| mail_builder::headers::address::Address::new_address(it.name, it.email))
            .collect()
    };
    let ids = |name: &str| -> Vec<String> {
        header(name)
            .split_whitespace()
            .map(|id| id.trim_matches(['<', '>']).to_owned())
            .collect()
    };

    let mut message = MessageBuilder::new()
        .message_id(message_id(&email.id).trim_matches(['<', '>']).to_owned())
        .date(email.created_at.parse::<Timestamp>()?.as_second())
        .from(addresses("from"))
        .to(addresses("to"))
        .subject(email.subject.clone())
        .text_body(email.text.clone().unwrap_or_default())
        .html_body(email.html.clone().unwrap_or_default());
    if !header("cc").is_empty() {
        message = message.cc(addresses("cc"));
    }
    if !header("in-reply-to").is_empty() {
        message = message.in_reply_to(ids("in-reply-to")).references(ids("references"));
    }
    for file in &email.attachments {
        if let Some(file) = store.file(&email.id, &file.id)? {
            message = message.attachment(file.content_type, file.filename, file.content);
        }
    }

    let headers = [
        (header::CONTENT_TYPE, "message/rfc822"),
        (header::CONTENT_DISPOSITION, "attachment; filename=\"email.eml\""),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ];

    Ok((StatusCode::OK, headers, message.write_to_vec()?).into_response())
}
