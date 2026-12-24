use super::{BoardViewer, configured_key_matches};
use axum::{
    Extension, Form, Json, Router,
    extract::DefaultBodyLimit,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    fs, io,
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::net::{UnixListener, UnixStream};

const TICKET_LIFE: Duration = Duration::from_secs(20);
const SESSION_LIFE: Duration = Duration::from_secs(900);
const MAX_ENTRIES: usize = 128;
const ISSUE: &str = "/login/manager/issue";
const REDEEM: &str = "/login/manager/redeem";
const BOOTSTRAP: &str = "/login/manager/bootstrap";
const LOGOUT: &str = "/login/manager/logout";
const VIEWER_MARK: &str = "<meta name=\"workboard-manager-login\" content=\"viewer\">";

#[derive(Clone)]
pub(super) struct Launch(Arc<Inner>);

struct Inner {
    manager: HeaderValue,
    board: String,
    host: String,
    cookie: String,
    viewer: BoardViewer,
    state: Mutex<Records>,
}

#[derive(Default)]
struct Records {
    tickets: HashMap<String, Instant>,
    handoffs: HashMap<String, Instant>,
    sessions: HashMap<String, Instant>,
}

pub(super) struct PrivateListener {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
    device: u64,
    uid: u32,
}

impl Drop for PrivateListener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|meta| meta.ino() == self.inode && meta.dev() == self.device)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl axum::serve::Listener for PrivateListener {
    type Io = UnixStream;
    type Addr = tokio::net::unix::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.listener.accept().await {
                Ok((stream, address))
                    if stream.peer_cred().is_ok_and(|peer| peer.uid() == self.uid) =>
                {
                    return (stream, address);
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid Manager viewer sign-in settings",
    )
}

fn loopback_origin(value: &str) -> Option<u16> {
    let port: u16 = value.strip_prefix("http://127.0.0.1:")?.parse().ok()?;
    (port != 0 && value == format!("http://127.0.0.1:{port}")).then_some(port)
}

fn open_private(path: &Path) -> io::Result<PrivateListener> {
    use std::path::Component;
    if !path.is_absolute()
        || path.file_name().and_then(|name| name.to_str()) != Some("launch.sock")
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid());
    }
    let parent = path.parent().ok_or_else(invalid)?;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    for dir in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = fs::symlink_metadata(dir)?;
        let mode = metadata.mode();
        let protected = mode & 0o022 == 0 || (metadata.uid() == 0 && mode & 0o1000 != 0);
        if !metadata.is_dir()
            || (metadata.uid() != 0 && metadata.uid() != uid)
            || !protected
            || (dir == parent && (metadata.uid() != uid || mode & 0o077 != 0))
        {
            return Err(invalid());
        }
    }
    let listener = UnixListener::bind(path)?;
    let meta = fs::symlink_metadata(path)?;
    let listener = PrivateListener {
        listener,
        path: path.into(),
        inode: meta.ino(),
        device: meta.dev(),
        uid,
    };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

impl Launch {
    pub(super) fn configure(
        address: SocketAddr,
        viewer: BoardViewer,
    ) -> io::Result<Option<(Self, PrivateListener)>> {
        let origin = std::env::var_os("WORKBOARD_MANAGER_ORIGIN");
        let socket = std::env::var_os("WORKBOARD_MANAGER_SOCKET");
        let (origin, socket) = match (origin, socket) {
            (None, None) => return Ok(None),
            (Some(origin), Some(socket)) => (origin, socket),
            _ => return Err(invalid()),
        };
        let origin = origin.into_string().map_err(|_| invalid())?;
        if address.ip() != Ipv4Addr::LOCALHOST
            || !viewer.0.as_deref().is_some_and(|hash| {
                hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
        {
            return Err(invalid());
        }
        let launch = Self::new(address.port(), &origin, viewer)?;
        Ok(Some((launch, open_private(Path::new(&socket))?)))
    }

    fn new(port: u16, manager: &str, viewer: BoardViewer) -> io::Result<Self> {
        if loopback_origin(manager)
            .filter(|other| *other != port)
            .is_none()
            || port == 0
        {
            return Err(invalid());
        }
        let host = format!("127.0.0.1:{port}");
        Ok(Self(Arc::new(Inner {
            manager: HeaderValue::from_str(manager).map_err(|_| invalid())?,
            board: format!("http://{host}"),
            host,
            cookie: format!("workboard_viewer_{port}"),
            viewer,
            state: Mutex::new(Records::default()),
        })))
    }

    pub(super) fn issuer(&self) -> Router {
        Router::new()
            .route(ISSUE, post(issue))
            .layer(Extension(self.clone()))
            .layer(DefaultBodyLimit::max(256))
    }

    pub(super) fn browser(&self) -> Router {
        Router::new()
            .route(REDEEM, post(redeem))
            .route(BOOTSTRAP, post(bootstrap))
            .route(LOGOUT, post(logout))
            .layer(Extension(self.clone()))
            .layer(DefaultBodyLimit::max(256))
    }

    pub(super) fn index(&self, source: &'static str) -> String {
        source.replacen("</head>", &format!("{VIEWER_MARK}</head>"), 1)
    }

    fn host_is_valid(&self, headers: &HeaderMap) -> bool {
        single(headers, header::HOST).is_some_and(|host| host == &self.0.host)
            && !headers.contains_key(header::FORWARDED)
            && !headers.contains_key("x-forwarded-host")
            && !headers.contains_key("x-forwarded-proto")
    }

    fn cookie_token<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        let name = self.0.cookie.as_str();
        let mut cookies = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|value| value.trim().split_once('='))
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value);
        let token = cookies.next()?;
        (cookies.next().is_none() && valid_token(token)).then_some(token)
    }

    fn browser_bearer<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        if !self.host_is_valid(headers) {
            return None;
        }
        single(headers, header::AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix("Bearer wbs_")
            .filter(|token| valid_token(token))
    }

    pub(super) fn accepts(&self, headers: &HeaderMap) -> bool {
        let Some(token) = self.browser_bearer(headers) else {
            return false;
        };
        self.0.state.lock().is_ok_and(|records| {
            records
                .sessions
                .get(token)
                .is_some_and(|expires| *expires > Instant::now())
        })
    }

    fn board_origin(&self, headers: &HeaderMap) -> bool {
        self.host_is_valid(headers)
            && single(headers, header::ORIGIN).is_some_and(|origin| origin == &self.0.board)
    }

    fn cookie(&self, token: &str, age: u64) -> HeaderValue {
        HeaderValue::from_str(&format!(
            "{}={token}; Path=/login/manager/bootstrap; Max-Age={age}; HttpOnly; SameSite=Strict",
            self.0.cookie
        ))
        .expect("cookie name, token and lifetime are ASCII")
    }
}

