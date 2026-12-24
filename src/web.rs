//! Embedded observer dashboard and authenticated agent HTTP access.
mod human;

use crate::accounts::{Accounts, Identity};
use crate::store::{BoardRead, OperatorSession};
use crate::{Agent, Command, Error, Event, Store, redact_leases, webhooks::Database};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event as Sse, KeepAlive, Sse as SseResponse},
    },
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    convert::Infallible,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;

#[cfg(unix)]
mod manager_login;

/// How often a stream re-checks the log for writes made by other processes.
const STREAM_POLL: Duration = Duration::from_secs(1);

/// Wakes push consumers (event streams and webhook delivery) after a write, and
/// tells open streams to finish when the server shuts down.
pub struct Hub {
    wake: watch::Sender<u64>,
    closing: AtomicBool,
}
impl Hub {
    pub fn new() -> Self {
        Self {
            wake: watch::channel(0).0,
            closing: AtomicBool::new(false),
        }
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.wake.subscribe()
    }
    pub fn notify(&self) {
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.notify();
    }
    fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }
}
impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}
/// Agent streams keep the key to check revocation. The viewer verifier is
/// fixed at startup, and viewer streams end on server shutdown.
#[derive(Clone)]
enum Session {
    Agent(Agent, String),
    BoardViewer,
    Human(Identity, Option<Arc<OperatorSession>>),
}

#[derive(Default, Deserialize)]
struct StreamQuery {
    project: Option<String>,
    after: Option<i64>,
}
#[derive(Default, Deserialize)]
struct Browse {
    project: Option<String>,
    before: Option<i64>,
}

pub fn router(store: Store) -> Router {
    shared_router(Arc::new(Mutex::new(store)), Arc::new(Hub::new()))
}
/// Builds the application over a database and hub that other tasks, such as
/// webhook delivery, also use.
pub fn shared_router(db: Database, hub: Arc<Hub>) -> Router {
    configured_router(db, hub, None)
}
fn configured_router(db: Database, hub: Arc<Hub>, human: Option<human::Human>) -> Router {
    router_with_access(
        db,
        hub,
        ActivityAdmin(std::env::var("WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256").ok()),
        BoardViewer(std::env::var("WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256").ok()),
        human,
    )
}

#[derive(Clone)]
struct ActivityAdmin(Option<String>);
#[derive(Clone)]
struct BoardViewer(Option<String>);

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

