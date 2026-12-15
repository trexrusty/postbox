# Postbox

Postbox catches email your apps send through the [Resend](https://resend.com) API and shows it in a local inbox. Nothing is delivered.

## Install

With [Rust](https://rustup.rs) and a C compiler installed:

```shell
cargo install --locked --git https://github.com/trexrusty/postbox
```

Then start it:

```shell
postbox
```

Open http://localhost:8026, then point an app at it.

## Laravel for PHP

```ini
MAIL_MAILER=resend
RESEND_BASE_URL=http://localhost:8026
RESEND_API_KEY=re_local
```

Use a made-up API key. Laravel ignores `.env` while its configuration is cached, so the app would go back to sending through the real Resend. Run `php artisan config:clear` first, and restart any queue workers.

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

Run the tests with `cargo test`. There is no build step for the page.

Postbox is an independent project, not affiliated with Resend. It's licensed under the [MIT license](LICENSE.md).
