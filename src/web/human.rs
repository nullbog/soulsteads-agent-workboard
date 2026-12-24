use super::{Database, Hub, admin_activity, asset, failure, query_as_operator};
use crate::accounts::{self, Accounts, Identity, Role};
use crate::{Command, Error, store::OperatorSession};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const COOKIE: &str = "__Host-workboard-human";
const BINDING: HeaderName = HeaderName::from_static("x-workboard-session-binding");
const LOGIN_BURST: u32 = 8;
const REFILL: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(super) struct Human(Arc<Config>);
struct Config {
    accounts: Accounts,
    origin: String,
    host: String,
    dummy: String,
    workers: Arc<Semaphore>,
    rate: Mutex<(u32, Instant)>,
}

impl Human {
    pub(super) fn new(
        accounts: Accounts,
        address: SocketAddr,
        proxy_origin: Option<String>,
        dev_allow_http_loopback: bool,
    ) -> io::Result<Self> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Human accounts require a loopback listener and --human-origin with one canonical dedicated HTTPS hostname (no trailing slash), or --human-dev-allow-http-loopback for development only",
            )
        };
        if !address.ip().is_loopback() || proxy_origin.is_some() == dev_allow_http_loopback {
            return Err(invalid());
        }
        let proxied = proxy_origin.is_some();
        let origin = proxy_origin.unwrap_or_else(|| format!("http://{address}"));
        let uri: Uri = origin.parse().map_err(|_| invalid())?;
        let host = uri.authority().ok_or_else(invalid)?.as_str();
        if proxied {
            let name = uri
                .host()
                .filter(|host| dedicated_hostname(host))
                .ok_or_else(invalid)?;
            let canonical = match uri.port_u16() {
                Some(0 | 443) => return Err(invalid()),
                Some(port) => format!("https://{name}:{port}"),
                None => format!("https://{name}"),
            };
            if origin != canonical {
                return Err(invalid());
            }
        }
        let host = host.to_string();
        let dummy = accounts::dummy_verifier().map_err(io::Error::other)?;
        Ok(Self(Arc::new(Config {
            accounts,
            origin,
            host,
            dummy,
            workers: Arc::new(Semaphore::new(2)),
            rate: Mutex::new((LOGIN_BURST, Instant::now())),
        })))
    }

    fn same_site(&self, request: &Request, require_origin: bool) -> bool {
        let headers = request.headers();
        let host = single(headers, header::HOST);
        let origin = single(headers, header::ORIGIN);
        matches!(host, Ok(Some(host)) if host == self.0.host)
            && request
                .uri()
                .authority()
                .is_none_or(|host| host.as_str() == self.0.host)
            && match origin {
                Ok(Some(origin)) => origin == self.0.origin,
                Ok(None) => !require_origin,
                Err(()) => false,
            }
    }

    fn admit_login(&self) -> bool {
        let Ok(mut rate) = self.0.rate.lock() else {
            return false;
        };
        let refill =
            (rate.1.elapsed().as_secs() / REFILL.as_secs()).min(u64::from(LOGIN_BURST)) as u32;
        if refill != 0 {
            rate.0 = (rate.0 + refill).min(LOGIN_BURST);
            rate.1 += REFILL * refill;
            if rate.0 == LOGIN_BURST {
                rate.1 = Instant::now();
            }
        }
        if rate.0 == 0 {
            return false;
        }
        rate.0 -= 1;
        true
    }
}