fn configured_key_matches(hash: Option<&str>, prefix: &str, headers: &HeaderMap) -> bool {
    use hmac::{Hmac, Mac};
    use sha2::{Digest, Sha256};
    fn hex(s: &str) -> bool {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
    let Some(expected) = hash.filter(|s| hex(s)) else {
        return false;
    };
    let Some(token) = bearer(headers).filter(|s| s.strip_prefix(prefix).is_some_and(hex)) else {
        return false;
    };
    let actual = format!("{:x}", Sha256::digest(token.as_bytes()));
    // Verify fixed-size tags rather than using a short-circuiting comparison.
    let mut mac = Hmac::<Sha256>::new_from_slice(b"workboard configured key verifier v1").unwrap();
    let mut check = mac.clone();
    mac.update(expected.as_bytes());
    check.update(actual.as_bytes());
    check.verify_slice(&mac.finalize().into_bytes()).is_ok()
}

#[cfg(unix)]
fn router_with_manager(
    db: Database,
    hub: Arc<Hub>,
    admin: ActivityAdmin,
    viewer: BoardViewer,
    human: Option<human::Human>,
    launch: Option<manager_login::Launch>,
) -> Router {
    use axum::http::Method;
    let has_human_accounts = human.is_some();
    let app = router_with_access(db, hub, admin, viewer, human);
    let Some(launch) = launch else {
        return app;
    };
    let launch_for_request = launch.clone();
    let read_only = ["/api/session", "/api/overview", "/api/activity"];
    // Translate only the allowlisted GET routes after the regular router has
    // selected its dashboard middleware. Agent and admin routes are unchanged.
    app.merge(launch.browser())
        .layer(middleware::from_fn(
            move |mut req: axum::extract::Request, next: Next| {
                let launch = launch_for_request.clone();
                async move {
                    let path = req.uri().path();
                    let index = req.method() == Method::GET && path == "/";
                    if req.method() == Method::GET
                        && (read_only.contains(&path) || path.starts_with("/api/issues/"))
                        && launch.accepts(req.headers())
                    {
                        req.extensions_mut().insert(ManagerViewer);
                    }
                    if index {
                        let index = launch.index(include_str!("../web/index.html"));
                        let index = if has_human_accounts {
                            index.replacen("<body>", "<body data-human-auth>", 1)
                        } else {
                            index
                        };
                        return asset("text/html; charset=utf-8", index).into_response();
                    }
                    next.run(req).await
                }
            },
        ))
        .layer(middleware::from_fn(headers))
}

#[cfg(unix)]
#[derive(Clone)]
struct ManagerViewer;

fn router_with_access(
    db: Database,
    hub: Arc<Hub>,
    admin: ActivityAdmin,
    viewer: BoardViewer,
    human: Option<human::Human>,
) -> Router {
    // Keep the configured viewer credential off agent-only command routes.
    let agent_api = Router::new()
        .route(
            "/schema",
            get(|| async { Json(crate::mcp::command_schema()) }),
        )
        .route("/commands", post(command))
        .route_layer(middleware::from_fn_with_state(db.clone(), authenticate));
    let dashboard_api = Router::new()
        .route("/session", get(session))
        .route("/overview", get(overview))
        .route("/activity", get(activity))
        .route("/issues/{key}", get(issue))
        .route("/issues/{key}/events", get(issue_activity))
        .route("/issues/{key}/comments", get(comments))
        .route_layer(middleware::from_fn_with_state(
            db.clone(),
            authenticate_board,
        ))
        .layer(Extension(viewer.clone()));
    // Human board viewers poll; the legacy stream only accepts its existing keys.
    let stream_api = Router::new()
        .route("/events/stream", get(stream))
        .route_layer(middleware::from_fn_with_state(
            db.clone(),
            authenticate_dashboard,
        ))
        .layer(Extension(viewer));
    // Explicit read allowlist: no agent session, command schema, or command dispatch.
    let admin_api = Router::new()
        .route("/overview", get(overview))
        .route("/activity", get(admin_activity))
        .route("/issues/{key}", get(issue))
        .route("/issues/{key}/events", get(issue_activity))
        .route("/issues/{key}/comments", get(comments))
        .route_layer(middleware::from_fn_with_state(admin, authenticate_admin));
    let has_human_accounts = human.is_some();
    let human_api = if has_human_accounts {
        human::routes()
    } else {
        Router::new()
    };
    Router::new()
        .route(
            "/",
            get(move || async move {
                let index = include_str!("../web/index.html");
                if has_human_accounts {
                    asset(
                        "text/html; charset=utf-8",
                        index.replacen("<body>", "<body data-human-auth>", 1),
                    )
                    .into_response()
                } else {
                    asset("text/html; charset=utf-8", index).into_response()
                }
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/board-bookmark.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/board-bookmark.js"),
                )
            }),
        )
        .route(
            "/styles.css",
            get(|| async { asset("text/css; charset=utf-8", include_str!("../web/styles.css")) }),
        )
        .route(
            "/favicon.svg",
            get(|| async { asset("image/svg+xml", include_str!("../web/favicon.svg")) }),
        )
        .nest("/api", dashboard_api.merge(agent_api).merge(stream_api))
        .merge(human_api)
        .nest("/api/admin", admin_api)
        .route(
            "/admin/activity",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../web/admin-activity.html"),
                )
            }),
        )
        .route(
            "/admin/activity.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/admin-activity.js"),
                )
            }),
        )
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error":{"code":"not_found","message":"route not found"}})),
            )
        })
        .with_state(db)
        .layer(Extension(hub))
        .layer(Extension(human))
        .layer(middleware::from_fn(headers))
}
fn asset(content_type: &'static str, body: impl IntoResponse) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, content_type)], body)
}
async fn headers(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}
fn unauthorized() -> Response {
    (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE,"Bearer")], Json(json!({"error":{"code":"unauthorized","message":"A valid API key for an active agent is required"}}))).into_response()
}
async fn session(Extension(session): Extension<Session>) -> Json<Value> {
    Json(match session {
        Session::Agent(agent, _) => json!({"agent":agent}),
        Session::BoardViewer => json!({"role":"board_viewer"}),
        Session::Human(identity, _) => json!({"human":identity}),
    })
}

