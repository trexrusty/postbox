//! Delivers events to webhooks, signed and retried the way Resend does it.

use std::collections::HashSet;
use std::io::Read;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use sha2::Sha256;
use tokio::task::JoinSet;
use ureq::Agent;

use crate::App;
use crate::store::{Attempt, Delivery};

const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE: u64 = 16 * 1024;
/// How often to look for work when nothing is scheduled, in case the clock jumps.
const IDLE: Duration = Duration::from_secs(60);

/// Deliver events until the program stops. Each webhook gets its events one at a time and in order, so
/// a slow endpoint holds up only itself.
pub async fn run(app: App) {
    let agent: Agent = Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .user_agent(concat!("Postbox/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    let mut busy = HashSet::new();
    let mut tasks = JoinSet::new();

    loop {
        let (due, next) = match app.store().due(&busy) {
            Ok(found) => found,
            Err(error) => {
                eprintln!("postbox: couldn't read webhook events: {error}");
                (Vec::new(), None)
            }
        };
        for delivery in due {
            busy.insert(delivery.webhook.clone());
            let agent = agent.clone();
            tasks.spawn_blocking(move || {
                let attempt = send(&agent, &delivery);
                (delivery, attempt)
            });
        }

        let wait = next.map_or(IDLE, |at| {
            let milliseconds = at - Timestamp::now().as_millisecond();
            Duration::from_millis(milliseconds.max(0) as u64).min(IDLE)
        });
        tokio::select! {
            () = app.queued.notified() => {}
            () = tokio::time::sleep(wait) => {}
            Some(finished) = tasks.join_next() => match finished {
                Ok((delivery, attempt)) => {
                    busy.remove(&delivery.webhook);
                    let saved = app.store().record(&delivery, &attempt);
                    if let Err(error) = saved {
                        eprintln!("postbox: couldn't save a webhook attempt: {error}");
                        // Don't send the same event in a tight loop...
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    app.changed();
                }
                Err(error) => eprintln!("postbox: a webhook delivery stopped: {error}"),
            }
        }
    }
}

fn send(agent: &Agent, delivery: &Delivery) -> Attempt {
    let sent_at = Timestamp::now();
    let seconds = sent_at.as_second();
    let signatures: Vec<String> = delivery
        .secrets
        .iter()
        .map(|secret| sign(secret, &delivery.id, seconds, &delivery.payload))
        .collect();

    let result = agent
        .post(&delivery.endpoint)
        .header("content-type", "application/json")
        .header("svix-id", &delivery.id)
        .header("svix-timestamp", seconds.to_string())
        .header("svix-signature", signatures.join(" "))
        .send(&delivery.payload);

    let (status, response) = match result {
        Ok(mut response) => {
            let mut body = Vec::new();
            // The status decides the outcome, so a body that breaks off doesn't matter...
            let _ = response
                .body_mut()
                .as_reader()
                .take(MAX_RESPONSE)
                .read_to_end(&mut body);

            (response.status().as_u16(), String::from_utf8_lossy(&body).into_owned())
        }
        Err(error) => (0, format!("Postbox couldn't reach the endpoint: {error}")),
    };

    Attempt {
        sent_at,
        status,
        response,
    }
}

/// Sign a message as Svix does, which Resend uses: `v1,` and an HMAC-SHA256 in base64.
pub fn sign(secret: &str, id: &str, timestamp: i64, payload: &str) -> String {
    let key = STANDARD.decode(secret.trim_start_matches("whsec_")).unwrap_or_default();
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).expect("HMAC accepts a key of any length");
    mac.update(format!("{id}.{timestamp}.{payload}").as_bytes());

    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expected signature comes from OpenSSL. The secret is put together here because GitHub reports
    /// anything that looks like a whole one.
    #[test]
    fn signs_like_svix() {
        let secret = format!("whsec_{}", STANDARD.encode("not a secret, only a test key"));
        let signature = sign(&secret, "msg_test", 1614265330, "{\"test\": 2432232314}");

        assert_eq!(signature, "v1,wHVvCuYAeyeyDv7IgreNHVVfjkEl2zAhEtyxHVcn3J4=");
    }
}
