use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

use tokio::net::TcpListener;

use crate::store::Store;
use crate::{App, delivery, router};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub struct Options {
    pub host: String,
    pub port: u16,
    pub database: PathBuf,
}

/// Serve the inbox until Ctrl+C or a termination signal. `ready` receives its URL once it accepts
/// connections.
pub fn run(options: Options, ready: impl FnOnce(&str)) -> Result<()> {
    if let Some(directory) = options.database.parent() {
        fs::create_dir_all(directory)?;
    }
    let app = App::new(Store::open(&options.database)?);

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let result = runtime.block_on(async {
        let Options { host, port, .. } = options;
        let listener = TcpListener::bind((host.as_str(), port))
            .await
            .map_err(|error| format!("couldn't listen on {host}:{port}: {error}"))?;

        ready(&format!("http://localhost:{}", listener.local_addr()?.port()));

        tokio::spawn(delivery::run(app.clone()));

        // Open inbox pages hold a connection, so a graceful shutdown would never finish...
        tokio::select! {
            result = axum::serve(listener, router(app)) => result?,
            () = stopped() => {}
        }

        Ok(())
    });
    // Don't wait for webhook endpoints that are slow to answer. Their events are sent again next time...
    runtime.shutdown_background();

    result
}

/// Where emails are kept unless told otherwise.
pub fn default_database() -> Result<PathBuf> {
    let data = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/share")))
        .ok_or("couldn't find your home directory; pass `--database`")?;

    Ok(data.join("postbox/postbox.sqlite"))
}

/// Ctrl+C, or the signal that Docker and process managers stop a program with.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }

    let _ = tokio::signal::ctrl_c().await;
}