fn dedicated_hostname(host: &str) -> bool {
    host.len() <= 253
        && !host.ends_with(".localhost")
        && host
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| suffix.starts_with(|c: char| c.is_ascii_lowercase()))
        && host.parse::<IpAddr>().is_err()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn single(headers: &HeaderMap, key: HeaderName) -> Result<Option<&str>, ()> {
    let mut matches = headers.get_all(key).iter();
    let first = matches
        .next()
        .map(|value| value.to_str().map_err(|_| ()))
        .transpose()?;
    if matches.next().is_some() {
        return Err(());
    }
    Ok(first)
}
fn browser_token(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut token = None;
    let mut size = 0;
    for header in headers.get_all(header::COOKIE) {
        size += header.len();
        if size > 8192 {
            return Err(());
        }
        for pair in header.to_str().map_err(|_| ())?.split(';') {
            if let Some((name, value)) = pair.trim().split_once('=')
                && name == COOKIE
            {
                if token.is_some() || value.len() != 43 {
                    return Err(());
                }
                token = Some(value);
            }
        }
    }
    Ok(token)
}
// A separate, stable label for the tab. It is never accepted as a credential.
fn binding(token: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"workboard-human-session-binding-v1\0");
    digest.update(token.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.finalize())
}
fn require_binding(headers: &HeaderMap, token: &str) -> Result<(), Denied> {
    match single(headers, BINDING) {
        Ok(Some(label)) if label.len() == 43 && label == binding(token) => Ok(()),
        _ => Err(Denied::Unauthorized),
    }
}
fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(json!({"error":{"message":message}}))).into_response()
}
fn unauthorized() -> Response {
    error(
        StatusCode::UNAUTHORIZED,
        "Human sign-in is required or has expired",
    )
}
fn forbidden() -> Response {
    error(StatusCode::FORBIDDEN, "This request is not permitted")
}
fn unavailable() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Human sign-in is unavailable",
    )
}
fn throttled() -> Response {
    let mut response = error(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many sign-in attempts; try again shortly",
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    response
}
fn with_cookie(mut response: Response, token: &str, age: i64) -> Response {
    let value =
        format!("{COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={age}");
    let mut value = HeaderValue::from_str(&value).expect("cookie is ASCII");
    value.set_sensitive(true);
    response.headers_mut().insert(header::SET_COOKIE, value);
    response
}

pub(super) fn routes() -> Router<Database> {
    let writes = Router::new()
        .route("/api/human/enroll", post(enroll))
        .route("/api/human/login", post(login))
        .route("/api/human/logout", post(logout))
        .layer(DefaultBodyLimit::max(4096))
        .route_layer(middleware::from_fn(check_write_origin));
    let commands = Router::new()
        .route("/api/human/commands", post(command))
        .route_layer(middleware::from_fn(admit_operator))
        // Last layer runs first: require the exact write origin before admission.
        .route_layer(middleware::from_fn(check_write_origin));
    Router::new()
        .merge(writes)
        .merge(commands)
        .route(
            "/human",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../../web/human.html"),
                )
            }),
        )
        .route(
            "/human.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../../web/human.js"),
                )
            }),
        )
        .route("/api/human/enrollment", get(enrollment_state))
        .route("/api/human/session", get(session))
        .route(
            "/api/human/activity",
            get(admin_activity).route_layer(middleware::from_fn(require_activity)),
        )
        .route("/api/human/accounts", get(roster))
}

async fn check_write_origin(
    Extension(human): Extension<Option<Human>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    if request.headers().contains_key(header::AUTHORIZATION) || !human.same_site(&request, true) {
        return forbidden();
    }
    next.run(request).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    code: String,
    username: String,
    password: String,
}

async fn enrollment_state(
    Extension(human): Extension<Option<Human>>,
    request: Request,
) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    if request.headers().contains_key(header::AUTHORIZATION) || !human.same_site(&request, false) {
        return forbidden();
    }
    let Ok(permit) = human.0.workers.clone().try_acquire_owned() else {
        return throttled();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        human.0.accounts.enrollment_pending()
    })
    .await
    {
        Ok(Ok(pending)) => Json(json!({"pending": pending})).into_response(),
        _ => unavailable(),
    }
}

async fn enroll(
    Extension(human): Extension<Option<Human>>,
    input: Result<Json<Enrollment>, JsonRejection>,
) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    let Json(input) = match input {
        Ok(value) => value,
        Err(rejection) => {
            return error(rejection.status(), "Expected a bounded enrollment request");
        }
    };
    let Ok(permit) = human.0.workers.clone().try_acquire_owned() else {
        return throttled();
    };
    if !human.admit_login() {
        return throttled();
    }
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        human
            .0
            .accounts
            .enroll(&input.code, &input.username, &input.password)
    })
    .await
    {
        Ok(Ok(())) => (StatusCode::CREATED, Json(json!({"created":true}))).into_response(),
        Ok(Err(
            accounts::Error::Enrollment | accounts::Error::Username | accounts::Error::Password,
        )) => error(
            StatusCode::BAD_REQUEST,
            "Could not enroll. Check the code, username and password, or request a new code locally.",
        ),
        _ => unavailable(),
    }
}

