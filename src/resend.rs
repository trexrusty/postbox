//! The part of Resend's API that applications send email with.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::events::{SentEmail, mentioned};
use crate::store::{NewAttachment, NewEmail};
use crate::{App, Failure};

/// Resend accepts 40 MB of attachments, which base64 makes a third larger.
pub(crate) const MAX_BODY: usize = 60 * 1024 * 1024;
const MAX_BATCH: usize = 100;

pub fn routes() -> Router<App> {
    Router::new()
        .route("/emails", post(send))
        .route("/emails/batch", post(send_batch))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

/// An error in the shape Resend's SDKs expect.
pub fn error(status: StatusCode, name: &str, message: impl Into<String>) -> Response {
    let body = json!({ "statusCode": status.as_u16(), "name": name, "message": message.into() });

    (status, Json(body)).into_response()
}

pub async fn unsupported(method: Method, uri: Uri) -> Response {
    error(
        StatusCode::NOT_FOUND,
        "not_found",
        format!("Postbox doesn't support {method} {} yet", uri.path()),
    )
}

async fn send(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let email = match authorize(&headers).and_then(|()| parse(&body)).and_then(capture) {
        Ok(email) => email,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let ids = store(&app, &[email])?;

    Ok(Json(json!({ "id": ids[0] })).into_response())
}

async fn send_batch(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Result<Response, Failure> {
    let emails = authorize(&headers)
        .and_then(|()| parse::<Vec<Value>>(&body))
        .and_then(|requests| {
            if requests.is_empty() || requests.len() > MAX_BATCH {
                return Err(Rejection::invalid(format!(
                    "A batch must have between 1 and {MAX_BATCH} emails."
                )));
            }

            requests.into_iter().map(capture).collect::<Result<Vec<_>, _>>()
        });
    let emails = match emails {
        Ok(emails) => emails,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let ids = store(&app, &emails)?;

    let data: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();

    Ok(Json(json!({ "data": data })).into_response())
}

fn store(app: &App, emails: &[NewEmail]) -> Result<Vec<String>, Failure> {
    let ids = app.store().add(emails)?;
    let created_at = jiff::Timestamp::now();
    let mut events = Vec::new();

    for (id, email) in ids.iter().zip(emails) {
        let request = &serde_json::from_str(&email.request)?;
        events.extend(
            SentEmail {
                id,
                created_at,
                request,
            }
            .events(),
        );
    }
    app.publish(&events)?;
    app.changed();

    Ok(ids)
}

pub(crate) struct Rejection {
    status: StatusCode,
    name: &'static str,
    message: String,
}

impl Rejection {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            name: "validation_error",
            message: message.into(),
        }
    }

    pub(crate) fn missing(fields: &str) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            name: "missing_required_field",
            message: format!("Missing {fields} field."),
        }
    }
}

impl IntoResponse for Rejection {
    fn into_response(self) -> Response {
        error(self.status, self.name, self.message)
    }
}

/// Any key is accepted, but a missing one is a mistake the real API would reject.
pub(crate) fn authorize(headers: &HeaderMap) -> Result<(), Rejection> {
    let key = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, key)| scheme.eq_ignore_ascii_case("bearer") && !key.trim().is_empty());

    key.map(|_| ()).ok_or_else(|| Rejection {
        status: StatusCode::UNAUTHORIZED,
        name: "missing_api_key",
        message: "Missing API key in the authorization header. Include `Authorization: Bearer YOUR_API_KEY`.".into(),
    })
}

pub(crate) fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Rejection> {
    serde_json::from_slice(body).map_err(|error| Rejection::invalid(format!("Invalid JSON: {error}")))
}

#[derive(Deserialize)]
struct Request {
    from: Option<String>,
    #[serde(default, deserialize_with = "addresses")]
    to: Vec<String>,
    #[serde(default, deserialize_with = "addresses")]
    cc: Vec<String>,
    #[serde(default, deserialize_with = "addresses")]
    bcc: Vec<String>,
    subject: Option<String>,
    html: Option<String>,
    text: Option<String>,
    template: Option<Value>,
    attachments: Option<Vec<File>>,
}

#[derive(Deserialize)]
struct File {
    filename: Option<String>,
    content: Option<Content>,
    content_type: Option<String>,
    content_id: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    /// A Node.js `Buffer` passed through `JSON.stringify`.
    Buffer {
        data: Vec<u8>,
    },
}

/// One address or a list of them; `null` means none.
fn addresses<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Addresses {
        One(String),
        Many(Vec<String>),
    }

    Ok(match Option::deserialize(deserializer)? {
        None => Vec::new(),
        Some(Addresses::One(address)) => vec![address],
        Some(Addresses::Many(addresses)) => addresses,
    })
}

