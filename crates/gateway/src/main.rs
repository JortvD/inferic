mod admin;
mod anthropic;
mod app;
mod benchmarks;
mod budget;
mod capacity;
mod chat;
mod dashboard_auth;
mod gpu_scores;
mod http;
mod inference;
mod journal;
mod metrics;
mod replay;
mod request_timing;
mod responses;
mod runtime;
mod serving;
mod session_cache;
mod startup_warm;
mod store;
mod warm_schedule;
mod webhooks;
mod worker;

use anyhow::{Context, Result, ensure};
use app::{App, Dashboard};
use axum::serve::ListenerExt;
use base64::{Engine, engine::general_purpose::STANDARD};
use inferic_installer::NebiusSetup;
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize},
    },
    time::Duration,
};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let origin = std::env::var("INFERIC_ORIGIN").context("set INFERIC_ORIGIN")?;
    let origin = origin.trim_end_matches('/').to_owned();
    let authority = origin
        .strip_prefix("https://")
        .context("INFERIC_ORIGIN must use HTTPS")?;
    ensure!(
        !authority.is_empty()
            && authority
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b)),
        "INFERIC_ORIGIN must be an HTTPS origin"
    );
    let encryption_key: [u8; 32] = STANDARD
        .decode(std::env::var("INFERIC_CONFIG_KEY").context("set INFERIC_CONFIG_KEY")?)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("INFERIC_CONFIG_KEY must encode 32 bytes"))?;
    let password = std::env::var("INFERIC_DASHBOARD_KEY").context("set INFERIC_DASHBOARD_KEY")?;
    ensure!(
        (24..=256).contains(&password.len())
            && password.bytes().all(|byte| byte.is_ascii_graphic()),
        "INFERIC_DASHBOARD_KEY must be a separate password of 24–256 visible characters"
    );
    let expose_dashboard = match env("INFERIC_PUBLIC_DASHBOARD", "false").as_str() {
        "true" => true,
        "false" => false,
        _ => anyhow::bail!("INFERIC_PUBLIC_DASHBOARD must be true or false"),
    };
    let store = store::Store::open(std::path::Path::new(&env("INFERIC_DB", "inferic.sqlite3")))?;
    let capacity: capacity::CapacitySettings = store.get(capacity::SETTING)?.unwrap_or_default();
    capacity.validate().map_err(anyhow::Error::msg)?;
    let effective = capacity.effective(None);
    let inference: inference::Settings = store.get(inference::SETTING)?.unwrap_or_default();
    inference
        .validate(capacity.worker)
        .map_err(anyhow::Error::msg)?;
    let warm_schedule = store
        .get::<warm_schedule::ScheduleSettings>(warm_schedule::SETTING)?
        .unwrap_or_default()
        .build()?;
    let owner = store.get("owner")?.unwrap_or_else(Uuid::new_v4);
    store.put("owner", &owner)?;
    let idle_secs = store.get("idle_secs")?.unwrap_or(900);
    let startup_warm_secs = store
        .get(startup_warm::SETTING)?
        .unwrap_or(startup_warm::DEFAULT_SECONDS);
    let allocation_timeout_secs = store
        .get(runtime::ALLOCATION_TIMEOUT_SETTING)?
        .unwrap_or(runtime::DEFAULT_ALLOCATION_TIMEOUT_SECS);
    let handoff: inferic_protocol::HandoffSettings =
        store.get(runtime::HANDOFF_SETTING)?.unwrap_or_default();
    handoff.validate().map_err(anyhow::Error::msg)?;
    let paused = store.get("paused")?.unwrap_or(false);
    let manifest = store::cached_manifest(&store)?;
    let staging = if manifest.is_some() {
        store.get("staging_history")?
    } else {
        None
    };
    let migration = runtime::migration::State::load(&store)?;
    let install = store.unseal::<NebiusSetup>(&encryption_key, "provider")?;
    let app = Arc::new(App {
        store,
        benchmark: Mutex::default(),
        metrics: metrics::LiveMetrics::default(),
        replay: replay::ReplayHub::default(),
        encryption_key,
        origin,
        owner,
        installed: tokio::sync::Mutex::new(None),
        checkpoint_keys: Mutex::default(),
        handoff_receipts: Mutex::default(),
        slot: Mutex::new(None),
        candidate: Mutex::default(),
        draining: Mutex::default(),
        migration: Mutex::new(migration),
        ready: watch::channel(None).0,
        manifest: Mutex::new(manifest),
        demand: AtomicUsize::new(0),
        wake: Notify::new(),
        capacity: Mutex::new(capacity),
        replay_budget: Arc::new(journal::ReplayBudget::new(capacity.replay_bytes())),
        inference: Mutex::new(inference),
        admission: capacity::Limit::new(effective.total_requests),
        active: capacity::Limit::new(effective.active_requests),
        paused: AtomicBool::new(paused),
        budget: watch::channel(Default::default()).0,
        installing: AtomicBool::new(false),
        checkpoints_ready: AtomicBool::new(false),
        staging_requested: AtomicBool::new(false),
        idle_secs: Mutex::new(idle_secs),
        startup_warm_secs: Mutex::new(startup_warm_secs),
        startup_warm: Mutex::default(),
        allocation_timeout_secs: Mutex::new(allocation_timeout_secs),
        handoff: Mutex::new(handoff),
        warm_schedule: Mutex::new(warm_schedule),
        status: Mutex::new(Dashboard {
            staging,
            ..Dashboard::default()
        }),
    });
    budget::refresh(&app)?;
    tokio::spawn(budget::monitor(app.clone()));
    tokio::spawn(webhooks::run(app.clone()));
    tokio::spawn(runtime::supervise(app.clone(), install));
    tokio::spawn(metrics::sample(app.clone()));
    tokio::spawn(runtime::refresh_offers(app.clone()));
    let expiration = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            expiration.replay.expire();
            if let Err(error) = expiration.store.expire() {
                tracing::error!(%error, "request timing expiry failed");
            }
        }
    });
    let auth = dashboard_auth::Auth::new(password, expose_dashboard.then(|| app.origin.clone()));
    let mut public = http::public_router(app.clone());
    if expose_dashboard {
        public = public.merge(admin::dashboard_router(app.clone(), auth.clone(), true));
    }
    let admin = admin::dashboard_router(app, auth, false);
    let public_addr: SocketAddr = env("INFERIC_PUBLIC_BIND", "127.0.0.1:8780").parse()?;
    let admin_addr: SocketAddr = env("INFERIC_ADMIN_BIND", "127.0.0.1:8781").parse()?;
    let public_listener = tokio::net::TcpListener::bind(public_addr)
        .await?
        .tap_io(|socket| {
            if let Err(error) = socket.set_nodelay(true) {
                tracing::debug!(%error, "could not disable Nagle on the public connection");
            }
        });
    let admin_listener = tokio::net::TcpListener::bind(admin_addr).await?;
    tracing::info!(%public_addr, %admin_addr, "Inferic listening");
    tokio::try_join!(
        axum::serve(public_listener, public),
        axum::serve(admin_listener, admin)
    )?;
    Ok(())
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| fallback.into())
}

#[cfg(test)]
mod tests;