async fn authenticate_board(
    state: State<Database>,
    viewer: Extension<BoardViewer>,
    Extension(human): Extension<Option<human::Human>>,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    if let Some(human) = human
        && !request.headers().contains_key(header::AUTHORIZATION)
        && human::has_cookie(request.headers())
    {
        match human::authorize_board(human, &request).await {
            Ok((identity, operator)) => {
                request
                    .extensions_mut()
                    .insert(Session::Human(identity, operator.map(Arc::new)));
                next.run(request).await
            }
            Err(denied) => denied.into_response(),
        }
    } else {
        authenticate_dashboard(state, viewer, request, next).await
    }
}

async fn authenticate_dashboard(
    state: State<Database>,
    Extension(viewer): Extension<BoardViewer>,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    #[cfg(unix)]
    if request.extensions().get::<ManagerViewer>().is_some() {
        request.extensions_mut().insert(Session::BoardViewer);
        return next.run(request).await;
    }
    if configured_key_matches(viewer.0.as_deref(), "wbv_", request.headers()) {
        request.extensions_mut().insert(Session::BoardViewer);
        next.run(request).await
    } else {
        authenticate(state, request, next).await
    }
}

async fn authenticate_admin(
    State(admin): State<ActivityAdmin>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    if configured_key_matches(admin.0.as_deref(), "wba_", request.headers()) {
        next.run(request).await
    } else {
        unauthorized()
    }
}

async fn authenticate(
    State(db): State<Database>,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    let Some(token) = bearer(request.headers())
        .filter(|s| !s.starts_with("wbv_"))
        .map(str::to_owned)
    else {
        return unauthorized();
    };
    let held = token.clone();
    let result = tokio::task::spawn_blocking(move || {
        db.lock()
            .map_err(|_| ())
            .and_then(|s| s.authenticate(&token).map_err(|_| ()))
    })
    .await;
    match result {
        Ok(Ok(Some(agent))) => {
            request.extensions_mut().insert(Session::Agent(agent, held));
            next.run(request).await
        }
        Ok(Ok(None)) => unauthorized(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":{"code":"internal","message":"Authentication unavailable"}})),
        )
            .into_response(),
    }
}
fn failure(error: Error) -> Response {
    if matches!(error, Error::Unauthorized) {
        return unauthorized();
    }
    let status = match error {
        Error::Forbidden(_) => StatusCode::FORBIDDEN,
        Error::HumanUnauthorized => StatusCode::UNAUTHORIZED,
        Error::HumanUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        Error::NotFound(_) => StatusCode::NOT_FOUND,
        Error::Invalid(_) => StatusCode::BAD_REQUEST,
        Error::Conflict(_) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({"error":error.json()}))).into_response()
}
async fn query(
    db: Database,
    redact: bool,
    f: impl FnOnce(&mut Store) -> Result<Value, Error> + Send + 'static,
) -> Response {
    query_replayable(db, redact, move |s| f(s).map(|v| (v, false))).await
}
/// Like `query`, marking answers that were replayed from an earlier identical request.
async fn query_replayable(
    db: Database,
    redact: bool,
    f: impl FnOnce(&mut Store) -> Result<(Value, bool), Error> + Send + 'static,
) -> Response {
    board_response(redact, move || with_board(&db, f)).await
}

fn with_board<T>(
    db: &Database,
    f: impl FnOnce(&mut Store) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut store = db
        .lock()
        .map_err(|_| Error::Invalid("observer unavailable".into()))?;
    f(&mut store)
}