fn single(headers: &HeaderMap, name: header::HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

fn valid_token(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn insert(records: &mut HashMap<String, Instant>, lifetime: Duration) -> Option<String> {
    let now = Instant::now();
    records.retain(|_, until| *until > now);
    if records.len() >= MAX_ENTRIES {
        return None;
    }
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).ok()?;
    let key = URL_SAFE_NO_PAD.encode(bytes);
    records.insert(key.clone(), now + lifetime);
    Some(key)
}

async fn issue(Extension(launch): Extension<Launch>, headers: HeaderMap) -> Response {
    if !launch.host_is_valid(&headers)
        || headers.contains_key(header::ORIGIN)
        || single(&headers, header::AUTHORIZATION).is_none()
        || !configured_key_matches(launch.0.viewer.0.as_deref(), "wbv_", &headers)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(ticket) = launch
        .0
        .state
        .lock()
        .ok()
        .and_then(|mut records| insert(&mut records.tickets, TICKET_LIFE))
    else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"ticket": ticket})),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    ticket: String,
}

async fn redeem(
    Extension(launch): Extension<Launch>,
    headers: HeaderMap,
    Form(Ticket { ticket }): Form<Ticket>,
) -> Response {
    if !launch.host_is_valid(&headers)
        || single(&headers, header::ORIGIN) != Some(&launch.0.manager)
        || !valid_token(&ticket)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(mut records) = launch.0.state.lock() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if !records
        .tickets
        .remove(&ticket)
        .is_some_and(|expires| expires > Instant::now())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(token) = insert(&mut records.handoffs, TICKET_LIFE) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    (
        StatusCode::NO_CONTENT,
        [
            (
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                launch.0.manager.clone(),
            ),
            (
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            ),
            (header::VARY, HeaderValue::from_static("Origin")),
            (
                header::SET_COOKIE,
                launch.cookie(&token, TICKET_LIFE.as_secs()),
            ),
        ],
    )
        .into_response()
}

