//! The captured emails and the webhooks, in SQLite.

mod webhooks;

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Result, Row, params};
use serde::Serialize;
use uuid::Uuid;

pub use webhooks::*;

/// Each entry upgrades the database by one version. Add to the end; never change one that shipped.
const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE emails (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE,
        sender TEXT NOT NULL,
        recipients TEXT NOT NULL,
        subject TEXT NOT NULL,
        preview TEXT NOT NULL,
        html TEXT,
        text TEXT,
        request TEXT NOT NULL,
        created_at TEXT NOT NULL,
        read INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE attachments (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE,
        email_id TEXT NOT NULL REFERENCES emails (id) ON DELETE CASCADE,
        filename TEXT NOT NULL,
        content_type TEXT NOT NULL,
        content_id TEXT,
        url TEXT,
        size INTEGER NOT NULL,
        content BLOB NOT NULL
    );
    CREATE INDEX attachments_email_id ON attachments (email_id);
",
    "
    CREATE TABLE webhooks (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE,
        endpoint TEXT NOT NULL,
        events TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'enabled',
        secret TEXT NOT NULL,
        previous_secret TEXT,
        previous_secret_until INTEGER,
        created_at TEXT NOT NULL
    );
    CREATE TABLE webhook_events (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL,
        webhook_id TEXT NOT NULL REFERENCES webhooks (id) ON DELETE CASCADE,
        type TEXT NOT NULL,
        payload TEXT NOT NULL,
        created_at TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'pending',
        failures INTEGER NOT NULL DEFAULT 0,
        next_attempt_at INTEGER,
        replay INTEGER NOT NULL DEFAULT 0,
        UNIQUE (webhook_id, id)
    );
    CREATE INDEX webhook_events_waiting ON webhook_events (webhook_id, replay DESC, next_attempt_at, seq)
        WHERE replay = 1 OR next_attempt_at IS NOT NULL;
    CREATE TABLE webhook_attempts (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE,
        event_seq INTEGER NOT NULL REFERENCES webhook_events (seq) ON DELETE CASCADE,
        http_status_code INTEGER NOT NULL,
        response TEXT NOT NULL,
        sent_at TEXT NOT NULL
    );
    CREATE INDEX webhook_attempts_event_seq ON webhook_attempts (event_seq);
",
];

pub const LIST_LIMIT: usize = 200;

pub struct Store {
    db: Connection,
}

pub struct NewEmail {
    pub sender: String,
    /// Everyone it was addressed to, including cc and bcc, for searching.
    pub recipients: Vec<String>,
    pub subject: String,
    pub preview: String,
    pub html: Option<String>,
    pub text: Option<String>,
    /// The request as JSON, without the attachments' contents.
    pub request: String,
    pub attachments: Vec<NewAttachment>,
}

pub struct NewAttachment {
    pub filename: String,
    pub content_type: String,
    pub content_id: Option<String>,
    /// Where Resend would have fetched the file from, when it wasn't sent inline.
    pub url: Option<String>,
    pub content: Vec<u8>,
}

#[derive(Serialize)]
pub struct Summary {
    pub id: String,
    pub sender: String,
    pub recipients: String,
    pub subject: String,
    pub preview: String,
    pub created_at: String,
    pub read: bool,
    pub attachments: u32,
}

#[derive(Serialize)]
pub struct List {
    /// How many emails match, which may be more than `emails` holds.
    pub total: u32,
    pub unread: u32,
    pub emails: Vec<Summary>,
}

#[derive(Serialize)]
pub struct Email {
    pub id: String,
    pub subject: String,
    pub html: Option<String>,
    pub text: Option<String>,
    pub created_at: String,
    #[serde(skip)]
    pub request: String,
    pub attachments: Vec<Attachment>,
}

#[derive(Serialize)]
pub struct Attachment {
    pub id: String,
    pub filename: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub url: Option<String>,
    pub size: u32,
}

