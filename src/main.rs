use std::error::Error;
use std::path::PathBuf;

use clap::Parser;

/// Catch email sent through the Resend API in a local inbox. Nothing is delivered.
///
/// There is no login, so anyone who can reach the address can read every email.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Address to listen on
    #[arg(long, env = "POSTBOX_HOST", default_value = "127.0.0.1")]
    host: String,
    /// Port to listen on
    #[arg(long, env = "POSTBOX_PORT", default_value_t = 8026)]
    port: u16,
    /// Where to keep the emails [default: ~/.local/share/postbox/postbox.sqlite]
    #[arg(long, env = "POSTBOX_DB", value_name = "FILE")]
    database: Option<PathBuf>,
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let cli = Cli::parse();
    let options = postbox::Options {
        host: cli.host,
        port: cli.port,
        database: cli.database.map_or_else(postbox::default_database, Ok)?,
    };

    postbox::run(options, |url| {
        println!("Postbox is ready at {url}");
        println!("Open it to see how to point an app at it. Press Ctrl+C to stop.");
    })
}