async fn bootstrap(Extension(launch): Extension<Launch>, headers: HeaderMap) -> Response {
    if !launch.board_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(cookie) = launch.cookie_token(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(mut records) = launch.0.state.lock() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if !records
        .handoffs
        .remove(cookie)
        .is_some_and(|expires| expires > Instant::now())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(token) = insert(&mut records.sessions, SESSION_LIFE) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    (
        [(header::SET_COOKIE, launch.cookie("", 0))],
        Json(json!({"session": format!("wbs_{token}")})),
    )
        .into_response()
}

async fn logout(Extension(launch): Extension<Launch>, headers: HeaderMap) -> Response {
    if !launch.board_origin(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(token) = launch.browser_bearer(&headers) {
        let Ok(mut records) = launch.0.state.lock() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        records.sessions.remove(token);
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    fn post_to(path: &str) -> axum::http::request::Builder {
        Request::post(path).header(header::HOST, "127.0.0.1:4020")
    }

    async fn body(response: Response) -> serde_json::Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn compatible_handoff_is_one_use_and_viewer_only() {
        let key = format!("wbv_{}", "ab".repeat(32));
        let view = BoardViewer(Some(format!("{:x}", Sha256::digest(key.as_bytes()))));
        let launch = Launch::new(4020, "http://127.0.0.1:7310", view.clone()).unwrap();
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let uid = unsafe { libc::geteuid() };
        let trusted = temp.ancestors().all(|ancestor| {
            let md = ancestor.metadata().unwrap();
            (md.uid() == uid || md.uid() == 0) && md.mode() & 0o022 == 0
        });
        // The named-account store rejects writable ancestors, including sticky /tmp.
        let parent = if trusted {
            temp
        } else {
            PathBuf::from(std::env::var_os("HOME").unwrap())
                .canonicalize()
                .unwrap()
        };
        let dir = tempfile::tempdir_in(parent).unwrap();
        let store = crate::Store::open(dir.path().join("board.db")).unwrap();
        let db = Arc::new(Mutex::new(store));
        let accounts_dir = dir.path().join("humans");
        std::fs::create_dir(&accounts_dir).unwrap();
        std::fs::set_permissions(&accounts_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::accounts::Accounts::bootstrap(&accounts_dir, "owner", "synthetic local phrase")
            .unwrap();
        let accounts = crate::accounts::Accounts::open(&accounts_dir).unwrap();
        let human = super::super::human::Human::new(
            accounts,
            "127.0.0.1:4020".parse().unwrap(),
            None,
            true,
        )
        .unwrap();
        let app = super::super::router_with_manager(
            db,
            Arc::new(super::super::Hub::new()),
            super::super::ActivityAdmin(None),
            view,
            Some(human),
            Some(launch.clone()),
        );
        let index = app
            .clone()
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(index.status(), 200);
        let index = to_bytes(index.into_body(), usize::MAX).await.unwrap();
        let index = std::str::from_utf8(&index).unwrap();
        assert!(index.contains(VIEWER_MARK));
        assert!(index.contains("<body data-human-auth>"));
        let issuer = launch.issuer();
        for invalid in ["wb_", "wba_"] {
            let response = issuer
                .clone()
                .oneshot(
                    post_to(ISSUE)
                        .header(
                            header::AUTHORIZATION,
                            format!("Bearer {invalid}{}", "ab".repeat(32)),
                        )
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 401);
        }
        let issue = || {
            post_to(ISSUE)
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(app.clone().oneshot(issue()).await.unwrap().status(), 404);
        let ticket = body(issuer.oneshot(issue()).await.unwrap()).await["ticket"]
            .as_str()
            .unwrap()
            .to_owned();
        let redeem = |origin| {
            post_to(REDEEM)
                .header(header::ORIGIN, origin)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("ticket={ticket}")))
                .unwrap()
        };
        assert_eq!(
            app.clone()
                .oneshot(redeem("http://127.0.0.1:8999"))
                .await
                .unwrap()
                .status(),
            403
        );
        let response = app
            .clone()
            .oneshot(redeem("http://127.0.0.1:7310"))
            .await
            .unwrap();
        assert_eq!(response.status(), 204);
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "http://127.0.0.1:7310"
        );
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly; SameSite=Strict"));
        let cookie = cookie.split(';').next().unwrap().to_owned();
        assert_eq!(
            app.clone()
                .oneshot(redeem("http://127.0.0.1:7310"))
                .await
                .unwrap()
                .status(),
            403
        );
        let bootstrap = || {
            post_to(BOOTSTRAP)
                .header(header::ORIGIN, "http://127.0.0.1:4020")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap()
        };
        let session = body(app.clone().oneshot(bootstrap()).await.unwrap()).await["session"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            app.clone().oneshot(bootstrap()).await.unwrap().status(),
            401
        );
        let get = |path, host| {
            Request::get(path)
                .header(header::HOST, host)
                .header(header::AUTHORIZATION, format!("Bearer {session}"))
                .body(Body::empty())
                .unwrap()
        };
        let response = app
            .clone()
            .oneshot(get("/api/session", "127.0.0.1:4020"))
            .await
            .unwrap();
        assert_eq!(body(response).await, json!({"role": "board_viewer"}));
        for path in ["/api/schema", "/api/admin/activity", "/api/events/stream"] {
            assert_eq!(
                app.clone()
                    .oneshot(get(path, "127.0.0.1:4020"))
                    .await
                    .unwrap()
                    .status(),
                401
            );
        }
        assert_eq!(
            app.clone()
                .oneshot(get("/api/session", "127.0.0.1:9999"))
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            app.clone()
                .oneshot(
                    post_to("/api/commands")
                        .header(header::AUTHORIZATION, format!("Bearer {session}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            app.clone()
                .oneshot(
                    post_to("/api/human/commands")
                        .header(header::ORIGIN, "http://127.0.0.1:4020")
                        .header(header::AUTHORIZATION, format!("Bearer {session}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))
                        .unwrap()
                )
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let response = app
            .clone()
            .oneshot(
                post_to(LOGOUT)
                    .header(header::ORIGIN, "http://127.0.0.1:4020")
                    .header(header::AUTHORIZATION, format!("Bearer {session}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 204);
        assert_eq!(
            app.oneshot(get("/api/session", "127.0.0.1:4020"))
                .await
                .unwrap()
                .status(),
            401
        );
    }
}