async fn query_as_operator(
    db: Database,
    operator: Arc<OperatorSession>,
    f: impl FnOnce(&mut Store, &crate::accounts::AuthorizedOperator<'_>) -> Result<(Value, bool), Error>
    + Send
    + 'static,
) -> Response {
    // Reserve and validate the account first. Keep it reserved while waiting
    // for the board and through the snapshot, write commit, or receipt replay.
    board_response(true, move || {
        operator.protect(|authority| with_board(&db, |store| f(store, authority)))
    })
    .await
}

async fn board_response(
    redact: bool,
    f: impl FnOnce() -> Result<(Value, bool), Error> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok((mut value, replayed))) => {
            if redact {
                redact_leases(&mut value);
            }
            let mut response = Json(value).into_response();
            if replayed {
                response
                    .headers_mut()
                    .insert("idempotent-replayed", HeaderValue::from_static("true"));
            }
            response
        }
        Ok(Err(error)) => failure(error),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":{"code":"internal","message":"observer unavailable"}})),
        )
            .into_response(),
    }
}
async fn query_board(
    db: Database,
    session: Option<Extension<Session>>,
    f: impl FnOnce(&mut Store, BoardRead<'_>) -> Result<Value, Error> + Send + 'static,
) -> Response {
    match session.map(|e| e.0) {
        Some(Session::Human(_, Some(operator))) => {
            query_as_operator(db, operator, move |store, authority| {
                f(
                    store,
                    BoardRead::Operator {
                        _authority: authority,
                    },
                )
                .map(|value| (value, false))
            })
            .await
        }
        Some(Session::Agent(_, token)) => {
            query(db, true, move |store| {
                f(store, BoardRead::Key(Some(&token)))
            })
            .await
        }
        _ => query(db, true, move |store| f(store, BoardRead::Key(None))).await,
    }
}
async fn overview(
    State(db): State<Database>,
    session: Option<Extension<Session>>,
    Query(q): Query<Browse>,
) -> Response {
    query_board(db, session, move |s, reader| {
        s.observation_as(reader, q.project.as_deref())
    })
    .await
}
async fn activity(
    State(db): State<Database>,
    session: Option<Extension<Session>>,
    Query(q): Query<Browse>,
) -> Response {
    query_board(db, session, move |s, reader| {
        s.observation_activity_as(reader, q.project.as_deref(), None, q.before)
    })
    .await
}
async fn admin_activity(State(db): State<Database>, Query(q): Query<Browse>) -> Response {
    query(db, true, move |s| s.admin_activity(q.before)).await
}

async fn issue(
    State(db): State<Database>,
    session: Option<Extension<Session>>,
    Path(key): Path<String>,
) -> Response {
    query_board(db, session, move |s, reader| {
        s.observation_issue_as(reader, &key)
    })
    .await
}
async fn issue_activity(
    State(db): State<Database>,
    session: Option<Extension<Session>>,
    Path(key): Path<String>,
    Query(q): Query<Browse>,
) -> Response {
    query_board(db, session, move |s, reader| {
        s.observation_activity_as(reader, None, Some(&key), q.before)
    })
    .await
}
async fn comments(
    State(db): State<Database>,
    session: Option<Extension<Session>>,
    Path(key): Path<String>,
    Query(q): Query<Browse>,
) -> Response {
    query_board(db, session, move |s, reader| {
        s.observation_comments_as(reader, &key, q.before)
    })
    .await
}
async fn command(
    State(db): State<Database>,
    Extension(session): Extension<Session>,
    Extension(hub): Extension<Arc<Hub>>,
    headers: HeaderMap,
    Json(command): Json<Command>,
) -> Response {
    let Session::Agent(_, token) = session else {
        return unauthorized();
    };
    if command.is_operator_only() {
        return (StatusCode::FORBIDDEN, Json(json!({"error":{"code":"forbidden","message":"Manage API keys and webhooks locally through the CLI or MCP"}}))).into_response();
    }
    let key = match headers.get("idempotency-key").map(|v| v.to_str()) {
        None => None,
        Some(Ok(key)) => Some(key.to_owned()),
        Some(Err(_)) => {
            return failure(Error::Invalid("Idempotency-Key must be plain ASCII".into()));
        }
    };
    let response = query_replayable(db, false, move |s| {
        s.execute_with_api_key(&token, key.as_deref(), command)
    })
    .await;
    if response.status().is_success() {
        hub.notify();
    }
    response
}

struct StreamState {
    db: Database,
    hub: Arc<Hub>,
    wake: watch::Receiver<u64>,
    agent_token: Option<String>,
    project: Option<String>,
    cursor: i64,
    pending: VecDeque<Event>,
}
/// Server-sent events for everything that happens on the board.
///
/// A new stream carries only future events; `after` (or the `Last-Event-ID` header
/// that browsers resend on reconnect) resumes from an event id, with `after=0`
/// replaying the whole log. Each message's `id` is the event id, its `event` is the
/// action, and its `data` is the event as JSON with lease tokens removed. The
/// stream ends if the agent key is revoked or the web service shuts down.
async fn stream(
    State(db): State<Database>,
    Extension(hub): Extension<Arc<Hub>>,
    Extension(session): Extension<Session>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Response {
    let agent_token = match session {
        Session::Agent(_, token) => Some(token),
        Session::BoardViewer => None,
        Session::Human(..) => return unauthorized(),
    };
    let resume = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok());
    // Subscribing first means a write landing during setup still wakes the stream.
    let wake = hub.subscribe();
    let start = {
        let (db, project, after, token) = (
            db.clone(),
            q.project.clone(),
            resume.or(q.after),
            agent_token.clone(),
        );
        tokio::task::spawn_blocking(move || {
            db.lock()
                .map_err(|_| Error::Invalid("stream unavailable".into()))?
                .stream_cursor_as(token.as_deref(), project.as_deref(), after)
        })
        .await
    };
    let cursor = match start {
        Ok(Ok(cursor)) => cursor,
        Ok(Err(error)) => return failure(error),
        Err(_) => {
            return failure(Error::Invalid("stream unavailable".into()));
        }
    };
    let state = StreamState {
        db,
        hub,
        wake,
        agent_token,
        project: q.project,
        cursor,
        pending: VecDeque::new(),
    };
    let events = futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(event) = st.pending.pop_front() {
                st.cursor = event.id;
                let mut value = serde_json::to_value(&event).unwrap_or(Value::Null);
                redact_leases(&mut value);
                let message = Sse::default()
                    .id(event.id.to_string())
                    .event(event.action)
                    .data(value.to_string());
                return Some((Ok::<_, Infallible>(message), st));
            }
            if st.hub.closing() {
                return None;
            }
            let (db, token, project, cursor) = (
                st.db.clone(),
                st.agent_token.clone(),
                st.project.clone(),
                st.cursor,
            );
            let fetched = tokio::task::spawn_blocking(move || {
                let store = db.lock().ok()?;
                store
                    .events_after_as(token.as_deref(), project.as_deref(), cursor, 100)
                    .ok()
            })
            .await
            .ok()
            .flatten();
            match fetched {
                None => return None,
                Some(events) if !events.is_empty() => st.pending.extend(events),
                Some(_) => {
                    tokio::select! {
                        changed = st.wake.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(STREAM_POLL).await;
                            }
                        }
                        _ = tokio::time::sleep(STREAM_POLL) => {}
                    }
                }
            }
        }
    });
    SseResponse::new(events)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keepalive"),
        )
        .into_response()
}