fn capture(mut raw: Value) -> Result<NewEmail, Rejection> {
    let request = Request::deserialize(&raw).map_err(|error| Rejection::invalid(format!("Invalid email: {error}")))?;
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.is_empty());

    if request.to.is_empty() {
        return Err(Rejection::missing("`to`"));
    }
    // A template may supply everything else...
    if request.template.is_none() {
        if !filled(&request.from) {
            return Err(Rejection::missing("`from`"));
        }
        if !filled(&request.subject) {
            return Err(Rejection::missing("`subject`"));
        }
        if !filled(&request.html) && !filled(&request.text) {
            return Err(Rejection::missing("`html` or `text`"));
        }
    }

    let attachments: Vec<NewAttachment> = request.attachments.into_iter().flatten().map(attachment).collect();
    if let Some(files) = raw.get_mut("attachments").and_then(Value::as_array_mut) {
        for (file, stored) in files.iter_mut().zip(&attachments) {
            if let Some(content) = file.get_mut("content") {
                *content = format!("({} bytes)", stored.content.len()).into();
            }
        }
    }

    let header = |wanted: &str| {
        let headers = raw.get("headers")?.as_object()?;
        let (_, value) = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case(wanted))?;
        value.as_str()
    };
    let references = references(header("in-reply-to"), header("references"));

    let preview = match (&request.text, &request.html) {
        (Some(text), _) if !text.trim().is_empty() => snippet(text),
        (_, Some(html)) => snippet(&visible_text(html)),
        _ => String::new(),
    };

    Ok(NewEmail {
        sender: request.from.unwrap_or_default(),
        recipients: [request.to, request.cc, request.bcc].concat(),
        subject: request.subject.unwrap_or_default(),
        preview,
        html: request.html.filter(|html| !html.is_empty()),
        text: request.text.filter(|text| !text.is_empty()),
        request: raw.to_string(),
        received: false,
        references,
        attachments,
    })
}

fn attachment(file: File) -> NewAttachment {
    let url = if file.content.is_none() {
        file.path.clone()
    } else {
        None
    };
    let content = match file.content {
        Some(Content::Buffer { data }) => data,
        Some(Content::Text(text)) => {
            let compact: String = text.split_whitespace().collect();

            // Laravel for PHP sends calendar invites as plain text rather than base64...
            STANDARD.decode(compact).unwrap_or_else(|_| text.into_bytes())
        }
        None => Vec::new(),
    };
    let name_in_url = || {
        let path = file.path.as_deref()?.split(['?', '#']).next()?;
        path.rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    let filename = file
        .filename
        .filter(|name| !name.is_empty())
        .or_else(name_in_url)
        .unwrap_or_else(|| "attachment".to_owned());

    NewAttachment {
        content_type: file
            .content_type
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| mime_guess::from_path(&filename).first_or_octet_stream().to_string()),
        content_id: file
            .content_id
            .map(|id| id.trim_matches(['<', '>']).to_owned())
            .filter(|id| !id.is_empty()),
        url,
        filename,
        content,
    }
}

/// The emails that these headers say an email answers, closest first.
pub(crate) fn references(in_reply_to: Option<&str>, references: Option<&str>) -> Vec<String> {
    let direct = in_reply_to.into_iter().flat_map(mentioned);
    let earlier = references.into_iter().flat_map(|header| mentioned(header).rev());

    direct.chain(earlier).map(str::to_owned).collect()
}

pub(crate) fn snippet(text: &str) -> String {
    let mut snippet = String::new();

    for word in text.split_whitespace() {
        if snippet.chars().count() > 140 {
            break;
        }
        if !snippet.is_empty() {
            snippet.push(' ');
        }
        snippet.push_str(word);
    }

    snippet.chars().take(160).collect()
}

/// The words of an HTML email, roughly, with each block on a line of its own.
pub(crate) fn visible_text(html: &str) -> String {
    const INLINE: [&str; 13] = [
        "a", "abbr", "b", "code", "em", "font", "i", "mark", "s", "small", "span", "strong", "u",
    ];
    let mut text = String::new();
    let mut rest = html;

    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        rest = &rest[start..];

        let hidden = ["style", "script", "title"].into_iter().find(|tag| {
            rest.get(1..=tag.len())
                .is_some_and(|name| name.eq_ignore_ascii_case(tag))
        });
        let end = if let Some(tag) = hidden {
            let closing = format!("</{tag}");
            rest.to_ascii_lowercase()
                .find(&closing)
                .map(|at| at + closing.len())
                .and_then(|at| rest[at..].find('>').map(|end| at + end + 1))
        } else if rest.starts_with("<!--") {
            rest.find("-->").map(|at| at + 3)
        } else {
            rest.find('>').map(|at| at + 1)
        };
        let name: String = rest[1..]
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        let is_inline = INLINE.iter().any(|tag| name.eq_ignore_ascii_case(tag)) || rest.starts_with("<!--");
        if !is_inline {
            text.push('\n');
        }
        rest = end.map_or("", |end| &rest[end..]);
    }
    text.push_str(rest);

    [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&zwnj;", ""),
        ("&amp;", "&"),
    ]
    .into_iter()
    .fold(text, |text, (entity, character)| text.replace(entity, character))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_skip_markup_styles_and_comments() {
        let html = "<html><head><title>No</title><STYLE>p { color: red }</STYLE></head>\
                    <body><!-- hidden > --><p>Fish &amp; chips</p><p>for £5 <b>today</b>!</p></body>";

        assert_eq!(snippet(&visible_text(html)), "Fish & chips for £5 today!");
        assert_eq!(snippet(&visible_text("broken <a href='")), "broken");
    }
}
