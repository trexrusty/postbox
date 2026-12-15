//! The emails the application receives, as Resend's API lists them.

use rusqlite::Result;
use serde::Serialize;

use super::{Email, Page, Paged, Store, email};

/// Which received emails to list. Dates are UTC, in the form the database keeps them.
#[derive(Serialize)]
pub struct ReceivedFilter {
    pub to: Option<Vec<String>>,
    pub from: Option<String>,
    /// The first moment that is too late.
    pub until: Option<String>,
}

impl Store {
    pub fn received(&self, filter: &ReceivedFilter, page: &Page) -> Result<Option<Paged<Email>>> {
        const SCOPE: &str = "received = 1
            AND created_at >= coalesce(json_extract(?1, '$.from'), '')
            AND (json_extract(?1, '$.until') IS NULL OR created_at < json_extract(?1, '$.until'))
            AND (json_extract(?1, '$.to') IS NULL OR EXISTS (
                SELECT 1 FROM json_each(emails.request, '$.to') AS address
                JOIN json_each(?1, '$.to') AS wanted ON address.value = wanted.value
            ))";
        let filter = serde_json::to_string(filter).expect("a filter is valid JSON");
        let mut found = self.page("emails", SCOPE, filter.into(), page, email)?;

        for email in found.iter_mut().flat_map(|page| &mut page.data) {
            email.attachments = self.attachments(&email.id)?;
        }

        Ok(found)
    }
}