async fn login(
    Extension(human): Extension<Option<Human>>,
    headers: HeaderMap,
    input: Result<Json<Credentials>, JsonRejection>,
) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    let Json(credentials) = match input {
        Ok(value) => value,
        Err(rejection) => {
            return error(
                rejection.status(),
                "Expected a bounded username/password JSON object",
            );
        }
    };
    let Ok(permit) = human.0.workers.clone().try_acquire_owned() else {
        return throttled();
    };
    if !human.admit_login() {
        return throttled();
    }
    let previous = match browser_token(&headers) {
        Ok(token) => token.map(str::to_owned),
        Err(()) => return error(StatusCode::BAD_REQUEST, "Invalid session cookie"),
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        human.0.accounts.login(
            &credentials.username,
            &credentials.password,
            &human.0.dummy,
            previous.as_deref(),
        )
    })
    .await
    {
        Ok(Ok(token)) => with_cookie(
            Json(json!({"binding":binding(&token)})).into_response(),
            &token,
            accounts::TTL,
        ),
        Ok(Err(accounts::Error::Credentials)) => {
            error(StatusCode::UNAUTHORIZED, "Invalid username or password")
        }
        _ => unavailable(),
    }
}
async fn logout(Extension(human): Extension<Option<Human>>, headers: HeaderMap) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    let token = match browser_token(&headers) {
        Ok(Some(token)) => token,
        Ok(None) => return unauthorized(),
        Err(()) => return error(StatusCode::BAD_REQUEST, "Invalid session cookie"),
    };
    if let Err(denied) = require_binding(&headers, token) {
        return denied.into_response();
    }
    let token = token.to_owned();
    match tokio::task::spawn_blocking(move || human.0.accounts.logout(&token)).await {
        // A delayed logout response must not clear a newer sign-in's cookie.
        Ok(Ok(true)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(false)) => unauthorized(),
        _ => unavailable(),
    }
}

pub(super) enum Denied {
    Unauthorized,
    Forbidden,
    Unavailable,
}
impl IntoResponse for Denied {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => unauthorized(),
            Self::Forbidden => forbidden(),
            Self::Unavailable => unavailable(),
        }
    }
}