pub struct File {
    pub filename: String,
    pub content_type: String,
    pub content: Vec<u8>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "wal")?;
        db.pragma_update(None, "synchronous", "normal")?;

        Self::migrated(db)
    }

    pub fn in_memory() -> Result<Self> {
        Self::migrated(Connection::open_in_memory()?)
    }

    fn migrated(mut db: Connection) -> Result<Self> {
        db.pragma_update(None, "foreign_keys", true)?;
        let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;

        for (index, migration) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let tx = db.transaction()?;
            tx.execute_batch(migration)?;
            tx.pragma_update(None, "user_version", index as u32 + 1)?;
            tx.commit()?;
        }

        Ok(Self { db })
    }

    /// Store every email or none, and return their IDs in order.
    pub fn add(&mut self, emails: &[NewEmail]) -> Result<Vec<String>> {
        let tx = self.db.transaction()?;
        let created_at = jiff::Timestamp::now().to_string();
        let mut ids = Vec::with_capacity(emails.len());

        for email in emails {
            let id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO emails (id, sender, recipients, subject, preview, html, text, request, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    email.sender,
                    email.recipients.join(", "),
                    email.subject,
                    email.preview,
                    email.html,
                    email.text,
                    email.request,
                    created_at
                ],
            )?;

            for file in &email.attachments {
                tx.execute(
                    "INSERT INTO attachments (id, email_id, filename, content_type, content_id, url, size, content)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        Uuid::new_v4().to_string(),
                        id,
                        file.filename,
                        file.content_type,
                        file.content_id,
                        file.url,
                        file.content.len() as i64,
                        file.content
                    ],
                )?;
            }
            ids.push(id);
        }
        tx.commit()?;

        Ok(ids)
    }

    /// The newest emails whose addresses, subject or body contain `search`.
    pub fn list(&self, search: &str) -> Result<List> {
        const MATCHES: &str = "(?1 = '%%' OR sender LIKE ?1 ESCAPE '\\' OR recipients LIKE ?1 ESCAPE '\\'
            OR subject LIKE ?1 ESCAPE '\\' OR preview LIKE ?1 ESCAPE '\\' OR text LIKE ?1 ESCAPE '\\'
            OR html LIKE ?1 ESCAPE '\\')";
        let escaped = search.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{escaped}%");

        let total = self.db.query_row(
            &format!("SELECT count(*) FROM emails WHERE {MATCHES}"),
            [&pattern],
            |row| row.get(0),
        )?;
        let unread = self
            .db
            .query_row("SELECT count(*) FROM emails WHERE read = 0", [], |row| row.get(0))?;
        let emails = self
            .db
            .prepare(&format!(
                "SELECT id, sender, recipients, subject, preview, created_at, read,
                     (SELECT count(*) FROM attachments WHERE email_id = emails.id) AS attachments
                 FROM emails WHERE {MATCHES} ORDER BY seq DESC LIMIT {LIST_LIMIT}"
            ))?
            .query_map([&pattern], |row| {
                Ok(Summary {
                    id: row.get("id")?,
                    sender: row.get("sender")?,
                    recipients: row.get("recipients")?,
                    subject: row.get("subject")?,
                    preview: row.get("preview")?,
                    created_at: row.get("created_at")?,
                    read: row.get("read")?,
                    attachments: row.get("attachments")?,
                })
            })?
            .collect::<Result<_>>()?;

        Ok(List { total, unread, emails })
    }

    pub fn find(&self, id: &str) -> Result<Option<Email>> {
        let email = self
            .db
            .query_row(
                "SELECT id, subject, html, text, created_at, request FROM emails WHERE id = ?1",
                [id],
                |row| {
                    Ok(Email {
                        id: row.get("id")?,
                        subject: row.get("subject")?,
                        html: row.get("html")?,
                        text: row.get("text")?,
                        created_at: row.get("created_at")?,
                        request: row.get("request")?,
                        attachments: Vec::new(),
                    })
                },
            )
            .optional()?;
        let Some(mut email) = email else {
            return Ok(None);
        };

        email.attachments = self
            .db
            .prepare(
                "SELECT id, filename, content_type, content_id, url, size FROM attachments
                 WHERE email_id = ?1 ORDER BY seq",
            )?
            .query_map([id], attachment)?
            .collect::<Result<_>>()?;

        Ok(Some(email))
    }

    /// Returns whether the email was unread.
    pub fn mark_read(&self, id: &str) -> Result<bool> {
        let changed = self
            .db
            .execute("UPDATE emails SET read = 1 WHERE id = ?1 AND read = 0", [id])?;

        Ok(changed > 0)
    }

    pub fn file(&self, email: &str, id: &str) -> Result<Option<File>> {
        self.db
            .query_row(
                "SELECT filename, content_type, content FROM attachments
                 WHERE email_id = ?1 AND id = ?2 AND url IS NULL",
                [email, id],
                |row| {
                    Ok(File {
                        filename: row.get("filename")?,
                        content_type: row.get("content_type")?,
                        content: row.get("content")?,
                    })
                },
            )
            .optional()
    }

    pub fn delete(&self, id: &str) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM emails WHERE id = ?1", [id])? > 0)
    }

    pub fn clear(&self) -> Result<()> {
        self.db.execute("DELETE FROM emails", [])?;

        // Give the space attachments took back to the disk...
        self.db.execute_batch("VACUUM")
    }
}

fn attachment(row: &Row) -> Result<Attachment> {
    Ok(Attachment {
        id: row.get("id")?,
        filename: row.get("filename")?,
        content_type: row.get("content_type")?,
        content_id: row.get("content_id")?,
        url: row.get("url")?,
        size: row.get("size")?,
    })
}
