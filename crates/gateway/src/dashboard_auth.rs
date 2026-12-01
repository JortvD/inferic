use crate::{
    app::Shared,
    http::{ApiError, api_error, internal},
    store::{accounts::Redemption, now},
};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Extension, Json,
    extract::{Path, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

const SESSION_SECONDS: u64 = 24 * 60 * 60;
const INVITE_SECONDS: u64 = 7 * 24 * 60 * 60;
const COOKIE: &str = "inferic_dashboard";

#[derive(Clone)]
pub(crate) struct Auth {
    password: Arc<Zeroizing<String>>,
    public_origin: Option<String>,
    sessions: Arc<Mutex<HashMap<[u8; 32], Session>>>,
    attempts: Arc<Mutex<LoginAttempts>>,
}

#[derive(Default)]
struct LoginAttempts {
    window: u64,
    total: u32,
    by_identity: HashMap<String, u32>,
}

#[derive(Clone)]
struct Session {
    principal: Principal,
    expires_at: Instant,
    secure: bool,
}

#[derive(Clone)]
pub(crate) enum Principal {
    Admin,
    User(String),
}

impl Principal {
    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Admin => None,
            Self::User(username) => Some(username),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Listener {
    pub auth: Auth,
    pub app: Shared,
    pub secure: bool,
}

#[derive(Clone)]
pub(crate) struct Browser {
    auth: Auth,
    origin: String,
    secure: bool,
}

impl Auth {
    pub fn new(password: String, public_origin: Option<String>) -> Self {
        Self {
            password: Arc::new(Zeroizing::new(password)),
            public_origin,
            sessions: Default::default(),
            attempts: Default::default(),
        }
    }

    fn limit(&self, key: &str) -> Result<(), ApiError> {
        let window = now() / 60;
        let mut attempts = self.attempts.lock().unwrap();
        if attempts.window != window {
            *attempts = LoginAttempts {
                window,
                ..Default::default()
            };
        }
        let count = attempts.by_identity.get(key).copied().unwrap_or(0);
        if attempts.total >= 120 || count >= 12 {
            return Err(api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many attempts. Try again shortly.",
            ));
        }
        attempts.total += 1;
        attempts.by_identity.insert(key.to_owned(), count + 1);
        Ok(())
    }

    fn session(&self, headers: &HeaderMap, secure: bool) -> Option<Principal> {
        let digest = cookie_digest(headers)?;
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(&digest)?;
        (session.expires_at > Instant::now() && session.secure == secure)
            .then(|| session.principal.clone())
    }
}

fn cookie_digest(headers: &HeaderMap) -> Option<[u8; 32]> {
    headers.get_all(header::COOKIE).iter().find_map(|value| {
        value.to_str().ok()?.split(';').find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == COOKIE && value.len() == 43).then(|| digest(value))
        })
    })
}

