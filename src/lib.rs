//! Postbox accepts email the way Resend's API does, and shows it in a local inbox instead of
//! delivering it.

mod address;
pub mod delivery;
pub mod events;
pub mod inbox;
pub mod receiving;
pub mod resend;
mod server;
pub mod store;
pub mod webhooks;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tokio::sync::{Notify, broadcast};

use events::Event;
pub use server::{Options, default_database, run};
use store::Store;

#[derive(Clone)]
pub struct App {
    store: Arc<Mutex<Store>>,
    /// Fires whenever the inbox changes, so open pages can refresh.
    changes: broadcast::Sender<()>,
    /// Wakes the delivery of webhook events.
    queued: Arc<Notify>,
}

impl App {
    pub fn new(store: Store) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            changes: broadcast::channel(16).0,
            queued: Arc::new(Notify::new()),
        }
    }

    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue events for the webhooks that listen for them, and return how many deliveries that is.
    fn publish(&self, events: &[Event]) -> rusqlite::Result<usize> {
        let queued = self.store().publish(events)?;
        self.queued.notify_one();

        Ok(queued)
    }

    fn changed(&self) {
        // Fails only when no page is open...
        let _ = self.changes.send(());
    }
}

pub fn router(app: App) -> Router {
    Router::new()
        .merge(inbox::routes())
        .merge(receiving::routes())
        .merge(resend::routes())
        .merge(webhooks::routes())
        .fallback(resend::unsupported)
        .with_state(app)
}

/// A failure that isn't the client's fault.
pub struct Failure(Box<dyn std::error::Error + Send + Sync>);

impl<E: Into<Box<dyn std::error::Error + Send + Sync>>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        eprintln!("postbox: {}", self.0);

        resend::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_server_error",
            format!("Postbox failed: {}", self.0),
        )
    }
}