pub async fn serve(store: Store, address: SocketAddr) -> std::io::Result<()> {
    serve_with_accounts(store, address, None, None, false).await
}

pub async fn serve_with_accounts(
    store: Store,
    address: SocketAddr,
    accounts: Option<Accounts>,
    proxy_origin: Option<String>,
    dev_allow_http_loopback: bool,
) -> std::io::Result<()> {
    if accounts.is_some() && !address.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Human accounts require a loopback listener",
        ));
    }
    let listener = tokio::net::TcpListener::bind(address).await?;
    let human = accounts
        .map(|accounts| {
            human::Human::new(
                accounts,
                listener.local_addr()?,
                proxy_origin,
                dev_allow_http_loopback,
            )
        })
        .transpose()?;
    eprintln!(
        "Agent Workboard · http://{} · {}",
        listener.local_addr()?,
        if human.is_some() {
            "sign-in or API key required"
        } else {
            "API key required"
        },
    );
    let db = Arc::new(Mutex::new(store));
    let hub = Arc::new(Hub::new());
    #[cfg(unix)]
    let (app, issuer) = {
        let viewer = BoardViewer(std::env::var("WORKBOARD_DASHBOARD_VIEWER_KEY_SHA256").ok());
        let (launch, issuer) =
            match manager_login::Launch::configure(listener.local_addr()?, viewer.clone())? {
                Some((launch, socket)) => {
                    let router = launch.issuer();
                    (
                        Some(launch),
                        Some(tokio::spawn(
                            async move { axum::serve(socket, router).await },
                        )),
                    )
                }
                None => (None, None),
            };
        (
            router_with_manager(
                db.clone(),
                hub.clone(),
                ActivityAdmin(std::env::var("WORKBOARD_ACTIVITY_ADMIN_KEY_SHA256").ok()),
                viewer,
                human,
                launch,
            ),
            issuer,
        )
    };
    #[cfg(not(unix))]
    let app = configured_router(db.clone(), hub.clone(), human);
    let delivery = tokio::spawn(crate::webhooks::run(db, hub.subscribe()));
    let closing = hub;
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            // Open event streams would otherwise keep the server from stopping.
            closing.close();
        })
        .await;
    delivery.abort();
    #[cfg(unix)]
    if let Some(issuer) = issuer {
        issuer.abort();
        let _ = issuer.await;
    }
    result
}

