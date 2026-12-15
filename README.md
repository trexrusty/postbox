# Postbox

Postbox catches email your apps send through the [Resend](https://resend.com) API and shows it in a local inbox. Nothing is delivered. You can [write to your apps and reply](#receiving-email) to what they send, and it sends them the [webhooks](#webhooks) Resend would.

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
        image: ghcr.io/trexrusty/postbox:0.2.0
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

## Webhooks

Open **Webhooks** in Postbox, add your app's endpoint, and put the signing secret it shows in your app's `.env`. Resend's package for Laravel listens at `/resend/webhook` and reads `RESEND_WEBHOOK_SECRET`. Apps can also manage webhooks through [Resend's API](https://resend.com/docs/api-reference/webhooks/create-webhook), which Postbox supports in full.

Which address to use depends on where Postbox and your app run:

| Postbox | App | Endpoint |
| --- | --- | --- |
| Program | On your computer | `http://localhost:8000/resend/webhook` |
| Program | In Sail | `http://localhost/resend/webhook` |
| In the app's `compose.yaml` | In Sail | `http://laravel.test/resend/webhook` |
| Installed in Docker | On your computer | `http://host.docker.internal:8000/resend/webhook` |

For the last one on Linux, the app has to accept connections from Docker, such as with `php artisan serve --host=0.0.0.0`.

Sending an email causes `email.sent` and `email.delivered`. [Resend's test addresses](https://resend.com/docs/dashboard/emails/send-test-emails) work too: `bounced@resend.dev`, `complained@resend.dev` and `suppressed@resend.dev`, with or without a `+label`.

Send any other event yourself:

- From an email, for events about it, such as `email.opened`.
- From a webhook's page, for all 37 of Resend's event types. You can edit the data first.

Events are signed and retried as Resend does it, and you can see what your app answered and send an event again. Unlike Resend, Postbox accepts `http` endpoints and never turns off one that keeps failing.

Resend's documentation says `email.scheduled`, `email.failed` and `email.suppressed` have no `message_id`, so Postbox leaves it out. Resend's Rust package (0.42.0) requires it and can't read those three.

## Receiving email

Choose **New email** to write to your app, or **Reply** on an email it sent. The addresses can be made up. Postbox then:

1. Sends `email.received` to the [webhooks](#webhooks) that listen for it, so add one first.
2. Answers Resend's [receiving API](https://resend.com/docs/api-reference/emails/retrieve-received-email), which your app reads the body, headers and attachments from.

Replies quote the original and carry the `In-Reply-To` and `References` headers a mail app would send. Emails in a conversation are shown together. For your app's answers to join it, they need an `In-Reply-To` header with the `message_id` of the email they answer, [as with Resend](https://resend.com/docs/dashboard/receiving/reply-to-emails).

Automated tests can write an email without the page:

```shell
curl http://localhost:8026/inbox/received --json '{"from":"Ada <ada@example.com>","to":"support@example.com","subject":"Hello","text":"It works"}'
```

It also accepts `cc`, `in_reply_to` with an email's ID, and `attachments`, each with a `filename` and base64 `content`.

Postbox can't receive email from the internet. SPF, DKIM and DMARC always pass, and download links don't expire.

## Settings

| Option | Variable | Default |
| --- | --- | --- |
| `--host` | `POSTBOX_HOST` | `127.0.0.1` |
| `--port` | `POSTBOX_PORT` | `8026` |
| `--database` | `POSTBOX_DB` | `~/.local/share/postbox/postbox.sqlite` |

There is no login. Anyone who can reach the address can read every email, so think before passing `--host 0.0.0.0`.

## What works

`POST /emails`, `POST /emails/batch` and everything under `/emails/receiving` and `/webhooks`, with any API key. Every other Resend endpoint answers `404`. Idempotency keys are ignored, scheduled emails appear straight away, and templates show their ID and variables rather than a rendered body.

## Code

- `src/resend.rs`: the Resend API
- `src/receiving.rs`: writing emails to an app, and the receiving API
- `src/webhooks.rs`: the webhook API
- `src/events.rs` and `src/events.json`: the events, with an example of each
- `src/delivery.rs`: signs, sends and retries events
- `src/inbox.rs`: the inbox page and its endpoints
- `src/store.rs` and `src/store/`: the SQLite database
- `ui/`: the page, built into the binary

Run the tests with `cargo test`. There is no build step for the page. To release, update `version` in `Cargo.toml` and `install.sh` and the versions above, then push a matching tag. GitHub Actions tests it and publishes the Docker image for x86-64 and ARM64 to `ghcr.io/trexrusty/postbox`.

Postbox is an independent project, not affiliated with Resend. It's licensed under the [MIT license](LICENSE.md).
