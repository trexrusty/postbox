//! Postbox accepts email the way Resend's API does, and shows it in a local inbox instead of
//! delivering it.

pub mod inbox;
pub mod resend;
mod server;
pub mod store;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use tokio::sync::broadcast;

pub use server::{Options, default_database, run};
use store::Store;

#[derive(Clone)]
pub struct App {
    store: Arc<Mutex<Store>>,
    /// Fires whenever the inbox changes, so open pages can refresh.
    changes: broadcast::Sender<()>,
}

impl App {
    pub fn new(store: Store) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            changes: broadcast::channel(16).0,
        }
    }

    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        // Fails only when no page is open...
        let _ = self.changes.send(());
    }
}

pub fn router(app: App) -> Router {
    Router::new()
        .merge(inbox::routes())
        .merge(resend::routes())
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
