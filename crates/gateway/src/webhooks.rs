use crate::{
    app::Shared,
    http::{ApiError, api_error, internal},
    store::{
        benchmarks::utc_ms,
        webhooks::{DELIVERY_WINDOW_MS, Delivery, Destination, DestinationInput},
    },
};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::{StreamExt, stream::FuturesUnordered};
use hmac::{Hmac, Mac};
use reqwest::{Client, Url, redirect::Policy};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    time::{Duration, UNIX_EPOCH},
};
use uuid::Uuid;

const CONCURRENCY: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn list(State(app): State<Shared>) -> Result<Json<Vec<Destination>>, ApiError> {
    Ok(Json(
        app.store
            .webhook_destinations(&app.encryption_key)
            .map_err(internal)?,
    ))
}

pub(crate) async fn create(
    State(app): State<Shared>,
    Json(mut input): Json<DestinationInput>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    validate(&mut input)?;
    let id = Uuid::new_v4();
    let secret = secret();
    if !app
        .store
        .save_webhook(&app.encryption_key, id, input, Some(secret.clone()))
        .map_err(internal)?
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "At most 32 webhook destinations can be configured.",
        ));
    }
    Ok((StatusCode::CREATED, Json(json!({"id":id,"secret":secret}))))
}

pub(crate) async fn edit(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    Json(mut input): Json<DestinationInput>,
) -> Result<StatusCode, ApiError> {
    validate(&mut input)?;
    changed(app.store.save_webhook(&app.encryption_key, id, input, None))
}

pub(crate) async fn rotate(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let secret = secret();
    changed(
        app.store
            .rotate_webhook(&app.encryption_key, id, secret.clone()),
    )?;
    Ok(Json(json!({"id":id,"secret":secret})))
}

pub(crate) async fn remove(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    changed(app.store.delete_webhook(id))
}

fn changed(result: anyhow::Result<bool>) -> Result<StatusCode, ApiError> {
    if result.map_err(internal)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(api_error(
            StatusCode::NOT_FOUND,
            "Webhook destination was not found.",
        ))
    }
}

fn secret() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn validate(input: &mut DestinationInput) -> Result<(), ApiError> {
    input.name = input.name.trim().to_owned();
    if input.name.is_empty()
        || input.name.chars().count() > 80
        || input.name.chars().any(char::is_control)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Enter a webhook name of 1–80 characters.",
        ));
    }
    let url = parse_url(input.url.trim()).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            "Enter a public HTTPS URL without userinfo or a fragment.",
        )
    })?;
    input.url = url.into();
    input.events.sort_unstable();
    input.events.dedup();
    if input.events.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Select at least one webhook event.",
        ));
    }
    Ok(())
}

fn parse_url(input: &str) -> Option<Url> {
    if input.len() > 2048 || input.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(input).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let host = url.host_str()?.trim_matches(['[', ']']);
    if let Ok(ip) = host.parse() {
        if !is_public(ip) {
            return None;
        }
    } else if !host.trim_end_matches('.').contains('.')
        || host.trim_end_matches('.').ends_with(".localhost")
    {
        return None;
    }
    Some(url)
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !matches!(
                (a, b, c),
                (0 | 10 | 127 | 224..=255, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 0, 0 | 2)
                    | (192, 88, 99)
                    | (192, 168, _)
                    | (198, 18 | 19, _)
                    | (198, 51, 100)
                    | (203, 0, 113)
            )
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // Require global unicast and exclude special-purpose, documentation and tunneling prefixes.
            (0x2000..=0x3fff).contains(&a)
                && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
                && a != 0x2002
                && a != 0x3fff
        }
    }
}

struct Attempt {
    result: String,
    retry: bool,
    retry_after_ms: i64,
}

impl Attempt {
    fn new(result: impl Into<String>, retry: bool) -> Self {
        Self {
            result: result.into(),
            retry,
            retry_after_ms: 0,
        }
    }
}

fn signature(secret: &str, timestamp: i64, body: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body.as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn send(delivery: &Delivery) -> Attempt {
    let Some(url) = parse_url(&delivery.url) else {
        return Attempt::new("Invalid destination URL", false);
    };
    let Some(host) = url.host_str().map(|host| host.trim_matches(['[', ']'])) else {
        return Attempt::new("Invalid destination host", false);
    };
    let mut client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(Policy::none());
    if host.parse::<IpAddr>().is_err() {
        // A trailing dot forces an absolute DNS query.
        let name = format!("{}.", host.trim_end_matches('.'));
        let Ok(resolved) =
            tokio::net::lookup_host((name.as_str(), url.port_or_known_default().unwrap_or(443)))
                .await
        else {
            return Attempt::new("DNS lookup failed", true);
        };
        let addresses: Vec<SocketAddr> = resolved.collect();
        if addresses.is_empty() {
            return Attempt::new("DNS returned no addresses", true);
        }
        if addresses.iter().any(|addr| !is_public(addr.ip())) {
            return Attempt::new("DNS returned a non-public address", false);
        }
        // Keep the original URL host for HTTP and TLS and pin the connection to validated addresses.
        client = client.resolve_to_addrs(host, &addresses);
    }
    let Ok(client) = client.build() else {
        return Attempt::new("Could not initialize HTTPS client", true);
    };
    let timestamp = utc_ms().div_euclid(1000);
    let response = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Inferic-Event-Id", &delivery.event)
        .header("Inferic-Timestamp", timestamp.to_string())
        .header(
            "Inferic-Signature",
            signature(&delivery.secret, timestamp, &delivery.body),
        )
        .body(delivery.body.clone())
        .send()
        .await;
    let Ok(response) = response else {
        return Attempt::new("HTTPS request failed", true);
    };
    let code = response.status().as_u16();
    let mut attempt = Attempt::new(
        format!("HTTP {code}"),
        matches!(code, 408 | 429 | 500..=599),
    );
    if attempt.retry
        && let Some(value) = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
    {
        attempt.retry_after_ms = retry_after(value, utc_ms());
    }
    attempt
}

fn retry_after(value: &str, now: i64) -> i64 {
    if let Ok(seconds) = value.trim().parse::<i64>() {
        return seconds.saturating_mul(1000).max(0);
    }
    httpdate::parse_http_date(value)
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|time| i64::try_from(time.as_millis()).ok())
        .map_or(0, |time| time.saturating_sub(now).max(0))
}