#[cfg(test)]
mod admin_tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    #[tokio::test]
    async fn account_writer_contention_does_not_block_board_workers() {
        use crate::accounts::{Change, Role};
        use rusqlite::{Connection, TransactionBehavior};
        use std::os::unix::fs::DirBuilderExt;

        const PASSWORD: &str = "synthetic operator password";
        const HOST: &str = "127.0.0.1:9012";
        const ORIGIN: &str = "http://127.0.0.1:9012";
        let dir = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        let account_dir = dir.path().join("humans");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&account_dir)
            .unwrap();
        Accounts::bootstrap(&account_dir, "admin", PASSWORD).unwrap();
        let mut accounts = Accounts::open(&account_dir).unwrap();
        accounts
            .change(
                "admin",
                PASSWORD,
                "planner",
                Change::Create(Role::BoardOperator, PASSWORD),
            )
            .unwrap();

        let (waiting, mut waits) = tokio::sync::mpsc::unbounded_channel();
        let (resume, resumes) = std::sync::mpsc::channel();
        let resumes = Mutex::new(resumes);
        accounts.on_operator_contention(move || {
            waiting.send(()).unwrap();
            resumes
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        });
        let human = human::Human::new(accounts, HOST.parse().unwrap(), None, true).unwrap();
        let mut store = Store::open(dir.path().join("board.db"))
            .unwrap()
            .allow_private_project_creation();
        let mut apply = |command| {
            store
                .execute("worker", serde_json::from_value(command).unwrap())
                .unwrap()
        };
        apply(json!({"op":"agent_register","id":"worker","name":"Worker"}));
        apply(json!({"op":"project_create","key":"QA","name":"Public project"}));
        apply(json!({"op":"issue_create","project":"QA","kind":"task","title":"Worker issue"}));
        let key = apply(json!({"op":"api_key_create","agent":"worker","label":"Worker key"}));
        let key = key["api_key"].as_str().unwrap();
        let app = router_with_access(
            Arc::new(Mutex::new(store)),
            Arc::new(Hub::new()),
            ActivityAdmin(None),
            BoardViewer(None),
            Some(human),
        );
        let browser = |method, path| {
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
        };
        let login = app
            .clone()
            .oneshot(
                browser("POST", "/api/human/login")
                    .body(Body::from(
                        json!({"username":"planner","password":PASSWORD}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login.status(), 200);
        let cookie = login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let login: Value =
            serde_json::from_slice(&to_bytes(login.into_body(), 512).await.unwrap()).unwrap();
        let binding = login["binding"].as_str().unwrap();
        let mut admin = Connection::open(account_dir.join("accounts.sqlite3")).unwrap();
        let mut stalled = Vec::new();
        for (method, path, data) in [
            ("GET", "/api/overview", Value::Null),
            (
                "POST",
                "/api/human/commands",
                json!({"op":"comment_add","key":"QA-1","body":"Operator comment"}),
            ),
            (
                "POST",
                "/api/human/commands",
                json!({"op":"project_create_private_for","owner":"worker","name":"Restricted project"}),
            ),
        ] {
            let account_write = admin
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            assert_eq!(
                account_write
                    .execute(
                        "UPDATE accounts SET generation=generation+1 WHERE username='admin'",
                        []
                    )
                    .unwrap(),
                1
            );
            let request = browser(method, path)
                .header(header::COOKIE, &cookie)
                .header("X-Workboard-Session-Binding", binding)
                .body(Body::from(data.to_string()))
                .unwrap();
            let operator = tokio::spawn(app.clone().oneshot(request));
            tokio::time::timeout(Duration::from_secs(5), waits.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(!operator.is_finished());

            let worker = app.clone().oneshot(
                Request::post("/api/commands")
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"op":"comment_add","key":"QA-1","body":"Worker made progress"}"#,
                    ))
                    .unwrap(),
            );
            let progress = tokio::time::timeout(Duration::from_secs(2), worker).await;
            account_write.commit().unwrap();
            resume.send(()).unwrap();
            let response = operator.await.unwrap().unwrap();
            assert_eq!(response.status(), 200, "{method} {path}: {data}");
            match progress {
                Ok(response) => {
                    let response = response.unwrap();
                    assert_eq!(response.status(), 200);
                    let value: Value = serde_json::from_slice(
                        &to_bytes(response.into_body(), 4096).await.unwrap(),
                    )
                    .unwrap();
                    assert_eq!(value["actor"], "worker");
                }
                Err(_) => stalled.push((method, path, data)),
            }
        }
        assert!(
            stalled.is_empty(),
            "worker stalled during account contention: {stalled:?}"
        );
    }

    #[tokio::test]
    async fn dashboard_viewer_is_read_only_and_has_no_agent_identity() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Mutex::new(
            Store::open(dir.path().join("board.db")).unwrap(),
        ));
        let viewer = format!("wbv_{}", "a".repeat(64));
        let activity = format!("wba_{}", "b".repeat(64));
        let hash = |token: &str| Some(format!("{:x}", Sha256::digest(token.as_bytes())));
        let app = |viewer_hash| {
            router_with_access(
                db.clone(),
                Arc::new(Hub::new()),
                ActivityAdmin(hash(&activity)),
                BoardViewer(viewer_hash),
                None,
            )
        };
        let request = |method: &str, uri: &str, token: &str| {
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"op":"agent_register","id":"denied","name":"Denied"}"#,
                ))
                .unwrap()
        };
        let enabled = app(hash(&viewer));
        let response = enabled
            .clone()
            .oneshot(request("GET", "/api/session", &viewer))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let json: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 512).await.unwrap()).unwrap();
        assert_eq!(json, serde_json::json!({"role":"board_viewer"}));
        for (method, path, token, status) in [
            ("GET", "/api/overview", viewer.as_str(), 200),
            ("GET", "/api/schema", viewer.as_str(), 401),
            ("POST", "/api/commands", viewer.as_str(), 401),
            ("GET", "/api/admin/activity", viewer.as_str(), 401),
            ("GET", "/api/session", activity.as_str(), 401),
            ("GET", "/api/admin/activity", activity.as_str(), 200),
        ] {
            assert_eq!(
                enabled
                    .clone()
                    .oneshot(request(method, path, token))
                    .await
                    .unwrap()
                    .status(),
                status,
                "{method} {path}"
            );
        }
        for disabled in [None, Some("invalid digest".into()), hash(&activity)] {
            assert_eq!(
                app(disabled)
                    .oneshot(request("GET", "/api/session", &viewer))
                    .await
                    .unwrap()
                    .status(),
                401
            );
        }
        let overview = db.lock().unwrap().observation(None).unwrap();
        assert_eq!(overview["agents"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn both_dashboards_use_the_public_workboard_favicon() {
        let app = router(Store::open(":memory:").unwrap());
        for path in ["/", "/admin/activity", "/favicon.svg"] {
            let response = app
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let content_type = response.headers()[header::CONTENT_TYPE].clone();
            let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            if path == "/favicon.svg" {
                assert_eq!(content_type, "image/svg+xml");
                assert_eq!(body.as_ref(), include_bytes!("../web/favicon.svg"));
            } else {
                let page = std::str::from_utf8(&body).unwrap();
                assert!(page.contains(r#"rel="icon" type="image/svg+xml" href="/favicon.svg""#));
                if path == "/" {
                    assert!(page.contains(
                        r#"class="brand-mark" src="/favicon.svg" width="36" height="36" alt="""#
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn activity_admin_reads_all_actors_but_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("board.db")).unwrap();
        for actor in ["agent-a", "agent-b"] {
            let command = serde_json::from_value(json!({
                "op": "agent_register", "id": actor, "name": "Fixture agent"
            }))
            .unwrap();
            store.execute(actor, command).unwrap();
        }
        for i in 0..100 {
            let actor = if i % 2 == 0 { "agent-a" } else { "agent-b" };
            let command = serde_json::from_value(json!({
                "op": "agent_register", "id": format!("fixture-{i}"), "name": "Fixture"
            }))
            .unwrap();
            store.execute(actor, command).unwrap();
        }
        let token = format!("wba_{}", "a".repeat(64));
        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        let db = Arc::new(Mutex::new(store));
        let app = router_with_access(
            db.clone(),
            Arc::new(Hub::new()),
            ActivityAdmin(Some(hash)),
            BoardViewer(None),
            None,
        );
        let disabled = router_with_access(
            db,
            Arc::new(Hub::new()),
            ActivityAdmin(None),
            BoardViewer(None),
            None,
        );
        async fn call(app: &Router, method: &str, uri: &str, token: &str) -> Response {
            app.clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }
        let uri = "/api/admin/activity";
        let overview = "/api/admin/overview";
        let response = call(&app, "GET", overview, &token).await;
        assert_eq!(response.status(), 200, "administrator can read the board");
        let board: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 500_000).await.unwrap())
                .unwrap();
        assert_eq!(board["agents"].as_array().unwrap().len(), 102);
        assert_eq!(call(&disabled, "GET", overview, &token).await.status(), 401);
        for uri in ["/api/overview", "/api/schema", "/api/session"] {
            assert_eq!(call(&app, "GET", uri, &token).await.status(), 401);
        }
        assert_eq!(
            call(&app, "GET", "/api/admin/schema", &token)
                .await
                .status(),
            404
        );
        assert_eq!(
            call(&app, "POST", "/api/admin/commands", &token)
                .await
                .status(),
            404
        );
        assert_eq!(call(&app, "POST", overview, &token).await.status(), 405);
        assert_eq!(call(&disabled, "GET", uri, &token).await.status(), 401);
        assert_eq!(
            call(&app, "GET", uri, &format!("wb_{}", "a".repeat(64)))
                .await
                .status(),
            401
        );
        assert_eq!(
            call(&app, "GET", uri, &format!("wba_{}", "b".repeat(64)))
                .await
                .status(),
            401
        );
        assert_eq!(
            call(&app, "POST", "/api/commands", &token).await.status(),
            401
        );
        let response = call(&app, "GET", uri, &token).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let page: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 500_000).await.unwrap())
                .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 100);
        for actor in ["agent-a", "agent-b"] {
            assert!(events.iter().any(|event| event["actor"] == actor));
        }
        assert!(events.iter().all(|event| event.get("data").is_none()));
        let before = page["next_before"].as_i64().unwrap();
        let response = call(&app, "GET", &format!("{uri}?before={before}"), &token).await;
        let rest: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 500_000).await.unwrap())
                .unwrap();
        assert_eq!(rest["events"].as_array().unwrap().len(), 2);
        assert!(rest["next_before"].is_null());
    }
}