fn digest(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn secret() -> Result<String, ApiError> {
    let mut random = [0; 32];
    OsRng
        .try_fill_bytes(&mut random)
        .map_err(|error| internal(anyhow::anyhow!(error.to_string())))?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

fn cookie(value: &str, max_age: u64, secure: bool) -> String {
    format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

pub(crate) async fn guard(
    State(listener): State<Listener>,
    mut request: Request,
    next: Next,
) -> Response {
    use axum::http::uri::Authority;
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    let origin = if listener.secure {
        let origin = &listener.app.origin;
        if host.is_none() || host != origin.strip_prefix("https://") {
            return StatusCode::FORBIDDEN.into_response();
        }
        origin.clone()
    } else {
        let Some(host) = host
            .and_then(|host| host.parse::<Authority>().ok())
            .filter(|host| matches!(host.host(), "localhost" | "127.0.0.1" | "[::1]"))
        else {
            return StatusCode::FORBIDDEN.into_response();
        };
        format!("http://{host}")
    };
    let safe = matches!(*request.method(), Method::GET | Method::HEAD);
    let response = if !safe
        && headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            != Some(&origin)
    {
        api_error(StatusCode::FORBIDDEN, "Dashboard origin mismatch.").into_response()
    } else {
        let path = request.uri().path();
        let public = matches!(path, "/api/auth/login" | "/api/auth/signup");
        let account_route = matches!(path, "/api/auth/session" | "/api/auth/logout" | "/api/keys")
            || path.starts_with("/api/keys/")
            || (safe
                && (matches!(path, "/api/requests" | "/api/costs")
                    || path.starts_with("/api/requests/")));
        let mut principal = listener.auth.session(request.headers(), listener.secure);
        if let Some(Principal::User(username)) = &principal {
            match listener.app.store.account_enabled(username) {
                Ok(true) => {}
                Ok(false) => principal = None,
                Err(error) => return internal(error).into_response(),
            }
        }
        let denied = if path.starts_with("/api/") && !public {
            match &principal {
                None => Some(api_error(StatusCode::UNAUTHORIZED, "Sign in to Inferic.")),
                Some(Principal::User(_)) if !account_route => Some(api_error(
                    StatusCode::FORBIDDEN,
                    "Administrator access is required.",
                )),
                _ => None,
            }
        } else {
            None
        };
        if let Some(error) = denied {
            error.into_response()
        } else {
            request.extensions_mut().insert(Browser {
                auth: listener.auth,
                origin,
                secure: listener.secure,
            });
            if let Some(principal) = principal {
                request.extensions_mut().insert(principal);
            }
            next.run(request).await
        }
    };
    let mut response = response;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "private, no-store"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, axum::http::HeaderValue::from_static(value));
    }
    response
}

#[derive(Deserialize)]
pub(crate) struct Credentials {
    username: String,
    password: String,
}

fn username(input: &str) -> Option<String> {
    let input = input.trim();
    ((3..=40).contains(&input.len())
        && input
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)))
    .then(|| input.to_ascii_lowercase())
}

fn invalid_login() -> ApiError {
    api_error(StatusCode::UNAUTHORIZED, "Incorrect username or password.")
}

pub(crate) async fn login(
    State(app): State<Shared>,
    Extension(browser): Extension<Browser>,
    headers: HeaderMap,
    Json(input): Json<Credentials>,
) -> Result<impl IntoResponse, ApiError> {
    let username = username(&input.username);
    browser
        .auth
        .limit(username.as_deref().unwrap_or("invalid"))?;
    let username = username.ok_or_else(invalid_login)?;
    let password = Zeroizing::new(input.password);
    if password.len() > 256 {
        return Err(invalid_login());
    }
    let principal = if username == "inferic" {
        if !bool::from(password.as_bytes().ct_eq(browser.auth.password.as_bytes())) {
            return Err(invalid_login());
        }
        Principal::Admin
    } else {
        let stored = app.store.account_hash(&username).map_err(internal)?;
        let valid = tokio::task::spawn_blocking(move || {
            const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZS1kdW1teS1zYWx0$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
            let hash = PasswordHash::new(stored.as_deref().unwrap_or(DUMMY_HASH)).ok();
            let matches = hash.is_some_and(|hash| Argon2::default().verify_password(password.as_bytes(), &hash).is_ok());
            matches && stored.is_some()
        }).await.map_err(|error| internal(error.into()))?;
        if !valid || !app.store.account_enabled(&username).map_err(internal)? {
            return Err(invalid_login());
        }
        Principal::User(username)
    };
    start_session(&app, &browser, &headers, principal)
}

fn session_view(app: &Shared, principal: &Principal) -> Value {
    json!({
        "role": if principal.owner().is_none() { "admin" } else { "user" },
        "username": principal.owner().unwrap_or("inferic"),
        "gateway": format!("{}/v1", app.origin),
    })
}

fn start_session(
    app: &Shared,
    browser: &Browser,
    headers: &HeaderMap,
    principal: Principal,
) -> Result<([(axum::http::HeaderName, String); 1], Json<Value>), ApiError> {
    let token = secret()?;
    let view = session_view(app, &principal);
    let mut sessions = browser.auth.sessions.lock().unwrap();
    let now = Instant::now();
    sessions.retain(|_, session| session.expires_at > now);
    if let Some(previous) = cookie_digest(headers) {
        sessions.remove(&previous);
    }
    sessions.insert(
        digest(&token),
        Session {
            principal,
            expires_at: now + Duration::from_secs(SESSION_SECONDS),
            secure: browser.secure,
        },
    );
    Ok((
        [(
            header::SET_COOKIE,
            cookie(&token, SESSION_SECONDS, browser.secure),
        )],
        Json(view),
    ))
}

