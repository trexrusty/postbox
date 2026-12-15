//! Webhooks, the events queued for them, and every attempt to deliver one.

use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jiff::{Timestamp, ToSpan};
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, Params, Result, Row, params};
use serde::Serialize;
use uuid::Uuid;

use super::Store;
use crate::events::{Event, timestamp};

/// Seconds to wait after each failed attempt, from Resend's documentation. Then the event has failed.
const RETRY_DELAYS: [i64; 7] = [5, 5 * 60, 30 * 60, 2 * 3600, 5 * 3600, 10 * 3600, 10 * 3600];

#[derive(Serialize)]
pub struct Webhook {
    pub id: String,
    pub created_at: String,
    pub status: String,
    pub endpoint: String,
    pub events: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<String>,
}

#[derive(Default)]
pub struct WebhookChanges {
    pub endpoint: Option<String>,
    pub events: Option<Vec<String>>,
    pub status: Option<String>,
}

#[derive(Serialize)]
pub struct EventSummary {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub created_at: String,
    pub status: String,
}

#[derive(Serialize)]
pub struct EventDetails {
    #[serde(flatten)]
    pub summary: EventSummary,
    pub next_attempt_at: Option<String>,
    pub payload: serde_json::Value,
}

#[derive(Serialize)]
pub struct PastAttempt {
    pub id: String,
    /// 0 when the endpoint couldn't be reached.
    pub http_status_code: u16,
    pub response: String,
    pub sent_at: String,
}

/// An event that should be sent now.
pub struct Delivery {
    seq: i64,
    is_replay: bool,
    pub id: String,
    pub payload: String,
    pub webhook: String,
    pub endpoint: String,
    /// The current secret, and the previous one for a day after it was replaced.
    pub secrets: Vec<String>,
}

pub struct Attempt {
    pub sent_at: Timestamp,
    pub status: u16,
    pub response: String,
}

pub enum Cursor {
    Start,
    After(String),
    Before(String),
}

pub struct Page {
    pub limit: usize,
    pub cursor: Cursor,
}

#[derive(Serialize)]
pub struct Paged<T> {
    pub has_more: bool,
    pub data: Vec<T>,
}

impl Store {
    pub fn create_webhook(&self, endpoint: &str, events: &[String]) -> Result<(String, String)> {
        let id = Uuid::new_v4().to_string();
        let secret = new_secret();
        self.db.execute(
            "INSERT INTO webhooks (id, endpoint, events, secret, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, endpoint, events.join(" "), secret, now()],
        )?;

        Ok((id, secret))
    }

    pub fn webhook(&self, id: &str) -> Result<Option<Webhook>> {
        self.db
            .query_row("SELECT * FROM webhooks WHERE id = ?1", [id], |row| {
                Ok(Webhook {
                    signing_secret: Some(row.get("secret")?),
                    ..webhook(row)?
                })
            })
            .optional()
    }

    /// `None` when the cursor doesn't exist, as for the other lists.
    pub fn webhooks(&self, page: &Page) -> Result<Option<Paged<Webhook>>> {
        self.page("webhooks", "?1 IS NULL", Value::Null, page, webhook)
    }

    pub fn update_webhook(&self, id: &str, changes: &WebhookChanges) -> Result<bool> {
        let updated = self.db.execute(
            "UPDATE webhooks SET endpoint = coalesce(?2, endpoint), events = coalesce(?3, events),
                 status = coalesce(?4, status) WHERE id = ?1",
            params![
                id,
                changes.endpoint,
                changes.events.as_ref().map(|events| events.join(" ")),
                changes.status
            ],
        )?;

        Ok(updated > 0)
    }

