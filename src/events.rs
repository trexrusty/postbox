//! The events Resend sends to webhooks, and which of them sending an email causes.

use std::sync::LazyLock;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

/// An example of every event's `data`, from Resend's documentation.
pub static EXAMPLES: LazyLock<Map<String, Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("events.json")).expect("events.json is valid"));

const MESSAGE_HOST: &str = "postbox.local";

pub struct Event {
    pub kind: String,
    pub payload: String,
}

impl Event {
    pub fn new(kind: &str, data: &Value) -> Self {
        let payload = json!({ "type": kind, "created_at": timestamp(Timestamp::now()), "data": data });

        Self {
            kind: kind.to_owned(),
            payload: payload.to_string(),
        }
    }
}

/// A sent email, as its events describe it.
pub struct SentEmail<'a> {
    pub id: &'a str,
    pub created_at: Timestamp,
    /// What the application asked Resend to send.
    pub request: &'a Value,
}

impl SentEmail<'_> {
    fn recipients(&self) -> Vec<String> {
        match &self.request["to"] {
            Value::String(address) => vec![address.clone()],
            Value::Array(addresses) => addresses.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            _ => Vec::new(),
        }
    }

    /// The events Resend would send for this email. Its test addresses, such as `bounced@resend.dev`,
    /// behave as they do there, and everything else is delivered.
    pub fn events(&self) -> Vec<Event> {
        let all = self.recipients();
        let [mut delivered, mut bounced, mut complained, mut suppressed] = [const { Vec::new() }; 4];
        for address in all.iter().cloned() {
            match test_address(&address).as_deref() {
                Some("bounced") => bounced.push(address),
                Some("suppressed") => suppressed.push(address),
                Some("complained") => {
                    delivered.push(address.clone());
                    complained.push(address);
                }
                _ => delivered.push(address),
            }
        }

        let is_scheduled = self.request["scheduled_at"].is_string();
        let scheduled = if is_scheduled { all.clone() } else { Vec::new() };
        // An email that every recipient is suppressed for is never sent...
        let sent = if suppressed.len() == all.len() { Vec::new() } else { all };

        [
            ("email.scheduled", scheduled),
            ("email.sent", sent),
            ("email.suppressed", suppressed),
            ("email.delivered", delivered),
            ("email.bounced", bounced),
            ("email.complained", complained),
        ]
        .into_iter()
        .filter(|(_, to)| !to.is_empty())
        .map(|(kind, to)| Event::new(kind, &self.data(kind, &to)))
        .collect()
    }

    /// One event for this email, or `None` when the event isn't about a sent email.
    pub fn event(&self, kind: &str) -> Option<Event> {
        let is_about_sent_email = kind.starts_with("email.") && kind != "email.received" && EXAMPLES.contains_key(kind);

        is_about_sent_email.then(|| Event::new(kind, &self.data(kind, &self.recipients())))
    }

    fn data(&self, kind: &str, to: &[String]) -> Value {
        let mut data = json!({
            "created_at": timestamp(self.created_at),
            "email_id": self.id,
            "from": self.request["from"],
            "to": to,
            "subject": self.request["subject"],
        });
        if !["email.scheduled", "email.failed", "email.suppressed"].contains(&kind) {
            data["message_id"] = message_id(self.id).into();
        }
        if let Some(template) = self.request["template"]["id"].as_str() {
            data["template_id"] = template.into();
        }

        let tags: Map<String, Value> = self.request["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tag| Some((tag["name"].as_str()?.to_owned(), tag["value"].clone())))
            .collect();
        if !tags.is_empty() {
            data["tags"] = tags.into();
        }

        for detail in ["bounce", "click", "failed", "suppressed"] {
            if let Some(example) = EXAMPLES[kind].get(detail) {
                data[detail] = example.clone();
            }
        }
        if let Some(click) = data.get_mut("click") {
            click["timestamp"] = timestamp(Timestamp::now()).into();
        }

        data
    }
}

/// `bounced` for `Ada <bounced+label@resend.dev>`.
fn test_address(address: &str) -> Option<String> {
    let address = address
        .rsplit_once('<')
        .map_or(address, |(_, address)| address.trim_end().trim_end_matches('>'));
    let address = address.trim().to_ascii_lowercase();
    let (name, _) = address.split_once('@').filter(|(_, domain)| *domain == "resend.dev")?;

    Some(name.split('+').next()?.to_owned())
}

/// The `Message-ID` of an email in Postbox, which replies refer to.
pub fn message_id(id: &str) -> String {
    format!("<{id}@{MESSAGE_HOST}>")
}

/// The IDs of the emails in Postbox that an `In-Reply-To` or `References` header mentions.
pub fn mentioned(header: &str) -> impl DoubleEndedIterator<Item = &str> {
    header.split_whitespace().filter_map(|id| {
        id.trim_matches(['<', '>', ','])
            .strip_suffix(MESSAGE_HOST)?
            .strip_suffix('@')
    })
}

pub fn timestamp(time: Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}