pub(crate) async fn current(
    State(app): State<Shared>,
    Extension(principal): Extension<Principal>,
) -> Json<Value> {
    Json(session_view(&app, &principal))
}

pub(crate) async fn logout(
    Extension(browser): Extension<Browser>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Some(digest) = cookie_digest(&headers) {
        browser.auth.sessions.lock().unwrap().remove(&digest);
    }
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, cookie("", 0, browser.secure))],
    )
}

#[derive(Deserialize)]
pub(crate) struct Signup {
    token: String,
    #[serde(flatten)]
    credentials: Credentials,
}

pub(crate) async fn signup(
    State(app): State<Shared>,
    Extension(browser): Extension<Browser>,
    headers: HeaderMap,
    Json(input): Json<Signup>,
) -> Result<impl IntoResponse, ApiError> {
    browser.auth.limit("#signup")?;
    let username = username(&input.credentials.username)
        .filter(|username| username != "inferic")
        .ok_or_else(|| {
            api_error(
                StatusCode::BAD_REQUEST,
                "Use 3–40 letters, numbers, hyphens, or underscores for your username.",
            )
        })?;
    let password = Zeroizing::new(input.credentials.password);
    if !(12..=256).contains(&password.len()) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Use a password of at least 12 characters and at most 256 bytes.",
        ));
    }
    if input.token.len() != 43 {
        return Err(invite_unavailable());
    }
    let hash = tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|hash| hash.to_string())
            .map_err(|error| anyhow::anyhow!(error.to_string()))
    })
    .await
    .map_err(|error| internal(error.into()))?
    .map_err(internal)?;
    match app
        .store
        .redeem_invite(&digest(&input.token), &username, &hash)
        .map_err(internal)?
    {
        Redemption::Created => start_session(&app, &browser, &headers, Principal::User(username)),
        Redemption::Unavailable => Err(invite_unavailable()),
        Redemption::UsernameTaken => Err(api_error(
            StatusCode::CONFLICT,
            "That username is already in use.",
        )),
    }
}

fn invite_unavailable() -> ApiError {
    api_error(
        StatusCode::GONE,
        "This invitation has expired, been revoked, or already been used.",
    )
}

pub(crate) async fn list_users(State(app): State<Shared>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({
        "users": app.store.accounts().map_err(internal)?,
        "invites": app.store.invites().map_err(internal)?,
    })))
}

pub(crate) async fn create_invite(
    State(app): State<Shared>,
    Extension(browser): Extension<Browser>,
) -> Result<impl IntoResponse, ApiError> {
    let token = secret()?;
    let id = Uuid::new_v4();
    let expires_at = now() + INVITE_SECONDS;
    app.store
        .create_invite(&digest(&token), &id.to_string(), expires_at as i64)
        .map_err(internal)?;
    let origin = browser
        .auth
        .public_origin
        .as_deref()
        .unwrap_or(&browser.origin);
    Ok((
        StatusCode::CREATED,
        Json(json!({ "url": format!("{origin}/signup#invite={token}"), "expires_at": expires_at })),
    ))
}

pub(crate) async fn revoke_invite(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    if !app.store.revoke_invite(&id.to_string()).map_err(internal)? {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Pending invitation not found.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn disable_user(
    State(app): State<Shared>,
    Extension(browser): Extension<Browser>,
    Path(username): Path<String>,
) -> Result<StatusCode, ApiError> {
    if !app.store.disable_account(&username).map_err(internal)? {
        return Err(api_error(StatusCode::NOT_FOUND, "Account not found."));
    }
    browser
        .auth
        .sessions
        .lock()
        .unwrap()
        .retain(|_, session| session.principal.owner() != Some(&username));
    Ok(StatusCode::NO_CONTENT)
}