pub(super) fn authorize(
    human: Human,
    request: &Request,
    role: Role,
) -> impl Future<Output = Result<Identity, Denied>> + use<> {
    let token = bound_token(&human, request);
    async move {
        let identity = identify(human, token?).await?;
        if role == identity.role {
            Ok(identity)
        } else {
            Err(Denied::Forbidden)
        }
    }
}
pub(super) fn authorize_board(
    human: Human,
    request: &Request,
) -> impl Future<Output = Result<(Identity, Option<OperatorSession>), Denied>> + use<> {
    let token = bound_token(&human, request);
    async move {
        let token = token?;
        let identity = identify(human.clone(), token.clone()).await?;
        let operator = match identity.role {
            Role::BoardViewer => None,
            Role::BoardOperator => Some(OperatorSession::new(human.0.accounts.clone(), token)),
            _ => return Err(Denied::Forbidden),
        };
        Ok((identity, operator))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BoardCommand {
    Existing(Command),
    Private(PrivateBoardCommand),
}

// Named ownership delegation is browser-specific; it is not part of the
// legacy Command schema and cannot be dispatched with an agent credential.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum PrivateBoardCommand {
    ProjectCreatePrivateFor {
        owner: String,
        name: String,
        #[serde(default)]
        description: String,
    },
}

async fn command(
    State(db): State<Database>,
    Extension(operator): Extension<Arc<OperatorSession>>,
    Extension(hub): Extension<Arc<Hub>>,
    headers: HeaderMap,
    input: Result<Json<BoardCommand>, JsonRejection>,
) -> Response {
    let key = match single(&headers, HeaderName::from_static("idempotency-key")) {
        Ok(key) => key.map(str::to_owned),
        Err(()) => return failure(Error::Invalid("Expected one ASCII Idempotency-Key".into())),
    };
    let Json(command) = match input {
        Ok(input) => input,
        Err(rejected) => return error(rejected.status(), "Expected a bounded board command"),
    };
    let response = query_as_operator(db, operator, move |store, authority| match command {
        BoardCommand::Existing(command) => {
            store.execute_as_operator(authority, key.as_deref(), command)
        }
        BoardCommand::Private(PrivateBoardCommand::ProjectCreatePrivateFor {
            owner,
            name,
            description,
        }) => store.create_private_as_operator(authority, key.as_deref(), owner, name, description),
    })
    .await;
    if response.status().is_success() {
        hub.notify();
    }
    response
}

async fn identify(human: Human, token: String) -> Result<Identity, Denied> {
    match tokio::task::spawn_blocking(move || human.0.accounts.identify(&token)).await {
        Ok(Ok(Some(identity))) => Ok(identity),
        Ok(Ok(None)) => Err(Denied::Unauthorized),
        _ => Err(Denied::Unavailable),
    }
}
fn read_token(human: &Human, request: &Request) -> Result<String, Denied> {
    if request.headers().contains_key(header::AUTHORIZATION) || !human.same_site(request, false) {
        return Err(Denied::Forbidden);
    }
    browser_token(request.headers())
        .ok()
        .flatten()
        .map(str::to_owned)
        .ok_or(Denied::Unauthorized)
}
fn bound_token(human: &Human, request: &Request) -> Result<String, Denied> {
    let token = read_token(human, request)?;
    require_binding(request.headers(), &token)?;
    Ok(token)
}
async fn admit_operator(
    Extension(human): Extension<Option<Human>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    let token = match bound_token(&human, &request) {
        Ok(token) => token,
        Err(denied) => return denied.into_response(),
    };
    // Read only the account database before body extraction or the board lock.
    // The operator query still rechecks the live role in its account transaction for
    // execution and replay; this preflight snapshot does not confer authority.
    match identify(human.clone(), token.clone()).await {
        Ok(identity) if identity.role == Role::BoardOperator => {
            request
                .extensions_mut()
                .insert(Arc::new(OperatorSession::new(
                    human.0.accounts.clone(),
                    token,
                )));
            next.run(request).await
        }
        Ok(_) => forbidden(),
        Err(denied) => denied.into_response(),
    }
}
pub(super) fn has_cookie(headers: &HeaderMap) -> bool {
    browser_token(headers).ok().flatten().is_some()
}
async fn require_activity(
    Extension(human): Extension<Option<Human>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    match authorize(human, &request, Role::ActivityReader).await {
        Ok(_) => next.run(request).await,
        Err(denied) => denied.into_response(),
    }
}
async fn session(Extension(human): Extension<Option<Human>>, request: Request) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    let token = match read_token(&human, &request) {
        Ok(token) => token,
        Err(denied) => return denied.into_response(),
    };
    // Label discovery is the sole cookie-only read; it returns no account data.
    // Browsers always send their existing binding and never auto-adopt a label.
    let has_binding = request.headers().contains_key(&BINDING);
    if has_binding && let Err(denied) = require_binding(request.headers(), &token) {
        return denied.into_response();
    }
    let label = binding(&token);
    match identify(human, token).await {
        Ok(identity) if has_binding => {
            Json(json!({"human":identity,"binding":label})).into_response()
        }
        Ok(_) => Json(json!({"binding":label})).into_response(),
        Err(denied) => denied.into_response(),
    }
}
async fn roster(Extension(human): Extension<Option<Human>>, request: Request) -> Response {
    let Some(human) = human else {
        return unavailable();
    };
    let token = match bound_token(&human, &request) {
        Ok(token) => token,
        Err(denied) => return denied.into_response(),
    };
    match tokio::task::spawn_blocking(move || human.0.accounts.roster(&token)).await {
        Ok(Ok(rows)) => Json(json!({"accounts":rows})).into_response(),
        Ok(Err(accounts::Error::Forbidden)) => forbidden(),
        Ok(Err(accounts::Error::Credentials)) => unauthorized(),
        _ => unavailable(),
    }
}