fn retry_at(delivery: &Delivery, now: i64, attempt: &Attempt) -> Option<i64> {
    if !attempt.retry {
        return None;
    }
    let delay = (5_000_i64 << delivery.attempts.min(12)).min(3_600_000);
    let jitter = i64::from(OsRng.next_u32() % 1000) * delay / 4000;
    let retry = now.saturating_add(attempt.retry_after_ms.max(delay + jitter));
    (retry < delivery.created_ms + DELIVERY_WINDOW_MS).then_some(retry)
}

pub(crate) async fn run(app: Shared) {
    dispatch(app, |delivery| async move {
        let outcome = tokio::time::timeout(TIMEOUT, send(&delivery))
            .await
            .unwrap_or_else(|_| Attempt::new("Delivery timed out", true));
        (delivery, outcome)
    })
    .await;
}

async fn dispatch<F, Fut>(app: Shared, send: F)
where
    F: Fn(Delivery) -> Fut,
    Fut: Future<Output = (Delivery, Attempt)>,
{
    let mut running = HashSet::new();
    let mut tasks = FuturesUnordered::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            Some((delivery, result)) = tasks.next() => {
                let delivery: Delivery = delivery;
                running.remove(&delivery.destination);
                let now = utc_ms();
                let next = retry_at(&delivery,now,&result);
                let outcome = if next.is_some() {
                    format!("{} · retry scheduled",result.result)
                } else if result.retry {
                    tracing::warn!(destination = delivery.destination, event = delivery.event, "webhook delivery exhausted its retry window");
                    format!("{} · delivery expired",result.result)
                } else {
                    result.result
                };
                if let Err(error) = app.store.finish_webhook(&delivery,now,next,&outcome) {
                    tracing::error!(%error,"could not save webhook delivery outcome");
                }
            }
        }
        if running.len() == CONCURRENCY {
            continue;
        }
        match app.store.due_webhooks(
            &app.encryption_key,
            utc_ms(),
            &running,
            CONCURRENCY - running.len(),
        ) {
            Ok(deliveries) => {
                for delivery in deliveries {
                    if running.len() == CONCURRENCY {
                        break;
                    }
                    if running.insert(delivery.destination.clone()) {
                        tasks.push(send(delivery));
                    }
                }
            }
            Err(error) => tracing::error!(%error,"could not read webhook queue"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{budget::Limits, webhooks::Event};
    use crate::tests::{TestDir, app};
    use tokio::sync::Notify;

    #[test]
    fn rejects_non_public_addresses_and_unsafe_urls() {
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "192.168.3.4",
            "::1",
            "fc00::1",
            "fe80::a",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "2002:7f00:1::1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        assert!(is_public("2001:4860::1".parse().unwrap()));
        assert!(parse_url("https://example.com/receiver").is_some());
        for url in [
            "http://example.com",
            "https://user@example.com",
            "https://example.com/#fragment",
            "https://127.1",
            "https://[::1]",
            "https://foo.localhost",
        ] {
            assert!(parse_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn signs_the_exact_timestamp_and_raw_body() {
        assert_eq!(
            signature("fixture", 1234, r#"{"version":1}"#),
            "sha256=74bda996a4ee572b39fcfa259bd1f4337d08a4835b4d5a3f090a803b203c84d3"
        );
    }

    #[tokio::test]
    async fn a_hung_destination_leaves_the_other_destination_free_to_deliver() {
        let dir = TestDir::new();
        let app = app(&dir);
        let stalled = Uuid::new_v4();
        let healthy = Uuid::new_v4();
        for id in [stalled, healthy] {
            app.store
                .save_webhook(
                    &app.encryption_key,
                    id,
                    DestinationInput {
                        name: "fixture".into(),
                        url: "https://example.com/receiver".into(),
                        enabled: true,
                        events: vec![Event::SpendingLimitsChanged],
                    },
                    Some("secret".into()),
                )
                .unwrap();
        }
        crate::budget::evaluate(
            &app,
            Some(Limits {
                daily_microusd: Some(1_000_000),
                monthly_microusd: None,
            }),
        )
        .unwrap();
        let arrived = std::sync::Arc::new(Notify::new());
        let signal = arrived.clone();
        let dispatcher = tokio::spawn(dispatch(app, move |delivery| {
            let signal = signal.clone();
            async move {
                if delivery.destination == stalled.to_string() {
                    return std::future::pending().await;
                }
                assert_eq!(delivery.destination, healthy.to_string());
                signal.notify_one();
                (delivery, Attempt::new("HTTP 204", false))
            }
        }));
        tokio::time::timeout(Duration::from_secs(2), arrived.notified())
            .await
            .unwrap();
        dispatcher.abort();
    }
}