    pub fn delete_webhook(&self, id: &str) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM webhooks WHERE id = ?1", [id])? > 0)
    }

    /// Replace the signing secret. The old one keeps signing for a day too.
    pub fn rotate_secret(&self, id: &str) -> Result<Option<String>> {
        let secret = new_secret();
        let tomorrow = (Timestamp::now() + 24.hours()).as_millisecond();
        let updated = self.db.execute(
            "UPDATE webhooks SET previous_secret = secret, previous_secret_until = ?2, secret = ?3 WHERE id = ?1",
            params![id, tomorrow, secret],
        )?;

        Ok((updated > 0).then_some(secret))
    }

    /// Queue each event for the enabled webhooks that listen for it, and return how many deliveries that is.
    pub fn publish(&mut self, events: &[Event]) -> Result<usize> {
        let tx = self.db.transaction()?;
        let webhooks: Vec<Webhook> = tx
            .prepare("SELECT * FROM webhooks WHERE status = 'enabled' ORDER BY seq")?
            .query_map([], webhook)?
            .collect::<Result<_>>()?;
        let mut queued = 0;

        for event in events {
            let id = new_id("msg");
            for webhook in webhooks.iter().filter(|webhook| webhook.events.contains(&event.kind)) {
                queue(&tx, &webhook.id, &id, event)?;
                queued += 1;
            }
        }
        tx.commit()?;

        Ok(queued)
    }

    /// Queue an event for one webhook, whatever it listens for.
    pub fn publish_to(&self, webhook: &str, event: &Event) -> Result<String> {
        let id = new_id("msg");
        queue(&self.db, webhook, &id, event)?;

        Ok(id)
    }

    pub fn webhook_events(&self, webhook: &str, page: &Page) -> Result<Option<Paged<EventSummary>>> {
        self.page(
            "webhook_events",
            "webhook_id = ?1",
            webhook.to_owned().into(),
            page,
            summary,
        )
    }

    pub fn webhook_event(&self, webhook: &str, id: &str) -> Result<Option<EventDetails>> {
        self.db
            .query_row(
                "SELECT * FROM webhook_events WHERE webhook_id = ?1 AND id = ?2",
                [webhook, id],
                |row| {
                    let next: Option<i64> = row.get("next_attempt_at")?;
                    let payload: String = row.get("payload")?;

                    Ok(EventDetails {
                        summary: summary(row)?,
                        next_attempt_at: next.and_then(|at| Timestamp::from_millisecond(at).ok()).map(timestamp),
                        payload: serde_json::from_str(&payload).unwrap_or_default(),
                    })
                },
            )
            .optional()
    }

    /// Send an event again now, leaving its retries as they are.
    pub fn replay(&self, webhook: &str, id: &str) -> Result<bool> {
        let updated = self.db.execute(
            "UPDATE webhook_events SET replay = 1 WHERE webhook_id = ?1 AND id = ?2",
            [webhook, id],
        )?;

        Ok(updated > 0)
    }

    pub fn attempts(&self, webhook: &str, event: &str, page: &Page) -> Result<Option<Paged<PastAttempt>>> {
        let seq: Option<i64> = self
            .db
            .query_row(
                "SELECT seq FROM webhook_events WHERE webhook_id = ?1 AND id = ?2",
                [webhook, event],
                |row| row.get(0),
            )
            .optional()?;

        self.page("webhook_attempts", "event_seq = ?1", seq.into(), page, |row| {
            Ok(PastAttempt {
                id: row.get("id")?,
                http_status_code: row.get("http_status_code")?,
                response: row.get("response")?,
                sent_at: row.get("sent_at")?,
            })
        })
    }

    /// The next due event of every enabled webhook that isn't `busy`, and when to look again.
    pub fn due(&self, busy: &HashSet<String>) -> Result<(Vec<Delivery>, Option<i64>)> {
        let now = Timestamp::now().as_millisecond();
        let mut due = Vec::new();
        let mut next: Option<i64> = None;
        let webhooks: Vec<String> = self
            .db
            .prepare("SELECT id FROM webhooks WHERE status = 'enabled'")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_>>()?;

        for id in webhooks.iter().filter(|id| !busy.contains(*id)) {
            let found = self
                .db
                .query_row(
                    "SELECT e.seq, e.id, e.payload, e.replay, e.next_attempt_at, w.endpoint, w.secret,
                         CASE WHEN w.previous_secret_until > ?2 THEN w.previous_secret END AS previous_secret
                     FROM webhook_events e JOIN webhooks w ON w.id = e.webhook_id
                     WHERE w.id = ?1 AND (e.replay = 1 OR e.next_attempt_at IS NOT NULL)
                     ORDER BY e.replay DESC, e.next_attempt_at, e.seq LIMIT 1",
                    params![id, now],
                    |row| {
                        let is_replay: bool = row.get("replay")?;
                        let at: Option<i64> = row.get("next_attempt_at")?;
                        let previous: Option<String> = row.get("previous_secret")?;
                        let delivery = Delivery {
                            seq: row.get("seq")?,
                            is_replay,
                            id: row.get("id")?,
                            payload: row.get("payload")?,
                            webhook: id.clone(),
                            endpoint: row.get("endpoint")?,
                            secrets: std::iter::once(row.get("secret")?).chain(previous).collect(),
                        };

                        Ok((if is_replay { now } else { at.unwrap_or(now) }, delivery))
                    },
                )
                .optional()?;

            match found {
                Some((at, delivery)) if at <= now => due.push(delivery),
                Some((at, _)) => next = Some(next.map_or(at, |next| next.min(at))),
                None => {}
            }
        }

        Ok((due, next))
    }

    /// Save the outcome of an attempt and schedule the next one if it needs one.
    pub fn record(&mut self, delivery: &Delivery, attempt: &Attempt) -> Result<()> {
        let tx = self.db.transaction()?;
        let has_succeeded = (200..300).contains(&attempt.status);

        let updated = if has_succeeded {
            tx.execute(
                "UPDATE webhook_events SET status = 'success', next_attempt_at = NULL, replay = 0 WHERE seq = ?1",
                [delivery.seq],
            )?
        } else if delivery.is_replay {
            tx.execute("UPDATE webhook_events SET replay = 0 WHERE seq = ?1", [delivery.seq])?
        } else {
            let failures: Option<usize> = tx
                .query_row(
                    "SELECT failures FROM webhook_events WHERE seq = ?1",
                    [delivery.seq],
                    |row| row.get::<_, u32>(0).map(|failures| failures as usize),
                )
                .optional()?;
            let next = failures
                .and_then(|failures| RETRY_DELAYS.get(failures))
                .map(|seconds| Timestamp::now().as_millisecond() + seconds * 1000);
            tx.execute(
                "UPDATE webhook_events SET failures = failures + 1, next_attempt_at = ?2, status = ?3 WHERE seq = ?1",
                params![delivery.seq, next, if next.is_some() { "attempting" } else { "failed" }],
            )?
        };

        // The webhook may have been deleted in the meantime...
        if updated > 0 {
            tx.execute(
                "INSERT INTO webhook_attempts (id, event_seq, http_status_code, response, sent_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    new_id("atmpt"),
                    delivery.seq,
                    attempt.status,
                    attempt.response,
                    timestamp(attempt.sent_at)
                ],
            )?;
        }

        tx.commit()
    }

    /// One page of a table, newest first. `scope` is SQL that `parent` is `?1` of.
    pub(super) fn page<T>(
        &self,
        table: &str,
        scope: &str,
        parent: Value,
        page: &Page,
        read: impl Fn(&Row) -> Result<T>,
    ) -> Result<Option<Paged<T>>> {
        let (edge, order, id) = match &page.cursor {
            Cursor::Start => ("?2 IS NULL", "DESC", None),
            Cursor::After(id) => ("seq < ?2", "DESC", Some(id)),
            Cursor::Before(id) => ("seq > ?2", "ASC", Some(id)),
        };
        let seq: Option<i64> = match id {
            None => None,
            Some(id) => {
                let sql = format!("SELECT seq FROM {table} WHERE {scope} AND id = ?2");
                let Some(seq) = self
                    .db
                    .query_row(&sql, params![parent, id], |row| row.get(0))
                    .optional()?
                else {
                    return Ok(None);
                };
                Some(seq)
            }
        };

        // One more than asked for, to learn whether there is another page...
        let sql = format!("SELECT * FROM {table} WHERE {scope} AND {edge} ORDER BY seq {order} LIMIT ?3");
        let mut data = self.read(&sql, params![parent, seq, page.limit as i64 + 1], read)?;
        let has_more = data.len() > page.limit;
        data.truncate(page.limit);
        if matches!(page.cursor, Cursor::Before(_)) {
            data.reverse();
        }

        Ok(Some(Paged { has_more, data }))
    }

    fn read<T>(&self, sql: &str, params: impl Params, read: impl Fn(&Row) -> Result<T>) -> Result<Vec<T>> {
        self.db.prepare(sql)?.query_map(params, |row| read(row))?.collect()
    }
}

