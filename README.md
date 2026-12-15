# Postbox

Postbox catches email your apps send through the [Resend](https://resend.com) API and shows it in a local inbox. Nothing is delivered.

## Install

```shell
curl -fsSL https://raw.githubusercontent.com/trexrusty/postbox/main/install.sh | sh
```

It asks how you'd like to run Postbox. To choose without being asked, end the command with `sh -s -- --docker` or `sh -s -- --program`.

- **In Docker:** a container called `postbox` that starts with Docker. Nothing else is needed.
- **As a program:** start it with `postbox`. This needs [Rust](https://rustup.rs) and a C compiler.

Run the script again to update. The program is built on your machine, which takes a few minutes.

Open http://localhost:8026, then point an app at it.

## Laravel for PHP

```ini
MAIL_MAILER=resend
RESEND_BASE_URL=http://localhost:8026
RESEND_API_KEY=re_local
```

Use a made-up API key. Laravel ignores `.env` while its configuration is cached, so the app would go back to sending through the real Resend. Run `php artisan config:clear` first, and restart any queue workers.

### With Laravel Sail

Inside Sail's containers, `localhost` is the container itself. Add Postbox to the application's `compose.yaml` instead, and declare the volume:

```yaml
services:
    postbox:
        image: ghcr.io/trexrusty/postbox:0.1.1
        ports:
            - '127.0.0.1:${FORWARD_POSTBOX_PORT:-8026}:8026'
        volumes:
            - postbox-data:/data
        networks:
            - sail

volumes:
    postbox-data:
```

Then set `RESEND_BASE_URL=http://postbox:8026`, and still open http://localhost:8026 in your browser.

## Laravel for Rust

Use the same `.env` settings. The framework doesn't read `RESEND_BASE_URL` itself, so add a `src/config/mail.rs`, and `mod mail;` to `src/config/mod.rs`:

```rust
use laravel::config::mail::{Mail, Resend};
use laravel::config::{self, Env};

#[config::section]
fn mail(env: &Env) -> Mail {
    let mut mail = Mail::from_env(env);

    if let Some(url) = env.get::<String>("RESEND_BASE_URL") {
        mail.add_mailer("resend", Resend::from_env(env).endpoint(url));
    }

    mail
}
```

Without `RESEND_BASE_URL`, as in production, email goes to Resend as usual.

## Settings

| Option | Variable | Default |
| --- | --- | --- |
| `--host` | `POSTBOX_HOST` | `127.0.0.1` |
| `--port` | `POSTBOX_PORT` | `8026` |
| `--database` | `POSTBOX_DB` | `~/.local/share/postbox/postbox.sqlite` |

There is no login. Anyone who can reach the address can read every email, so think before passing `--host 0.0.0.0`.

## What works

`POST /emails` and `POST /emails/batch`, with any API key. Every other Resend endpoint answers `404`. Idempotency keys are ignored, scheduled emails appear straight away, and templates show their ID and variables rather than a rendered body.

## Code

- `src/resend.rs`: the Resend API
- `src/inbox.rs`: the inbox page and its endpoints
- `src/store.rs`: the SQLite database
- `ui/`: the page, built into the binary

Run the tests with `cargo test`. There is no build step for the page. To release, update `version` in `Cargo.toml` and `install.sh` and the versions above, then push a matching tag. GitHub Actions tests it and publishes the Docker image for x86-64 and ARM64 to `ghcr.io/trexrusty/postbox`.

Postbox is an independent project, not affiliated with Resend. It's licensed under the [MIT license](LICENSE.md).