fn queue(db: &rusqlite::Connection, webhook: &str, id: &str, event: &Event) -> Result<()> {
    let now = Timestamp::now();
    db.execute(
        "INSERT INTO webhook_events (id, webhook_id, type, payload, created_at, next_attempt_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id,
            webhook,
            event.kind,
            event.payload,
            timestamp(now),
            now.as_millisecond()
        ],
    )?;

    Ok(())
}

fn webhook(row: &Row) -> Result<Webhook> {
    Ok(Webhook {
        id: row.get("id")?,
        created_at: row.get("created_at")?,
        status: row.get("status")?,
        endpoint: row.get("endpoint")?,
        events: row
            .get::<_, String>("events")?
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        signing_secret: None,
    })
}

fn summary(row: &Row) -> Result<EventSummary> {
    Ok(EventSummary {
        id: row.get("id")?,
        kind: row.get("type")?,
        created_at: row.get("created_at")?,
        status: row.get("status")?,
    })
}

/// Resend writes a webhook's own date like this, unlike every other date.
fn now() -> String {
    Timestamp::now().strftime("%Y-%m-%d %H:%M:%S%.3f+00").to_string()
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system has a source of randomness");

    bytes
}

fn new_secret() -> String {
    format!("whsec_{}", STANDARD.encode(random::<24>()))
}

fn new_id(prefix: &str) -> String {
    const CHARACTERS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let id: String = random::<27>()
        .iter()
        .map(|byte| char::from(CHARACTERS[usize::from(*byte) % CHARACTERS.len()]))
        .collect();

    format!("{prefix}_{id}")
}
