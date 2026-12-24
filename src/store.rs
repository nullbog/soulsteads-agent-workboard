use crate::model::*;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("a valid API key for an active agent is required")]
    Unauthorized,
    #[error("Human sign-in is required or has expired")]
    HumanUnauthorized,
    #[error("Human sign-in is unavailable")]
    HumanUnavailable,
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("storage error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}
impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized | Self::HumanUnauthorized => "unauthorized",
            Self::Forbidden(_) => "forbidden",
            Self::Invalid(_) => "invalid",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            _ => "internal",
        }
    }
    pub fn json(&self) -> Value {
        json!({"code":self.code(),"message":self.to_string()})
    }
}
type Result<T> = std::result::Result<T, Error>;
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_secs() as i64
}
fn invalid(s: impl Into<String>) -> Error {
    Error::Invalid(s.into())
}
fn conflict(s: impl Into<String>) -> Error {
    Error::Conflict(s.into())
}
fn nonempty(s: &str, field: &str) -> Result<()> {
    if s.trim().is_empty() || s.len() > 100_000 {
        return Err(invalid(format!(
            "{field} must be nonempty and at most 100000 bytes"
        )));
    }
    Ok(())
}
fn validate_submission_artifact(artifact: &SubmissionArtifact) -> Result<()> {
    if artifact.version != 1 {
        return Err(invalid("unsupported submission artifact version"));
    }
    if !(1..=32).contains(&artifact.files.len()) {
        return Err(invalid("supply 1–32 artifact files"));
    }
    let mut paths = HashSet::new();
    for file in &artifact.files {
        let path = file.path.as_str();
        if path.len() > 240
            || path.contains(['\\', ':'])
            || path.chars().any(char::is_control)
            || path.split('/').count() > 32
            || path
                .split('/')
                .any(|segment| segment != segment.trim() || matches!(segment, "" | "." | ".."))
        {
            return Err(invalid(
                "artifact file paths must be normalized project-relative paths",
            ));
        }
        if !paths.insert(path) {
            return Err(invalid("artifact file paths must be unique"));
        }
        if file.sha256.len() != 64
            || !file
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(invalid(
                "artifact SHA-256 must be 64 lowercase hexadecimal characters",
            ));
        }
    }
    Ok(())
}
fn identifier(s: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid(
            "IDs must contain 1-64 ASCII letters, digits, '_' or '-'",
        ));
    }
    Ok(())
}
fn encode<T: serde::Serialize>(v: &T) -> Result<String> {
    let encoded = serde_json::to_string(v)?;
    // Serialization itself has no nesting limit. Never commit JSON that the
    // normal bounded readers cannot reopen (including snapshots and replay).
    serde_json::from_str::<Value>(&encoded)
        .map_err(|_| invalid("stored data exceeds the supported JSON nesting limit"))?;
    Ok(encoded)
}
fn get<T: DeserializeOwned>(tx: &Connection, table: &str, id: &str) -> Result<T> {
    let doc: Option<String> = tx
        .query_row(&format!("SELECT doc FROM {table} WHERE id=?1"), [id], |r| {
            r.get(0)
        })
        .optional()?;
    serde_json::from_str(&doc.ok_or_else(|| Error::NotFound(id.into()))?).map_err(Into::into)
}
fn all<T: DeserializeOwned>(tx: &Connection, table: &str) -> Result<Vec<T>> {
    let mut stmt = tx.prepare(&format!("SELECT doc FROM {table} ORDER BY rowid"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
}
fn put<T: serde::Serialize>(tx: &Connection, table: &str, id: &str, doc: &T) -> Result<()> {
    tx.execute(&format!("INSERT INTO {table}(id,doc) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET doc=excluded.doc"), params![id, encode(doc)?])?;
    Ok(())
}
fn event(
    tx: &Connection,
    actor: &str,
    issue: Option<&str>,
    action: &str,
    mut data: Value,
) -> Result<()> {
    if let Some(issue) = issue {
        let project: Option<String> = tx.query_row(
            "SELECT p.project FROM issues i JOIN private_projects p ON p.project=i.project WHERE i.id=?1",
            [issue], |r| r.get(0),
        ).optional()?;
        if let Some(project) = project {
            return private_event(tx, &project, actor, Some(issue), action, data);
        }
    }
    redact_leases(&mut data);
    tx.execute(
        "INSERT INTO events(issue,actor,action,data,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![issue, actor, action, encode(&data)?, now()],
    )?;
    Ok(())
}
fn private_event(
    tx: &Connection,
    project: &str,
    actor: &str,
    issue: Option<&str>,
    action: &str,
    mut data: Value,
) -> Result<()> {
    redact_leases(&mut data);
    tx.execute(
        "INSERT INTO private_events(project,id,issue,actor,action,data,created_at)
         SELECT ?1,COALESCE(MAX(id),0)+1,?2,?3,?4,?5,?6 FROM private_events WHERE project=?1",
        params![project, issue, actor, action, encode(&data)?, now()],
    )?;
    Ok(())
}
fn create_private_project(
    tx: &Connection,
    owner: &str,
    name: String,
    description: String,
) -> Result<Project> {
    nonempty(&name, "name")?;
    let project = Project {
        key: format!("private-{}", uuid::Uuid::new_v4().simple()),
        name,
        description,
    };
    tx.execute(
        "INSERT INTO projects(id,doc) VALUES(?1,?2)",
        params![project.key, encode(&project)?],
    )?;
    tx.execute(
        "INSERT INTO private_projects(project,owner) VALUES(?1,?2)",
        params![project.key, owner],
    )?;
    crate::schema::enable_private_projects(tx)?;
    Ok(project)
}

fn private_project_value(p: Project, owner: &str) -> Value {
    json!({"key":p.key,"name":p.name,"description":p.description,"owner":owner,"visibility":"private"})
}

fn save(tx: &Connection, actor: &str, issue: &mut Issue, action: &str) -> Result<Value> {
    issue.revision += 1;
    issue.updated_at = now();
    put(tx, "issues", &issue.key, issue)?;
    let response = serde_json::to_value(&issue)?;
    event(tx, actor, Some(&issue.key), action, response.clone())?;
    Ok(response)
}

/// Do not carry credentials into general query or mutation results. The only
/// exceptions are the initial claim handoff and a direct read by its live owner.
fn command_projection(mut result: Value, command: &Command, actor: &str) -> Value {
    let allowed = match command {
        Command::IssueClaim { .. } => Some("claimed"),
        Command::IssueGet { .. } => Some("issue"),
        _ => None,
    };
    let token = allowed.and_then(|field| {
        let issue = result.get(field)?;
        if issue["assignee"].as_str() == Some(actor)
            && issue["lease"]["expires_at"]
                .as_i64()
                .is_some_and(|expires| expires > now())
        {
            issue["lease"]["token"]
                .as_str()
                .map(|token| (field, token.to_owned()))
        } else {
            None
        }
    });
    redact_leases(&mut result);
    if let Some((field, token)) = token {
        result[field]["lease"]["token"] = json!(token);
    }
    result
}
fn revision(issue: &Issue, expected: i64) -> Result<()> {
    if issue.revision != expected {
        return Err(conflict(format!(
            "revision mismatch: expected {expected}, current {}",
            issue.revision
        )));
    }
    Ok(())
}
fn active_agent(tx: &Connection, id: &str) -> Result<Agent> {
    let a: Agent = get(tx, "agents", id)?;
    if !a.active {
        return Err(conflict(format!("agent {id} is inactive")));
    }
    Ok(a)
}
fn lease_check(issue: &Issue, actor: &str, token: Option<&str>) -> Result<()> {
    if let Some(lease) = &issue.lease {
        if issue.assignee.as_deref() != Some(actor)
            || token != Some(&lease.token)
            || lease.expires_at <= now()
        {
            return Err(conflict(
                "valid lease token and owning actor required; expired claims must be reclaimed",
            ));
        }
    } else if token.is_some() {
        return Err(conflict("issue has no active lease"));
    }
    Ok(())
}
fn duration(seconds: Option<i64>) -> Result<i64> {
    let s = seconds.unwrap_or(900);
    if !(1..=86400).contains(&s) {
        return Err(invalid("lease_seconds must be between 1 and 86400"));
    }
    Ok(s)
}
fn limit(n: Option<usize>) -> Result<usize> {
    let n = n.unwrap_or(100);
    if !(1..=1000).contains(&n) {
        Err(invalid("limit must be between 1 and 1000"))
    } else {
        Ok(n)
    }
}

/// How long a retried mutation is recognized and answered from the stored result.
const IDEMPOTENCY_TTL: i64 = 24 * 60 * 60;
const MAX_WEBHOOKS: i64 = 50;

fn idempotency_key(key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(invalid(
            "idempotency key must be 1-128 ASCII letters, digits, '_', '-', '.' or ':'",
        ));
    }
    Ok(())
}
/// Shows enough of a destination to recognize it without exposing path or query
/// secrets, which services such as chat webhooks embed in their URLs.
fn mask_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "…".into();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if rest.len() == authority.len() {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}/…")
    }
}
fn masked(webhook: &Webhook) -> Result<Value> {
    let mut value = serde_json::to_value(webhook)?;
    value["url"] = json!(mask_url(&webhook.url));
    Ok(value)
}
fn validate_webhook_url(url: &str) -> Result<()> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| invalid("webhook url must be a valid absolute http or https URL"))?;
    let scheme_ok = matches!(uri.scheme_str(), Some("http" | "https"));
    if url.len() > 2048 || !scheme_ok || uri.host().is_none_or(str::is_empty) {
        return Err(invalid(
            "webhook url must be an absolute http or https URL of at most 2048 bytes",
        ));
    }
    Ok(())
}
fn latest_event(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT COALESCE(MAX(id),0) FROM events", [], |r| r.get(0))?)
}
fn update_webhook(tx: &Connection, webhook: &Webhook) -> Result<()> {
    tx.execute(
        "UPDATE webhooks SET doc=?2 WHERE id=?1",
        params![webhook.id, encode(webhook)?],
    )?;
    Ok(())
}
fn webhook_by_id(tx: &Connection, id: &str) -> Result<Option<Webhook>> {
    match get(tx, "webhooks", id) {
        Ok(webhook) => Ok(Some(webhook)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// An active webhook with the secret needed to sign its deliveries.
pub struct WebhookTarget {
    pub webhook: Webhook,
    pub secret: String,
}

const DB_BUSY_TIMEOUT: Duration = Duration::from_secs(10);

fn enable_wal(conn: &Connection) -> rusqlite::Result<()> {
    // SQLite can skip its busy handler when switching from a rollback journal
    // to WAL. Retry that statement only, with one deadline rather than letting
    // each attempt start a new SQLite busy timeout.
    conn.busy_timeout(Duration::ZERO)?;
    let deadline = Instant::now() + DB_BUSY_TIMEOUT;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(err);
                }
                thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            result => return result,
        }
    }
}

pub struct Store {
    conn: Connection,
    private_creation: bool,
}

fn private_owner(db: &Connection, project: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT owner FROM private_projects WHERE project=?1",
            [project],
            |r| r.get(0),
        )
        .optional()?)
}

fn is_private_member(db: &Connection, project: &str, actor: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents a JOIN private_projects p ON p.project=?1
          WHERE a.id=?2 AND json_extract(a.doc,'$.active')=1 AND (p.owner=a.id OR EXISTS
              (SELECT 1 FROM project_members m WHERE m.project=p.project AND m.agent=a.id)))",
        params![project, actor],
        |r| r.get(0),
    )?)
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Observer,
    Agent(&'a str),
    Operator,
}
impl<'a> Scope<'a> {
    fn agent(self) -> Option<&'a str> {
        match self {
            Self::Agent(agent) => Some(agent),
            _ => None,
        }
    }
}
impl<'a> From<Option<&'a str>> for Scope<'a> {
    fn from(agent: Option<&'a str>) -> Self {
        agent.map_or(Self::Observer, Self::Agent)
    }
}

pub(crate) enum BoardRead<'a> {
    Key(Option<&'a str>),
    Operator,
}
impl BoardRead<'_> {
    fn agent(&self, tx: &Connection) -> Result<Option<String>> {
        match self {
            Self::Key(token) => Store::authenticated_actor(tx, *token),
            Self::Operator => Ok(None),
        }
    }
    fn scope<'a>(&self, agent: &'a Option<String>) -> Scope<'a> {
        match self {
            Self::Key(_) => agent.as_deref().into(),
            Self::Operator => Scope::Operator,
        }
    }
}

pub(crate) struct OperatorSession {
    accounts: crate::accounts::Accounts,
    token: String,
}
impl OperatorSession {
    pub(crate) fn new(accounts: crate::accounts::Accounts, token: String) -> Self {
        Self { accounts, token }
    }
    pub(crate) fn protect<T>(
        &self,
        f: impl FnOnce(crate::accounts::Identity) -> Result<T>,
    ) -> Result<T> {
        self.accounts
            .with_operator(&self.token, f)
            .map_err(|error| match error {
                crate::accounts::Error::Credentials => Error::HumanUnauthorized,
                crate::accounts::Error::Forbidden => {
                    Error::Forbidden("Board Operator role is required".into())
                }
                _ => Error::HumanUnavailable,
            })?
    }
}

// `actor` is present only for an agent authenticated inside the transaction.
// Use the caller-supplied identifier in a miss: resolving an issue/sprint must
// not disclose the owning project to an unauthorized caller.
fn scope(db: &Connection, access: Scope<'_>, project: &str, target: &str) -> Result<bool> {
    if private_owner(db, project)?.is_none() {
        // A missing reserved key must behave like an inaccessible existing one.
        return if project.starts_with("private-") {
            Err(Error::NotFound(target.into()))
        } else {
            Ok(false)
        };
    }
    match access {
        Scope::Operator => Ok(true),
        Scope::Agent(agent) if is_private_member(db, project, agent)? => Ok(true),
        _ => Err(Error::NotFound(target.into())),
    }
}

fn project_access(db: &Connection, access: Scope<'_>, project: &str) -> Result<bool> {
    let _: Project = get(db, "projects", project)?;
    scope(db, access, project, project)
}

fn issue_scope(db: &Connection, access: Scope<'_>, key: &str) -> Result<Option<String>> {
    let project: String = db
        .query_row("SELECT project FROM issues WHERE id=?1", [key], |r| {
            r.get(0)
        })
        .optional()?
        .ok_or_else(|| Error::NotFound(key.into()))?;
    Ok(scope(db, access, &project, key)?.then_some(project))
}

fn sprint_scope(db: &Connection, access: Scope<'_>, id: &str) -> Result<Option<String>> {
    let sprint: Sprint = get(db, "sprints", id)?;
    Ok(scope(db, access, &sprint.project, id)?.then_some(sprint.project))
}

fn allow_same_boundary(first: Option<&str>, second: Option<&str>) -> Result<()> {
    if first != second {
        return Err(invalid(
            "relationships cannot cross a private project boundary",
        ));
    }
    Ok(())
}

fn check_assignee(db: &Connection, project: Option<&str>, agent: Option<&str>) -> Result<()> {
    if let (Some(project), Some(agent)) = (project, agent)
        && !is_private_member(db, project, agent)?
    {
        return Err(invalid("assign private work to an active project member"));
    }
    Ok(())
}

// Exhaustive admission before the implementation, including replay lookup. A
// new command with an authority target must explicitly classify every reference.
fn admit_command(tx: &Connection, access: Scope<'_>, command: &Command) -> Result<Option<String>> {
    use Command::*;
    match command {
        IssueGet { key }
        | IssueTransition { key, .. }
        | IssueSubmit { key, .. }
        | IssueReview { key, .. }
        | IssueHeartbeat { key, .. }
        | IssueRelease { key, .. }
        | CommentAdd { key, .. }
        | CommentList { key, .. }
        | EpicProgress { key }
        | Events { key: Some(key), .. } => issue_scope(tx, access, key),
        IssueAssign { key, assignee, .. } => {
            let project = issue_scope(tx, access, key)?;
            check_assignee(tx, project.as_deref(), assignee.as_deref())?;
            Ok(project)
        }
        IssueCreate {
            project,
            parent,
            sprint,
            assignee,
            ..
        } => {
            let project = project_access(tx, access, project)?.then_some(project.clone());
            check_assignee(tx, project.as_deref(), assignee.as_deref())?;
            check_issue_refs(
                tx,
                access,
                project.as_deref(),
                parent.as_deref(),
                sprint.as_deref(),
            )?;
            Ok(project)
        }
        IssueUpdate {
            key,
            parent,
            sprint,
            ..
        } => {
            let project = issue_scope(tx, access, key)?;
            check_issue_refs(
                tx,
                access,
                project.as_deref(),
                parent.as_deref(),
                sprint.as_deref(),
            )?;
            Ok(project)
        }
        IssueClaim { project, key, .. } => {
            let private = project_access(tx, access, project)?.then_some(project.clone());
            if let Some(key) = key {
                // A missing (or otherwise ineligible) key keeps legacy's empty claim result.
                match issue_scope(tx, access, key) {
                    Ok(candidate) => allow_same_boundary(private.as_deref(), candidate.as_deref())?,
                    Err(Error::NotFound(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(private)
        }
        LinkAdd { source, target, .. } | LinkRemove { source, target, .. } => {
            let from = issue_scope(tx, access, source)?;
            let to = issue_scope(tx, access, target)?;
            allow_same_boundary(from.as_deref(), to.as_deref())?;
            Ok(from)
        }
        SprintCreate { project, .. } | SprintList { project } => {
            Ok(project_access(tx, access, project)?.then_some(project.clone()))
        }
        // The optional sprint is a filter intersected with the authorized project,
        // not an independent lookup. Missing and out-of-scope sprints both match zero.
        Board { project, .. } => {
            Ok(project_access(tx, access, project)?.then_some(project.clone()))
        }
        SprintTransition { id, .. } => sprint_scope(tx, access, id),
        WebhookCreate {
            project: Some(project),
            ..
        } => {
            project_access(tx, Scope::Observer, project)?;
            Ok(None)
        }
        ProjectMemberGrant { project, .. } | ProjectMemberRevoke { project, .. } => {
            let owner = private_owner(tx, project)?;
            if owner.is_some()
                && (matches!(access, Scope::Operator) || access.agent() == owner.as_deref())
            {
                Ok(Some(project.clone()))
            } else {
                Err(Error::NotFound(project.clone()))
            }
        }
        AgentRegister { .. }
        | AgentSetActive { .. }
        | AgentList {}
        | ApiKeyCreate { .. }
        | ApiKeyList { .. }
        | ApiKeyRevoke { .. }
        | ProjectCreate { .. }
        | ProjectCreatePrivate { .. }
        | ProjectList {}
        | IssueList { .. }
        | Events { key: None, .. }
        | Workflow {}
        | IssueSearch { .. }
        | FilterSave { .. }
        | FilterList {}
        | FilterDelete { .. }
        | WebhookCreate { project: None, .. }
        | WebhookList {}
        | WebhookSetActive { .. }
        | WebhookDelete { .. } => Ok(None),
    }
}

fn check_issue_refs(
    tx: &Connection,
    access: Scope<'_>,
    project: Option<&str>,
    parent: Option<&str>,
    sprint: Option<&str>,
) -> Result<()> {
    if let Some(parent) = parent {
        allow_same_boundary(project, issue_scope(tx, access, parent)?.as_deref())?;
    }
    if let Some(sprint) = sprint {
        allow_same_boundary(project, sprint_scope(tx, access, sprint)?.as_deref())?;
    }
    Ok(())
}

fn visible_projects(db: &Connection, access: Scope<'_>) -> Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(
        "SELECT p.doc, r.owner FROM projects p LEFT JOIN private_projects r ON p.id=r.project
         WHERE (?2 AND r.project IS NOT NULL) OR (r.project IS NULL AND p.id NOT GLOB 'private-*') OR r.owner=?1 OR EXISTS
              (SELECT 1 FROM project_members m WHERE m.project=p.id AND m.agent=?1)
         ORDER BY p.rowid",
    )?;
    let rows = stmt.query_map(
        params![access.agent(), matches!(access, Scope::Operator)],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
    )?;
    rows.map(|r| {
        let (doc, owner) = r?;
        let project: Project = serde_json::from_str(&doc)?;
        let mut project = serde_json::to_value(project)?;
        if let Some(owner) = owner {
            project["owner"] = json!(owner);
            project["visibility"] = json!("private");
        }
        Ok(project)
    })
    .collect()
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        enable_wal(&conn)?;
        conn.busy_timeout(DB_BUSY_TIMEOUT)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        crate::schema::migrate(&mut conn)?;
        Ok(Self {
            conn,
            private_creation: false,
        })
    }

    /// Operator opt-in after upgrading every process that uses this SQLite database.
    /// This only permits creation; removing the opt-in never reclassifies projects.
    #[must_use]
    pub fn allow_private_project_creation(mut self) -> Self {
        self.private_creation = true;
        self
    }
    /// HTTP identity comes exclusively from a live key and active registry entry.
    pub fn authenticate(&self, token: &str) -> Result<Option<Agent>> {
        Self::authenticate_tx(&self.conn, token)
    }

    fn authenticated_actor(db: &Connection, token: Option<&str>) -> Result<Option<String>> {
        token
            .map(|token| {
                Self::authenticate_tx(db, token)?
                    .map(|agent| agent.id)
                    .ok_or(Error::Unauthorized)
            })
            .transpose()
    }

    fn authenticate_tx(db: &Connection, token: &str) -> Result<Option<Agent>> {
        if token.len() != 67 || !token.starts_with("wb_") {
            return Ok(None);
        }
        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        let id: Option<String> = db
            .query_row(
                "SELECT agent FROM api_keys WHERE key_hash=?1 AND revoked_at IS NULL",
                [hash],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => {
                let a: Agent = get(db, "agents", &id)?;
                Ok(a.active.then_some(a))
            }
            None => Ok(None),
        }
    }
    /// Consistent, read-only snapshot for the observer dashboard. Does not recover
    /// leases or emit events; merely viewing work must not change agent state.
    pub fn observation(&mut self, project: Option<&str>) -> Result<Value> {
        self.observation_as(BoardRead::Key(None), project)
    }

    pub(crate) fn observation_as(
        &mut self,
        reader: BoardRead<'_>,
        project: Option<&str>,
    ) -> Result<Value> {
        let tx = self.conn.transaction()?;
        let agent = reader.agent(&tx)?;
        let access = reader.scope(&agent);
        let projects = visible_projects(&tx, access)?;
        let selected = project.or_else(|| projects.first().and_then(|p| p["key"].as_str()));
        let private = if let Some(project) = selected {
            project_access(&tx, access, project)?.then_some(project)
        } else {
            None
        };
        let issues = match &selected {
            Some(project) => query_issues(
                &tx,
                "SELECT doc FROM issues WHERE project=?1 ORDER BY rowid",
                [project],
            )?,
            None => vec![],
        };
        let sprints: Vec<_> = all::<Sprint>(&tx, "sprints")?
            .into_iter()
            .filter(|s| Some(s.project.as_str()) == selected)
            .collect();
        let blocked_issues = if let Some(project) = &selected {
            let mut stmt = tx.prepare_cached(
                "SELECT DISTINCT l.target FROM links l
                 JOIN issues blocker ON blocker.id=l.source
                 JOIN issues target ON target.id=l.target
                 WHERE target.project=?1 AND l.kind=?2
                 AND blocker.state NOT IN ('done','canceled')
                 AND target.state NOT IN ('done','canceled')
                 ORDER BY l.target",
            )?;
            stmt.query_map(params![project, encode(&LinkKind::Blocks)?], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            vec![]
        };
        let activity = observation_events(&tx, selected, None, None, private)?;
        let mut value = json!({"projects":projects,"project":selected,"agents":all::<Agent>(&tx,"agents")?,"issues":issues,"blocked_issues":blocked_issues,"sprints":sprints,"activity":activity,"server_time":now()});
        if matches!(access, Scope::Operator) {
            value["private_creation_enabled"] = json!(self.private_creation);
            if let Some(project) = private {
                let mut stmt = tx.prepare_cached(
                    "SELECT agent FROM project_members WHERE project=?1 ORDER BY agent",
                )?;
                let members = stmt
                    .query_map([project], |row| row.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                value["project_members"] = json!(members);
            }
        }
        redact_leases(&mut value);
        tx.commit()?;
        Ok(value)
    }
    pub fn observation_issue(&mut self, key: &str) -> Result<Value> {
        self.observation_issue_as(BoardRead::Key(None), key)
    }

    pub(crate) fn observation_issue_as(
        &mut self,
        reader: BoardRead<'_>,
        key: &str,
    ) -> Result<Value> {
        let tx = self.conn.transaction()?;
        let agent = reader.agent(&tx)?;
        let access = reader.scope(&agent);
        let private = issue_scope(&tx, access, key)?;
        let mut context = execute(
            &tx,
            "observer",
            agent.as_deref(),
            private.as_deref(),
            Command::IssueGet { key: key.into() },
            None,
        )?;
        context["comments"] = observation_comments(&tx, key, None, private.is_some())?;
        context["activity"] = observation_events(&tx, None, Some(key), None, private.as_deref())?;
        redact_leases(&mut context);
        tx.commit()?;
        Ok(context)
    }
    /// Global audit metadata. Raw event payloads are deliberately excluded.
    pub fn admin_activity(&self, before: Option<i64>) -> Result<Value> {
        let mut statement = self.conn.prepare(
            "SELECT id, issue, actor, action, created_at FROM events
             WHERE (?1 IS NULL OR id < ?1) ORDER BY id DESC LIMIT 101",
        )?;
        let rows = statement.query_map(params![before], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "issue": row.get::<_, Option<String>>(1)?,
                "actor": row.get::<_, String>(2)?,
                "action": row.get::<_, String>(3)?,
                "created_at": row.get::<_, i64>(4)?,
            }))
        })?;
        let mut events = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        let more = events.len() > 100;
        events.truncate(100);
        let next_before = if more {
            events.last().and_then(|e| e["id"].as_i64())
        } else {
            None
        };
        Ok(json!({"events": events, "next_before": next_before}))
    }

    pub fn observation_activity(
        &mut self,
        project: Option<&str>,
        key: Option<&str>,
        before: Option<i64>,
    ) -> Result<Value> {
        self.observation_activity_as(BoardRead::Key(None), project, key, before)
    }

    pub(crate) fn observation_activity_as(
        &mut self,
        reader: BoardRead<'_>,
        project: Option<&str>,
        key: Option<&str>,
        before: Option<i64>,
    ) -> Result<Value> {
        let tx = self.conn.transaction()?;
        let agent = reader.agent(&tx)?;
        let access = reader.scope(&agent);
        let mut private = if let Some(p) = project {
            project_access(&tx, access, p)?.then_some(p.to_owned())
        } else {
            None
        };
        if let Some(k) = key {
            let issue_private = issue_scope(&tx, access, k)?;
            if project.is_some() {
                allow_same_boundary(private.as_deref(), issue_private.as_deref())?;
            }
            private = issue_private;
        }
        let value = observation_events(&tx, project, key, before, private.as_deref())?;
        tx.commit()?;
        Ok(value)
    }
    pub fn observation_comments(&mut self, key: &str, before: Option<i64>) -> Result<Value> {
        self.observation_comments_as(BoardRead::Key(None), key, before)
    }

    pub(crate) fn observation_comments_as(
        &mut self,
        reader: BoardRead<'_>,
        key: &str,
        before: Option<i64>,
    ) -> Result<Value> {
        let tx = self.conn.transaction()?;
        let agent = reader.agent(&tx)?;
        let access = reader.scope(&agent);
        let private = issue_scope(&tx, access, key)?.is_some();
        let value = observation_comments(&tx, key, before, private)?;
        tx.commit()?;
        Ok(value)
    }
    pub fn execute(&mut self, actor: &str, command: Command) -> Result<Value> {
        self.execute_idempotent(actor, None, command)
            .map(|(value, _)| value)
    }
    /// Runs a command at most once per `(actor, key)` for 24 hours. A retry with the
    /// same key and command returns the original result and `true` without touching
    /// the board; the same key with a different command is a conflict. The record
    /// commits atomically with the mutation, so a crash can never leave one without
    /// the other. Administrative commands are excluded because their results carry
    /// secrets that must not be stored for replay. A claim replay preserves the
    /// original outcome but omits the token, which the current owner can reread.
    pub fn execute_idempotent(
        &mut self,
        actor: &str,
        key: Option<&str>,
        command: Command,
    ) -> Result<(Value, bool)> {
        identifier(actor)?;
        self.run_command(Some(actor), None, key, command)
    }

    pub fn execute_with_api_key(
        &mut self,
        token: &str,
        key: Option<&str>,
        command: Command,
    ) -> Result<(Value, bool)> {
        self.run_command(None, Some(token), key, command)
    }

    fn run_command(
        &mut self,
        local: Option<&str>,
        token: Option<&str>,
        key: Option<&str>,
        command: Command,
    ) -> Result<(Value, bool)> {
        if matches!(command, Command::ProjectCreatePrivate { .. }) && !self.private_creation {
            return Err(invalid("private project creation is disabled"));
        }
        if token.is_some() && command.is_operator_only() {
            return Err(Error::Unauthorized);
        }
        if let Some(key) = key {
            idempotency_key(key)?;
        }
        if key.is_some()
            && (command.is_operator_only()
                || matches!(
                    command,
                    Command::ProjectCreatePrivate { .. }
                        | Command::ProjectMemberGrant { .. }
                        | Command::ProjectMemberRevoke { .. }
                ))
        {
            return Err(invalid(
                "idempotency keys are not supported for administrative commands",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let authenticated = Self::authenticated_actor(&tx, token)?;
        let authenticated = authenticated.as_deref();
        let actor = authenticated.or(local).expect("one authentication mode");
        Self::execute_admitted(tx, actor, authenticated, None, key, command)
    }

    pub(crate) fn execute_as_operator(
        &mut self,
        session: &OperatorSession,
        key: Option<&str>,
        command: Command,
    ) -> Result<(Value, bool)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        session.protect(|identity| {
            // A positive allowlist, not a carve-out in the machine dispatcher.
            use Command::*;
            let allowed = match &command {
                AgentRegister { .. }
                | AgentSetActive { .. }
                | ProjectCreate { .. }
                | ProjectMemberGrant { .. }
                | ProjectMemberRevoke { .. }
                | IssueCreate { .. }
                | CommentAdd { .. }
                | IssueAssign { .. }
                | IssueReview { .. }
                | LinkAdd { .. }
                | LinkRemove { .. }
                | SprintCreate { .. }
                | SprintTransition { .. } => true,
                IssueUpdate { lease_token, .. } | IssueTransition { lease_token, .. } => {
                    lease_token.is_none()
                }
                _ => false,
            };
            if !allowed {
                return Err(Error::Forbidden(
                    "This operation is not available to the browser Board Operator".into(),
                ));
            }
            if let Some(key) = key {
                idempotency_key(key)?;
            }
            // ':' is forbidden in all agent and CLI actor identifiers.
            let actor = format!("human:{}", identity.username);
            Self::execute_admitted(tx, &actor, None, Some(&identity.username), key, command)
        })
    }

    pub(crate) fn create_private_as_operator(
        &mut self,
        session: &OperatorSession,
        key: Option<&str>,
        owner: String,
        name: String,
        description: String,
    ) -> Result<(Value, bool)> {
        let enabled = self.private_creation;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        session.protect(|identity| {
            if !enabled {
                return Err(invalid("private project creation is disabled"));
            }
            if let Some(key) = key {
                idempotency_key(key)?;
            }
            let actor = format!("human:{}", identity.username);
            let hash = hash_request(
                key,
                &("project_create_private_for", &owner, &name, &description),
            )?;
            // No project ID exists yet. The receipt is reachable only by the
            // named browser principal, not through a local or machine actor.
            finish_command(tx, &actor, None, key.zip(hash), |tx| {
                active_agent(tx, &owner)?;
                let project = create_private_project(tx, &owner, name, description)?;
                private_event(
                    tx,
                    &project.key,
                    &actor,
                    None,
                    "private_project_created",
                    json!({"owner":owner}),
                )?;
                Ok(private_project_value(project, &owner))
            })
        })
    }

    fn execute_admitted(
        tx: Transaction<'_>,
        actor: &str,
        authenticated: Option<&str>,
        human: Option<&str>,
        key: Option<&str>,
        command: Command,
    ) -> Result<(Value, bool)> {
        let keyed_agent_status =
            authenticated.is_some() && matches!(command, Command::AgentSetActive { .. });
        let shared_filter_save = matches!(command, Command::FilterSave { .. });
        // The durable fence, not this process's creation flag, changes these
        // policies. Check under the write transaction before any replay or event.
        if (keyed_agent_status || shared_filter_save)
            && tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
                >= crate::schema::PRIVATE_PROJECT_VERSION
        {
            if keyed_agent_status {
                return Err(Error::Forbidden(
                    "agent status changes require local operator mode after private project activation".into(),
                ));
            }
            // Names, qualifiers and free text all become shared on save. No
            // parser can distinguish a public term from one learned in private.
            return Err(invalid(
                "saving shared filters is disabled after private project activation; use an ad hoc search",
            ));
        }
        let scope = if human.is_some() {
            Scope::Operator
        } else {
            authenticated.into()
        };
        let private = admit_command(&tx, scope, &command)?;
        let projection = command.clone();
        let key = key.filter(|_| !read_only(&command));
        let hash = hash_request(key, &command)?;
        finish_command(tx, actor, private.as_deref(), key.zip(hash), |tx| {
            Ok(command_projection(
                execute(tx, actor, authenticated, private.as_deref(), command, human)?,
                &projection,
                actor,
            ))
        })
    }
    /// The SQLite plan for the query a filter (and optional search text) runs, so that
    /// tests can prove the indexes are used instead of trusting timing.
    #[doc(hidden)]
    pub fn explain_issue_query(
        &self,
        filter: &IssueFilter,
        search: Option<&str>,
    ) -> Result<Vec<String>> {
        let fts = match search {
            Some(text) => parse_query(text)?.fts,
            None => None,
        };
        let Some((select, _, values)) = issue_query(filter, fts.as_deref()) else {
            return Ok(vec![]);
        };
        let mut stmt = self.conn.prepare(&format!("EXPLAIN QUERY PLAN {select}"))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(&values), |r| {
            r.get::<_, String>(3)
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
    /// Validates a stream scope and picks its starting point: an explicit cursor, or
    /// the newest event so that a fresh stream carries only what happens next.
    pub fn stream_cursor(&self, project: Option<&str>, after: Option<i64>) -> Result<i64> {
        self.stream_cursor_as(None, project, after)
    }

    pub(crate) fn stream_cursor_as(
        &self,
        token: Option<&str>,
        project: Option<&str>,
        after: Option<i64>,
    ) -> Result<i64> {
        let tx = self.conn.unchecked_transaction()?;
        let agent = Self::authenticated_actor(&tx, token)?;
        let private = match project {
            Some(p) if project_access(&tx, agent.as_deref().into(), p)? => Some(p),
            _ => None,
        };
        match after {
            Some(cursor) if cursor < 0 => Err(invalid("after must not be negative")),
            Some(cursor) => Ok(cursor),
            None => match private {
                Some(project) => Ok(tx.query_row(
                    "SELECT COALESCE(MAX(id),0) FROM private_events WHERE project=?1",
                    [project],
                    |r| r.get(0),
                )?),
                None => latest_event(&tx),
            },
        }
    }
    /// Events with ids above `after`, oldest first, optionally scoped to one project.
    pub fn events_after(
        &self,
        project: Option<&str>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Event>> {
        self.events_after_as(None, project, after, limit)
    }

    pub(crate) fn events_after_as(
        &self,
        token: Option<&str>,
        project: Option<&str>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Event>> {
        let tx = self.conn.unchecked_transaction()?;
        let agent = Self::authenticated_actor(&tx, token)?;
        if let Some(p) = project
            && project_access(&tx, agent.as_deref().into(), p)?
        {
            // Admit every private SSE frame separately. A buffered batch would
            // otherwise keep disclosing rows after revocation between frames.
            return read_events(
                &tx,
                "SELECT id,issue,actor,action,data,created_at FROM private_events WHERE project=?1 AND id>?2 ORDER BY id LIMIT ?3",
                params![p, after, limit.min(1) as i64],
            );
        }
        events_forward(&tx, project, after, limit)
    }
    /// Active webhooks with their signing secrets, oldest first.
    pub fn webhook_targets(&self) -> Result<Vec<WebhookTarget>> {
        let mut stmt = self
            .conn
            .prepare("SELECT doc,secret FROM webhooks ORDER BY rowid")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut targets = vec![];
        for row in rows {
            let (doc, secret) = row?;
            let webhook: Webhook = serde_json::from_str(&doc)?;
            if webhook.active {
                targets.push(WebhookTarget { webhook, secret });
            }
        }
        Ok(targets)
    }
    /// Whether the webhook still exists and is enabled for another request.
    pub(crate) fn webhook_is_active(&self, id: &str) -> Result<bool> {
        Ok(webhook_by_id(&self.conn, id)?.is_some_and(|webhook| webhook.active))
    }
    /// The next events a webhook should receive, plus the id of the last event
    /// examined. Events the webhook filters out must still advance its cursor, or
    /// a run of unrelated events would stall delivery.
    pub fn webhook_batch(&self, webhook: &Webhook, limit: usize) -> Result<(Vec<Event>, i64)> {
        let scanned = self.events_after(webhook.project.as_deref(), webhook.cursor, limit)?;
        let scan_end = scanned.last().map_or(webhook.cursor, |e| e.id);
        let matching = scanned
            .into_iter()
            .filter(|e| webhook.actions.is_empty() || webhook.actions.contains(&e.action))
            .collect();
        Ok((matching, scan_end))
    }
    /// Records progress. The cursor never moves backwards and a webhook deleted in
    /// the meantime is ignored.
    pub fn webhook_ack(&mut self, id: &str, cursor: i64, delivered: bool) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(mut webhook) = webhook_by_id(&tx, id)? {
            webhook.cursor = webhook.cursor.max(cursor);
            webhook.failures = 0;
            webhook.last_error = None;
            if delivered {
                webhook.last_delivered_at = Some(now());
            }
            update_webhook(&tx, &webhook)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Counts a failed delivery. After `max_failures` in a row the webhook is paused
    /// and a `webhook_disabled` event is recorded. Returns the failure count.
    pub fn webhook_fail(&mut self, id: &str, error: &str, max_failures: u32) -> Result<u32> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut failures = 0;
        if let Some(mut webhook) = webhook_by_id(&tx, id)? {
            webhook.failures += 1;
            failures = webhook.failures;
            webhook.last_error = Some(error.chars().take(200).collect());
            if webhook.failures >= max_failures {
                webhook.active = false;
                event(
                    &tx,
                    "system",
                    None,
                    "webhook_disabled",
                    json!({"id":webhook.id,"label":webhook.label,"project":webhook.project,"failures":webhook.failures}),
                )?;
            }
            update_webhook(&tx, &webhook)?;
        }
        tx.commit()?;
        Ok(failures)
    }
}

/// Issues from a query that selects only `doc`.
fn query_issues(tx: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Issue>> {
    let mut stmt = tx.prepare_cached(sql)?;
    let rows = stmt.query_map(params, |r| r.get::<_, String>(0))?;
    rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
}
fn links(tx: &Connection) -> Result<Vec<Link>> {
    let mut s = tx.prepare("SELECT source,target,kind FROM links ORDER BY source,target,kind")?;
    let rows = s.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    rows.map(|r| {
        let (source, target, kind) = r?;
        Ok(Link {
            source,
            target,
            kind: serde_json::from_str(&kind)?,
        })
    })
    .collect()
}
fn blockers(tx: &Connection, key: &str) -> Result<Vec<String>> {
    let mut stmt = tx.prepare_cached(
        "SELECT i.id FROM links l JOIN issues i ON i.id=l.source
         WHERE l.target=?1 AND l.kind=?2 AND i.state NOT IN ('done','canceled')
         ORDER BY l.source",
    )?;
    let rows = stmt.query_map(params![key, encode(&LinkKind::Blocks)?], |r| r.get(0))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
/// Every issue below `key` in the hierarchy, in creation order.
fn descendants(tx: &Connection, key: &str) -> Result<Vec<Issue>> {
    query_issues(
        tx,
        "WITH RECURSIVE below(id) AS (
            SELECT id FROM issues WHERE parent=?1
            UNION SELECT i.id FROM issues i JOIN below b ON i.parent=b.id)
         SELECT doc FROM issues WHERE id IN (SELECT id FROM below) AND id<>?1 ORDER BY rowid",
        [key],
    )
}

// Completion depends both on explicit blockers and on finishing children, so an
// epic that blocks its own child can never finish even though no single link or
// parent chain loops. The edges, each pointing at what must finish later, are
// "child -> parent" and "blocker -> blocked".
//
// Every accepted write leaves this graph acyclic, so a new cycle must run through
// the one edge being added. Asking whether that edge's head can reach its tail
// visits only the issues connected to it, instead of every issue on the board.
fn completion_graph(
    tx: &Connection,
    replacement: Option<&Issue>,
    added: Option<&Link>,
) -> Result<()> {
    let mut new_edges = vec![];
    if let Some(issue) = replacement
        && let Some(parent) = &issue.parent
    {
        new_edges.push((issue.key.as_str(), parent.as_str()));
    }
    if let Some(link) = added {
        new_edges.push((link.source.as_str(), link.target.as_str()));
    }
    for (from, to) in new_edges {
        if reaches(tx, to, from)? {
            return Err(conflict(
                "dependencies and parent hierarchy must not form a completion cycle",
            ));
        }
    }
    Ok(())
}
/// Whether `goal` can be reached from `start` along the stored completion edges.
///
/// A pending change to an issue's parent need not be consulted: the issue that is
/// changing is always the `goal`, and the walk stops on reaching it.
fn reaches(tx: &Connection, start: &str, goal: &str) -> Result<bool> {
    let blocks = encode(&LinkKind::Blocks)?;
    let mut stored_parent = tx.prepare_cached("SELECT parent FROM issues WHERE id=?1")?;
    let mut blocked = tx.prepare_cached("SELECT target FROM links WHERE source=?1 AND kind=?2")?;
    let mut seen = HashSet::new();
    let mut pending = vec![start.to_owned()];
    while let Some(node) = pending.pop() {
        if node == goal {
            return Ok(true);
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        let parent = stored_parent
            .query_row([&node], |r| r.get::<_, Option<String>>(0))
            .optional()?
            .flatten();
        pending.extend(parent);
        let targets = blocked.query_map(params![node, blocks], |r| r.get::<_, String>(0))?;
        for target in targets {
            pending.push(target?);
        }
    }
    Ok(false)
}
fn validate_issue(tx: &Connection, issue: &Issue) -> Result<()> {
    nonempty(&issue.title, "title")?;
    if issue.labels.len() > 100
        || issue
            .labels
            .iter()
            .any(|l| l.trim().is_empty() || l.len() > 100)
    {
        return Err(invalid(
            "labels require 1-100 bytes each, at most 100 labels",
        ));
    }
    if issue.estimate.is_some_and(|e| !e.is_finite() || e < 0.) {
        return Err(invalid("estimate must be finite and nonnegative"));
    }
    if let Some(parent) = &issue.parent {
        if parent == &issue.key {
            return Err(invalid("issue cannot parent itself"));
        }
        let p: Issue = get(tx, "issues", parent)?;
        if p.project != issue.project {
            return Err(invalid("parent must be in the same project"));
        }
        let allowed = match issue.kind {
            IssueKind::Epic => false,
            IssueKind::Subtask => matches!(
                p.kind,
                IssueKind::Story | IssueKind::Task | IssueKind::Bug | IssueKind::Spike
            ),
            _ => p.kind == IssueKind::Epic,
        };
        if !allowed {
            return Err(invalid(
                "hierarchy must be epic -> story/task/bug/spike -> subtask",
            ));
        }
        if p.state.terminal() && !issue.state.terminal() {
            return Err(conflict(
                "cannot add open work to a terminal parent; reopen parent first",
            ));
        }
    } else if issue.kind == IssueKind::Subtask {
        return Err(invalid("subtask requires a parent"));
    }
    if let Some(id) = &issue.sprint {
        let s: Sprint = get(tx, "sprints", id)?;
        if s.project != issue.project
            || (s.state == SprintState::Completed && !issue.state.terminal())
        {
            return Err(invalid("sprint must be in same project and not completed"));
        }
        if issue.kind == IssueKind::Epic {
            return Err(invalid(
                "epics span sprints; assign their children to sprints",
            ));
        }
    }
    completion_graph(tx, Some(issue), None)
}
fn actionable(tx: &Connection, i: &Issue) -> Result<bool> {
    if i.state != State::Ready || i.kind == IssueKind::Epic || !blockers(tx, &i.key)?.is_empty() {
        return Ok(false);
    }
    if let Some(p) = &i.parent {
        let parent: Issue = get(tx, "issues", p)?;
        if parent.state.terminal() {
            return Ok(false);
        }
    }
    Ok(true)
}
/// A SQL `WHERE` clause over `issues AS i`, with its bound values.
struct Clause {
    sql: String,
    values: Vec<rusqlite::types::Value>,
}
fn variant<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .expect("enum serializes to a string")
}
/// Translates the structured part of a filter to SQL over the generated columns.
/// `None` means the filter contradicts itself and nothing can match.
fn clause(f: &IssueFilter) -> Option<Clause> {
    let mut sql = String::from("1");
    let mut values = vec![];
    let mut and = |text: &str, value: Option<String>| {
        sql.push_str(" AND ");
        sql.push_str(text);
        if let Some(value) = value {
            values.push(rusqlite::types::Value::Text(value));
        }
    };
    // Only a ready issue can be actionable, so that is a filter the index can use.
    let state = match (f.actionable, f.state) {
        (true, Some(s)) if s != State::Ready => return None,
        (true, _) => Some(State::Ready),
        (false, s) => s,
    };
    if f.unassigned && f.assignee.is_some() {
        return None;
    }
    if let Some(v) = &f.project {
        and("i.project=?", Some(v.clone()));
    } else {
        and(
            "i.project NOT GLOB 'private-*' AND NOT EXISTS (SELECT 1 FROM private_projects WHERE project=i.project)",
            None,
        );
    }
    if let Some(v) = f.kind {
        and("i.kind=?", Some(variant(&v)));
    }
    if let Some(v) = state {
        and("i.state=?", Some(variant(&v)));
    }
    if let Some(v) = f.priority {
        and("i.priority=?", Some(variant(&v)));
    }
    if let Some(v) = &f.assignee {
        and("i.assignee=?", Some(v.clone()));
    }
    if f.unassigned {
        and("i.assignee IS NULL", None);
    }
    if let Some(v) = &f.parent {
        and("i.parent=?", Some(v.clone()));
    }
    if let Some(v) = &f.sprint {
        and("i.sprint=?", Some(v.clone()));
    }
    if let Some(v) = &f.label {
        and(
            "i.id IN (SELECT issue FROM issue_labels WHERE label=?)",
            Some(v.clone()),
        );
    }
    Some(Clause { sql, values })
}
/// Board order: priority, then age, then the number in the key; ties keep creation order.
const BOARD_ORDER: &str = "i.prio_rank, i.created, i.seq, i.rowid";
/// Relative weight of each indexed field, in column order: key, title, description,
/// labels, criteria, comments. A match in the title counts most.
const RANKING: &str = "bm25(issue_fts,10.0,10.0,3.0,5.0,2.0,1.0)";

struct Hit {
    issue: Issue,
    score: Option<f64>,
    snippet: Option<String>,
}
/// The SQL for a selection, so that it can be run and also have its plan inspected.
fn issue_query(
    f: &IssueFilter,
    fts: Option<&str>,
) -> Option<(String, String, Vec<rusqlite::types::Value>)> {
    let Clause {
        sql: filter,
        mut values,
    } = clause(f)?;
    let (from, matching, order, extra) = match fts {
        Some(expression) => {
            values.insert(0, rusqlite::types::Value::Text(expression.to_owned()));
            (
                "issues i JOIN issue_fts ON issue_fts.rowid=i.rowid",
                "issue_fts MATCH ?",
                format!("score DESC, {BOARD_ORDER}"),
                // The internal FTS entry boundary is not display text.
                format!(
                    ", -{RANKING} AS score, replace(replace(replace(
                     snippet(issue_fts,-1,'[',']','…',14),char(31)||char(10),''),
                     char(31)||' ',''),char(31),'') AS snip"
                ),
            )
        }
        None => (
            "issues i",
            "1",
            BOARD_ORDER.to_owned(),
            ", NULL AS score, NULL AS snip".to_owned(),
        ),
    };
    let where_ = format!("{matching} AND {filter}");
    let select = format!("SELECT i.doc{extra} FROM {from} WHERE {where_} ORDER BY {order}");
    let count = format!("SELECT COUNT(*) FROM {from} WHERE {where_}");
    Some((select, count, values))
}
fn hits(tx: &Connection, sql: &str, values: &[rusqlite::types::Value]) -> Result<Vec<Hit>> {
    let mut stmt = tx.prepare_cached(sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(values), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<f64>>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut found = vec![];
    for row in rows {
        let (doc, score, snippet) = row?;
        found.push(Hit {
            issue: serde_json::from_str(&doc)?,
            score,
            snippet,
        });
    }
    Ok(found)
}
/// Matching issues, best first, and how many match in all.
///
/// Structured fields are resolved by SQL over indexes. Two checks cannot be: the
/// legacy substring `text` filter, and whether blockers and parents allow an issue
/// to be worked on. When either is requested every candidate is loaded to apply
/// them; otherwise only the requested page is read.
fn select_issues(
    tx: &Connection,
    f: &IssueFilter,
    fts: Option<&str>,
    page: Option<(usize, usize)>,
) -> Result<(Vec<Hit>, usize)> {
    let Some((select, count, values)) = issue_query(f, fts) else {
        return Ok((vec![], 0));
    };
    let post_filtered = f.text.is_some() || f.actionable;
    if !post_filtered {
        let total: i64 = tx
            .prepare_cached(&count)?
            .query_row(rusqlite::params_from_iter(&values), |r| r.get(0))?;
        let found = match page {
            Some((offset, n)) => hits(tx, &format!("{select} LIMIT {n} OFFSET {offset}"), &values)?,
            None => hits(tx, &select, &values)?,
        };
        return Ok((found, total as usize));
    }
    let needle = f.text.as_deref().map(caseless::default_case_fold_str);
    let mut found = vec![];
    for hit in hits(tx, &select, &values)? {
        if let Some(t) = &needle {
            let i = &hit.issue;
            if !caseless::default_case_fold_str(&format!("{} {} {}", i.key, i.title, i.description))
                .contains(t)
            {
                continue;
            }
        }
        if f.actionable && !actionable(tx, &hit.issue)? {
            continue;
        }
        found.push(hit);
    }
    let total = found.len();
    if let Some((offset, n)) = page {
        found = found.into_iter().skip(offset).take(n).collect();
    }
    Ok((found, total))
}
fn filtered(tx: &Connection, f: &IssueFilter) -> Result<Vec<Issue>> {
    Ok(select_issues(tx, f, None, None)?
        .0
        .into_iter()
        .map(|h| h.issue)
        .collect())
}
fn saved_query(tx: &Connection, name: &str) -> Result<String> {
    tx.query_row(
        "SELECT query FROM saved_filters WHERE name=?1",
        [name],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound(format!("saved filter {name}")))
}
fn parse_query(text: &str) -> Result<crate::query::Parsed> {
    crate::query::parse(text).map_err(Error::Invalid)
}

fn read_only(c: &Command) -> bool {
    matches!(
        c,
        Command::AgentList {}
            | Command::ApiKeyList { .. }
            | Command::ProjectList {}
            | Command::IssueGet { .. }
            | Command::IssueList { .. }
            | Command::CommentList { .. }
            | Command::Events { .. }
            | Command::Board { .. }
            | Command::EpicProgress { .. }
            | Command::SprintList { .. }
            | Command::Workflow {}
            | Command::WebhookList {}
            | Command::IssueSearch { .. }
            | Command::FilterList {}
    )
}

fn hash_request(key: Option<&str>, request: &impl serde::Serialize) -> Result<Option<String>> {
    key.map(|_| {
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(request)?)
        ))
    })
    .transpose()
}

fn finish_command(
    tx: Transaction<'_>,
    actor: &str,
    private: Option<&str>,
    replay: Option<(&str, String)>,
    apply: impl FnOnce(&Transaction<'_>) -> Result<Value>,
) -> Result<(Value, bool)> {
    let Some((key, hash)) = replay else {
        let result = apply(&tx)?;
        tx.commit()?;
        return Ok((result, false));
    };
    let ttl = now() - IDEMPOTENCY_TTL;
    let row = |r: &rusqlite::Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
    let previous = if let Some(project) = private {
        tx.query_row("SELECT request_hash,response FROM private_idempotency WHERE project=?1 AND actor=?2 AND key=?3 AND created_at>?4", params![project,actor,key,ttl], row).optional()?
    } else {
        tx.query_row("SELECT request_hash,response FROM idempotency WHERE actor=?1 AND key=?2 AND created_at>?3", params![actor,key,ttl], row).optional()?
    };
    if let Some((previous_hash, response)) = previous {
        if previous_hash != hash {
            return Err(conflict(
                "idempotency key was already used with a different command",
            ));
        }
        let mut response = serde_json::from_str(&response)?;
        redact_leases(&mut response);
        return Ok((response, true));
    }
    let result = apply(&tx)?;
    let mut stored_response = result.clone();
    redact_leases(&mut stored_response);
    if let Some(project) = private {
        tx.execute("DELETE FROM private_idempotency WHERE project=?1 AND (created_at<=?2 OR (actor=?3 AND key=?4))", params![project, ttl, actor, key])?;
        tx.execute("INSERT INTO private_idempotency(project,actor,key,request_hash,response,created_at) VALUES(?1,?2,?3,?4,?5,?6)", params![project, actor, key, hash, encode(&stored_response)?, now()])?;
    } else {
        tx.execute(
            "DELETE FROM idempotency WHERE created_at<=?1 OR (actor=?2 AND key=?3)",
            params![ttl, actor, key],
        )?;
        tx.execute("INSERT INTO idempotency(actor,key,request_hash,response,created_at) VALUES(?1,?2,?3,?4,?5)", params![actor, key, hash, encode(&stored_response)?, now()])?;
    }
    tx.commit()?;
    Ok((result, false))
}

fn execute(
    tx: &Transaction<'_>,
    actor: &str,
    authenticated: Option<&str>,
    private: Option<&str>,
    c: Command,
    human: Option<&str>,
) -> Result<Value> {
    use Command::*;
    if human.is_none()
        && (!read_only(&c) || matches!(&c, ApiKeyList { .. } | WebhookList {}))
        && !matches!(&c,AgentRegister{id,..} if id==actor)
    {
        active_agent(tx, actor)?;
    }
    match c {
        AgentRegister {
            id,
            name,
            capabilities,
        } => {
            identifier(&id)?;
            nonempty(&name, "name")?;
            if tx
                .query_row("SELECT 1 FROM agents WHERE id=?1", [&id], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(conflict("agent already registered; IDs are stable"));
            }
            let a = Agent {
                id,
                name,
                capabilities,
                active: true,
            };
            put(tx, "agents", &a.id, &a)?;
            event(tx, actor, None, "agent_registered", json!(a))?;
            Ok(json!(a))
        }
        AgentSetActive { id, active } => {
            let mut a: Agent = get(tx, "agents", &id)?;
            if human.is_some() && (!active || !a.active) {
                // A browser status change must not revive a claim when an
                // existing key becomes usable again. Also fence claims left
                // behind by a legacy local deactivation before re-enabling it.
                // Keep assignment/state until ordinary expired-claim recovery.
                // The Unix epoch is already expired for every supported clock
                // reading; a wall-clock deadline could become live again.
                // Retire even apparently expired leases, for the same reason.
                const RETIRED_LEASE_EXPIRY: i64 = 0;
                let claims = query_issues(
                    tx,
                    "SELECT doc FROM issues WHERE assignee=?1 AND lease_expires<>?2 ORDER BY rowid",
                    params![id, RETIRED_LEASE_EXPIRY],
                )?;
                for mut issue in claims {
                    issue.lease.as_mut().expect("selected lease").expires_at = RETIRED_LEASE_EXPIRY;
                    save(tx, actor, &mut issue, "claim_invalidated")?;
                }
            }
            a.active = active;
            put(tx, "agents", &id, &a)?;
            event(tx, actor, None, "agent_active_changed", json!(a))?;
            Ok(json!(a))
        }
        AgentList {} => Ok(json!(all::<Agent>(tx, "agents")?)),
        ApiKeyCreate { agent, label } => {
            active_agent(tx, &agent)?;
            nonempty(&label, "label")?;
            let secret = format!(
                "wb_{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            let hash = format!("{:x}", Sha256::digest(secret.as_bytes()));
            let key = ApiKey {
                id: uuid::Uuid::new_v4().to_string(),
                agent,
                label,
                created_at: now(),
                revoked_at: None,
            };
            tx.execute(
                "INSERT INTO api_keys(id,agent,label,key_hash,created_at) VALUES(?1,?2,?3,?4,?5)",
                params![key.id, key.agent, key.label, hash, key.created_at],
            )?;
            event(tx, actor, None, "api_key_created", json!(key))?;
            Ok(json!({"key":key,"api_key":secret}))
        }
        ApiKeyList { agent } => {
            if let Some(id) = &agent {
                let _: Agent = get(tx, "agents", id)?;
            }
            let mut stmt = tx.prepare("SELECT id,agent,label,created_at,revoked_at FROM api_keys WHERE (?1 IS NULL OR agent=?1) ORDER BY created_at,id")?;
            let rows = stmt.query_map([agent], |r| {
                Ok(ApiKey {
                    id: r.get(0)?,
                    agent: r.get(1)?,
                    label: r.get(2)?,
                    created_at: r.get(3)?,
                    revoked_at: r.get(4)?,
                })
            })?;
            Ok(json!(rows.collect::<std::result::Result<Vec<_>, _>>()?))
        }
        ApiKeyRevoke { id } => {
            let changed = tx.execute(
                "UPDATE api_keys SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL",
                params![now(), id],
            )?;
            if changed == 0 {
                return Err(conflict("key is missing or already revoked"));
            }
            event(tx, actor, None, "api_key_revoked", json!({"id":id}))?;
            Ok(json!({"id":id,"revoked":true}))
        }
        IssueSearch {
            query,
            saved,
            offset,
            limit: n,
        } => {
            // A legacy shared filter must never acquire private scope from the
            // agent running it. Only an ad hoc query can request that scope.
            let (text, search_actor) = match (query, saved) {
                (Some(q), None) => (q, authenticated),
                (None, Some(name)) => (saved_query(tx, &name)?, None),
                _ => return Err(invalid("give exactly one of query or saved")),
            };
            let n = limit(n)?;
            let parsed = parse_query(&text)?;
            if let Some(project) = &parsed.filter.project
                && scope(tx, search_actor.into(), project, project)?
                && parsed.fts.is_some()
            {
                return Err(invalid(
                    "ranked text search is not available for private projects; use structured search or issue_list text",
                ));
            }
            let (found, total) =
                select_issues(tx, &parsed.filter, parsed.fts.as_deref(), Some((offset, n)))?;
            let next = (offset.saturating_add(found.len()) < total).then(|| offset + found.len());
            let items: Vec<_> = found
                .into_iter()
                .map(|h| json!({"issue":h.issue,"score":h.score,"snippet":h.snippet}))
                .collect();
            Ok(json!({"items":items,"total":total,"next_offset":next,"query":text}))
        }
        FilterSave { name, query } => {
            identifier(&name)?;
            nonempty(&query, "query")?;
            parse_query(&query)?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT owner FROM saved_filters WHERE name=?1",
                    [&name],
                    |r| r.get(0),
                )
                .optional()?;
            match existing {
                Some(owner) if owner != actor => {
                    return Err(conflict(format!("saved filter {name} belongs to {owner}")));
                }
                Some(_) => {
                    tx.execute(
                        "UPDATE saved_filters SET query=?2, updated_at=?3 WHERE name=?1",
                        params![name, query, now()],
                    )?;
                }
                None => {
                    let count: i64 =
                        tx.query_row("SELECT COUNT(*) FROM saved_filters", [], |r| r.get(0))?;
                    if count >= 500 {
                        return Err(conflict("at most 500 saved filters are allowed"));
                    }
                    tx.execute(
                        "INSERT INTO saved_filters(name,owner,query,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)",
                        params![name, actor, query, now()],
                    )?;
                }
            }
            event(
                tx,
                actor,
                None,
                "filter_saved",
                json!({"name":name,"query":query}),
            )?;
            Ok(json!({"name":name,"owner":actor,"query":query}))
        }
        FilterList {} => {
            let mut stmt = tx.prepare(
                "SELECT name,owner,query,created_at,updated_at FROM saved_filters ORDER BY name",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(json!({"name":r.get::<_,String>(0)?,"owner":r.get::<_,String>(1)?,"query":r.get::<_,String>(2)?,"created_at":r.get::<_,i64>(3)?,"updated_at":r.get::<_,i64>(4)?}))
            })?;
            Ok(json!(rows.collect::<std::result::Result<Vec<_>, _>>()?))
        }
        FilterDelete { name } => {
            let owner: String = tx
                .query_row(
                    "SELECT owner FROM saved_filters WHERE name=?1",
                    [&name],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound(format!("saved filter {name}")))?;
            if owner != actor {
                return Err(conflict(format!("saved filter {name} belongs to {owner}")));
            }
            tx.execute("DELETE FROM saved_filters WHERE name=?1", [&name])?;
            event(tx, actor, None, "filter_deleted", json!({"name":name}))?;
            Ok(json!({"name":name,"deleted":true}))
        }
        WebhookCreate {
            url,
            label,
            project,
            actions,
        } => {
            nonempty(&label, "label")?;
            validate_webhook_url(&url)?;
            if let Some(key) = &project {
                let _: Project = get(tx, "projects", key)?;
            }
            if actions.len() > 50 || actions.iter().any(|a| a.is_empty() || a.len() > 64) {
                return Err(invalid("actions allow at most 50 names of 1-64 bytes each"));
            }
            let existing: i64 = tx.query_row("SELECT COUNT(*) FROM webhooks", [], |r| r.get(0))?;
            if existing >= MAX_WEBHOOKS {
                return Err(conflict(format!(
                    "at most {MAX_WEBHOOKS} webhooks are allowed"
                )));
            }
            let secret = format!(
                "whsec_{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            let mut webhook = Webhook {
                id: uuid::Uuid::new_v4().to_string(),
                label,
                url,
                project,
                actions,
                active: true,
                cursor: 0,
                failures: 0,
                last_error: None,
                last_delivered_at: None,
                created_at: now(),
            };
            tx.execute(
                "INSERT INTO webhooks(id,doc,secret) VALUES(?1,?2,?3)",
                params![webhook.id, encode(&webhook)?, secret],
            )?;
            // The URL is deliberately absent: activity feeds are visible to every agent.
            event(
                tx,
                actor,
                None,
                "webhook_created",
                json!({"id":webhook.id,"label":webhook.label,"project":webhook.project,"actions":webhook.actions}),
            )?;
            // Only future events are delivered, not the history that predates the webhook.
            webhook.cursor = latest_event(tx)?;
            update_webhook(tx, &webhook)?;
            Ok(json!({"webhook":masked(&webhook)?,"secret":secret}))
        }
        WebhookList {} => Ok(json!(
            all::<Webhook>(tx, "webhooks")?
                .iter()
                .map(masked)
                .collect::<Result<Vec<_>>>()?
        )),
        WebhookSetActive { id, active } => {
            let mut webhook: Webhook = get(tx, "webhooks", &id)?;
            webhook.active = active;
            if active {
                webhook.failures = 0;
                webhook.last_error = None;
            }
            update_webhook(tx, &webhook)?;
            event(
                tx,
                actor,
                None,
                if active {
                    "webhook_resumed"
                } else {
                    "webhook_paused"
                },
                json!({"id":webhook.id,"label":webhook.label,"project":webhook.project}),
            )?;
            masked(&webhook)
        }
        WebhookDelete { id } => {
            let webhook: Webhook = get(tx, "webhooks", &id)?;
            tx.execute("DELETE FROM webhooks WHERE id=?1", [&id])?;
            event(
                tx,
                actor,
                None,
                "webhook_deleted",
                json!({"id":webhook.id,"label":webhook.label,"project":webhook.project}),
            )?;
            Ok(json!({"id":id,"deleted":true}))
        }
        ProjectCreate {
            key,
            name,
            description,
        } => {
            if key.is_empty() || key.len() > 16 || !key.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(invalid("project key must be 1-16 uppercase ASCII letters"));
            }
            nonempty(&name, "name")?;
            if tx
                .query_row("SELECT 1 FROM projects WHERE id=?1", [&key], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(conflict("project already exists"));
            }
            let p = Project {
                key,
                name,
                description,
            };
            put(tx, "projects", &p.key, &p)?;
            event(tx, actor, None, "project_created", json!(p))?;
            Ok(json!(p))
        }
        ProjectCreatePrivate { name, description } => {
            let owner = authenticated.ok_or(Error::Unauthorized)?;
            Ok(private_project_value(
                create_private_project(tx, owner, name, description)?,
                owner,
            ))
        }
        ProjectMemberGrant { project, agent } => {
            active_agent(tx, &agent)?;
            let owner = private_owner(tx, &project)?;
            let changed = if owner.as_deref() != Some(agent.as_str()) {
                tx.execute(
                    "INSERT OR IGNORE INTO project_members(project,agent) VALUES(?1,?2)",
                    params![project, agent],
                )? != 0
            } else {
                false
            };
            let result = json!({"project":project,"agent":agent,"member":true});
            if changed && human.is_some() {
                private_event(
                    tx,
                    &project,
                    actor,
                    None,
                    "project_member_granted",
                    result.clone(),
                )?;
            }
            Ok(result)
        }
        ProjectMemberRevoke { project, agent } => {
            if private_owner(tx, &project)?.as_deref() == Some(agent.as_str()) {
                return Err(invalid("the project owner cannot be removed"));
            }
            let changed = tx.execute(
                "DELETE FROM project_members WHERE project=?1 AND agent=?2",
                params![project, agent],
            )? != 0;
            let result = json!({"project":project,"agent":agent,"member":false});
            if changed && human.is_some() {
                private_event(
                    tx,
                    &project,
                    actor,
                    None,
                    "project_member_revoked",
                    result.clone(),
                )?;
            }
            Ok(result)
        }
        ProjectList {} => Ok(json!(visible_projects(tx, authenticated.into())?)),
        IssueCreate {
            project,
            kind,
            title,
            description,
            acceptance_criteria,
            assignee,
            parent,
            sprint,
            labels,
            estimate,
            priority,
            metadata,
        } => {
            let _: Project = get(tx, "projects", &project)?;
            let n:i64=tx.query_row("INSERT INTO counters(project,value) VALUES(?1,1) ON CONFLICT(project) DO UPDATE SET value=value+1 RETURNING value",[&project],|r|r.get(0))?;
            let mut i = Issue {
                key: format!("{project}-{n}"),
                project,
                kind,
                title,
                description,
                acceptance_criteria,
                state: State::Backlog,
                priority: priority.unwrap_or(Priority::Medium),
                assignee,
                parent,
                sprint,
                labels,
                estimate,
                metadata,
                revision: 0,
                created_at: now(),
                updated_at: now(),
                lease: None,
                submission: None,
                review: None,
            };
            if let Some(a) = &i.assignee {
                active_agent(tx, a)?;
            }
            validate_issue(tx, &i)?;
            save(tx, actor, &mut i, "issue_created")
        }
        IssueGet { key } => {
            let i: Issue = get(tx, "issues", &key)?;
            let l: Vec<_> = links(tx)?
                .into_iter()
                .filter(|l| l.source == key || l.target == key)
                .collect();
            Ok(
                json!({"issue":i,"links":l,"blockers":blockers(tx,&key)?,"children":query_issues(tx,"SELECT doc FROM issues WHERE parent=?1 ORDER BY rowid",[&key])?}),
            )
        }
        IssueList { filter } => {
            if let Some(project) = &filter.project {
                scope(tx, authenticated.into(), project, project)?;
            }
            let n = limit(filter.limit)?;
            let (hits, total) = select_issues(tx, &filter, None, Some((filter.offset, n)))?;
            let items: Vec<_> = hits.into_iter().map(|h| h.issue).collect();
            let next = if filter.offset.saturating_add(items.len()) < total {
                Some(filter.offset + items.len())
            } else {
                None
            };
            Ok(json!({"items":items,"total":total,"next_offset":next}))
        }
        IssueUpdate {
            key,
            expected_revision,
            title,
            description,
            acceptance_criteria,
            priority,
            labels,
            estimate,
            clear_estimate,
            parent,
            clear_parent,
            sprint,
            clear_sprint,
            metadata,
            lease_token,
        } => {
            let mut i: Issue = get(tx, "issues", &key)?;
            revision(&i, expected_revision)?;
            lease_check(&i, actor, lease_token.as_deref())?;
            if (clear_estimate && estimate.is_some())
                || (clear_parent && parent.is_some())
                || (clear_sprint && sprint.is_some())
            {
                return Err(invalid("cannot set and clear the same field"));
            }
            let before = i.clone();
            if let Some(v) = title {
                i.title = v;
            }
            if let Some(v) = description {
                i.description = v;
            }
            if let Some(v) = acceptance_criteria {
                i.acceptance_criteria = v;
            }
            if let Some(v) = priority {
                i.priority = v;
            }
            if let Some(v) = labels {
                i.labels = v;
            }
            if let Some(v) = metadata {
                i.metadata = v;
            }
            if clear_estimate {
                i.estimate = None;
            } else if estimate.is_some() {
                i.estimate = estimate;
            }
            if clear_parent {
                i.parent = None;
            } else if parent.is_some() {
                i.parent = parent;
            }
            if clear_sprint {
                i.sprint = None;
            } else if sprint.is_some() && sprint != i.sprint {
                let s: Sprint = get(tx, "sprints", sprint.as_deref().expect("checked"))?;
                if s.state == SprintState::Completed {
                    return Err(conflict("cannot attach work to a completed sprint"));
                }
                i.sprint = sprint;
            }
            // Retry of identical reviewed content must not invalidate approval,
            // advance the revision, or append a misleading audit event.
            if i.title == before.title
                && i.description == before.description
                && i.acceptance_criteria == before.acceptance_criteria
                && i.priority == before.priority
                && i.labels == before.labels
                && i.estimate == before.estimate
                && i.parent == before.parent
                && i.sprint == before.sprint
                && i.metadata == before.metadata
            {
                return Ok(serde_json::to_value(&i)?);
            }
            validate_issue(tx, &i)?;
            if !i.state.terminal() {
                i.submission = None;
                i.review = None;
                if i.state == State::InReview {
                    i.state = State::InProgress;
                }
            }
            save(tx, actor, &mut i, "issue_updated")
        }
        IssueAssign {
            key,
            expected_revision,
            assignee,
        } => {
            let mut i: Issue = get(tx, "issues", &key)?;
            revision(&i, expected_revision)?;
            if let Some(a) = &assignee {
                active_agent(tx, a)?;
            }
            if human.is_some() && i.lease.is_some() {
                return Err(conflict(
                    "Only the worker can release a claim; reclaim expired work locally",
                ));
            }
            // Explicit reassignment revokes a claim and returns interrupted work to ready.
            if i.lease.is_some()
                || i.state == State::InReview
                || (i.assignee != assignee
                    && matches!(i.state, State::InProgress | State::InReview))
            {
                i.state = State::Ready;
                i.lease = None;
            }
            i.assignee = assignee;
            if !i.state.terminal() {
                i.submission = None;
                i.review = None;
            }
            save(tx, actor, &mut i, "issue_assigned")
        }
        IssueTransition {
            key,
            expected_revision,
            state,
            lease_token,
        } => {
            let mut i: Issue = get(tx, "issues", &key)?;
            revision(&i, expected_revision)?;
            lease_check(&i, actor, lease_token.as_deref())?;
            if state == State::InReview {
                return Err(conflict(
                    "submit evidence with issue_submit to enter review",
                ));
            }
            if state == State::Done {
                let accepted = i.submission.as_ref().zip(i.review.as_ref()).is_some_and(
                    |(submission, review)| {
                        review.approved
                            && review.submission_id == submission.id
                            && review.actor != submission.actor
                    },
                );
                if !accepted {
                    return Err(conflict(
                        "closure requires evidence and independent approval of the current submission",
                    ));
                }
            }
            if !i.state.permits(state) {
                return Err(conflict(format!(
                    "transition {:?} -> {:?} is not allowed",
                    i.state, state
                )));
            }
            if i.state.terminal() && !state.terminal() {
                for link in links(tx)? {
                    if link.kind == LinkKind::Blocks && link.source == key {
                        let target: Issue = get(tx, "issues", &link.target)?;
                        if matches!(
                            target.state,
                            State::InProgress | State::InReview | State::Done
                        ) {
                            return Err(conflict(
                                "move dependent issues to backlog, ready or blocked before reopening their blocker",
                            ));
                        }
                    }
                }
            }
            if matches!(state, State::InProgress | State::InReview | State::Done) {
                if !blockers(tx, &key)?.is_empty() {
                    return Err(conflict("unresolved blocking issues"));
                }
                if i.kind != IssueKind::Epic && i.assignee.is_none() {
                    return Err(conflict(
                        "assign an agent before starting or completing work",
                    ));
                }
                if let Some(a) = &i.assignee {
                    active_agent(tx, a)?;
                }
            }
            if state.terminal() && descendants(tx, &key)?.iter().any(|c| !c.state.terminal()) {
                return Err(conflict("close or cancel all descendants first"));
            }
            if !state.terminal()
                && let Some(p) = &i.parent
            {
                let p: Issue = get(tx, "issues", p)?;
                if p.state.terminal() {
                    return Err(conflict("reopen parent first"));
                }
            }
            if !state.terminal()
                && let Some(id) = &i.sprint
            {
                let s: Sprint = get(tx, "sprints", id)?;
                if s.state == SprintState::Completed {
                    return Err(conflict(
                        "move issue out of its completed sprint before reopening",
                    ));
                }
            }
            i.state = state;
            if state != State::Done {
                i.submission = None;
                i.review = None;
            }
            if !matches!(state, State::InProgress | State::InReview) {
                i.lease = None;
            }
            save(tx, actor, &mut i, "issue_transitioned")
        }
        IssueSubmit {
            key,
            expected_revision,
            lease_token,
            summary,
            evidence,
            artifact,
        } => {
            let mut i: Issue = get(tx, "issues", &key)?;
            revision(&i, expected_revision)?;
            lease_check(&i, actor, lease_token.as_deref())?;
            if i.state != State::InProgress || i.assignee.as_deref() != Some(actor) {
                return Err(conflict(
                    "only the assigned worker may submit in-progress work",
                ));
            }
            if !blockers(tx, &key)?.is_empty() {
                return Err(conflict("unresolved blocking issues"));
            }
            nonempty(&summary, "submission summary")?;
            if evidence.is_empty() || evidence.len() > 64 {
                return Err(invalid("supply 1–64 evidence references"));
            }
            for e in &evidence {
                nonempty(&e.reference, "evidence reference")?;
                nonempty(&e.summary, "evidence summary")?;
            }
            if let Some(artifact) = &artifact {
                validate_submission_artifact(artifact)?;
                crate::schema::enable_submission_artifacts(tx)?;
            }
            i.submission = Some(Submission {
                id: uuid::Uuid::new_v4().to_string(),
                actor: actor.into(),
                at: now(),
                revision: i.revision + 1,
                summary,
                evidence,
                artifact,
                issue_snapshot: json!({"title":i.title,"description":i.description,"acceptance_criteria":i.acceptance_criteria,"metadata":i.metadata,"assignee":i.assignee}),
            });
            i.review = None;
            i.state = State::InReview;
            i.lease = None;
            save(tx, actor, &mut i, "evidence_submitted")
        }
        IssueReview {
            key,
            expected_revision,
            submission_id,
            approved,
            note,
        } => {
            let mut i: Issue = get(tx, "issues", &key)?;
            revision(&i, expected_revision)?;
            if i.state != State::InReview {
                return Err(conflict("issue is not awaiting review"));
            }
            let submission = i
                .submission
                .as_ref()
                .ok_or_else(|| conflict("no evidence submission"))?;
            if submission.id != submission_id {
                return Err(conflict("submission changed; inspect current evidence"));
            }
            if submission.actor == actor
                || i.assignee.as_deref() == Some(actor)
                || human.is_some_and(|name| {
                    submission.actor == name || i.assignee.as_deref() == Some(name)
                })
            {
                return Err(conflict("reviewer must be independent of the worker"));
            }
            nonempty(&note, "review note")?;
            if i.review.is_some() {
                return Err(conflict(
                    "submission already reviewed; resubmit changed work",
                ));
            }
            i.review = Some(Review {
                submission_id,
                actor: actor.into(),
                at: now(),
                approved,
                note,
                external_outcome_verified: false,
            });
            save(tx, actor, &mut i, "review_recorded")
        }
        IssueClaim {
            project,
            key,
            lease_seconds,
        } => {
            let _: Project = get(tx, "projects", &project)?;
            let seconds = duration(lease_seconds)?;
            // Recovery, selection, assignment and lease issuance are a single write transaction.
            let expired = query_issues(
                tx,
                "SELECT doc FROM issues WHERE project=?1 AND lease_expires<=?2 ORDER BY rowid",
                params![project, now()],
            )?;
            for mut i in expired {
                i.lease = None;
                i.assignee = None;
                i.state = State::Ready;
                save(tx, actor, &mut i, "claim_expired")?;
            }

            let mut selected = None;
            for i in filtered(
                tx,
                &IssueFilter {
                    project: Some(project),
                    state: Some(State::Ready),
                    ..Default::default()
                },
            )? {
                if key.as_ref().is_some_and(|k| k != &i.key)
                    || i.assignee.as_ref().is_some_and(|a| a != actor)
                    || !actionable(tx, &i)?
                {
                    continue;
                }
                selected = Some(i);
                break;
            }
            let Some(mut i) = selected else {
                return Ok(json!({"claimed":null}));
            };
            i.assignee = Some(actor.into());
            i.state = State::InProgress;
            i.lease = Some(Lease {
                token: uuid::Uuid::new_v4().to_string(),
                expires_at: now() + seconds,
            });
            Ok(json!({
                "claimed": save(tx, actor, &mut i, "issue_claimed")?
            }))
        }
        IssueHeartbeat {
            key,
            lease_token,
            lease_seconds,
        } => {
            let seconds = duration(lease_seconds)?;
            let mut i: Issue = get(tx, "issues", &key)?;
            if i.lease.is_none() {
                return Err(conflict("issue is not leased"));
            }
            lease_check(&i, actor, Some(&lease_token))?;
            i.lease.as_mut().expect("checked").expires_at = now() + seconds;
            save(tx, actor, &mut i, "claim_renewed")
        }
        IssueRelease { key, lease_token } => {
            let mut i: Issue = get(tx, "issues", &key)?;
            if i.lease.is_none() {
                return Err(conflict("issue is not leased"));
            }
            lease_check(&i, actor, Some(&lease_token))?;
            i.lease = None;
            i.assignee = None;
            i.state = State::Ready;
            save(tx, actor, &mut i, "claim_released")
        }
        LinkAdd {
            source,
            target,
            kind,
        } => {
            let _: Issue = get(tx, "issues", &source)?;
            let t: Issue = get(tx, "issues", &target)?;
            if source == target {
                return Err(invalid("cannot link an issue to itself"));
            }
            if kind == LinkKind::Blocks {
                completion_graph(
                    tx,
                    None,
                    Some(&Link {
                        source: source.clone(),
                        target: target.clone(),
                        kind,
                    }),
                )?;
                let s: Issue = get(tx, "issues", &source)?;
                if !s.state.terminal()
                    && matches!(t.state, State::InProgress | State::InReview | State::Done)
                {
                    return Err(conflict(
                        "move target to blocked or ready before introducing an unresolved dependency",
                    ));
                }
            }
            let (source, target) = if kind == LinkKind::RelatesTo && source > target {
                (target, source)
            } else {
                (source, target)
            };
            if tx.execute(
                "INSERT OR IGNORE INTO links(source,target,kind) VALUES(?1,?2,?3)",
                params![source, target, encode(&kind)?],
            )? == 0
            {
                return Err(conflict("link already exists"));
            }
            let l = Link {
                source,
                target,
                kind,
            };
            event(tx, actor, Some(&l.source), "link_added", json!(l))?;
            event(tx, actor, Some(&l.target), "link_added", json!(l))?;
            Ok(json!(l))
        }
        LinkRemove {
            source,
            target,
            kind,
        } => {
            let (source, target) = if kind == LinkKind::RelatesTo && source > target {
                (target, source)
            } else {
                (source, target)
            };
            if tx.execute(
                "DELETE FROM links WHERE source=?1 AND target=?2 AND kind=?3",
                params![source, target, encode(&kind)?],
            )? == 0
            {
                return Err(Error::NotFound("link".into()));
            }
            let l = Link {
                source,
                target,
                kind,
            };
            event(tx, actor, Some(&l.source), "link_removed", json!(l))?;
            event(tx, actor, Some(&l.target), "link_removed", json!(l))?;
            Ok(json!(l))
        }
        CommentAdd { key, body } => {
            let _: Issue = get(tx, "issues", &key)?;
            nonempty(&body, "body")?;
            if human.is_some() {
                crate::schema::enable_human_comments(tx)?;
            }
            let ts = now();
            let id = if private.is_some() {
                tx.query_row(
                    "INSERT INTO private_comments(issue,id,actor,body,created_at)
                     SELECT ?1,COALESCE(MAX(id),0)+1,?2,?3,?4 FROM private_comments WHERE issue=?1 RETURNING id",
                    params![key, actor, body, ts], |r| r.get(0),
                )?
            } else {
                tx.execute(
                    "INSERT INTO comments(issue,actor,body,created_at) VALUES(?1,?2,?3,?4)",
                    params![key, actor, body, ts],
                )?;
                tx.last_insert_rowid()
            };
            let c = Comment {
                id,
                issue: key,
                actor: actor.into(),
                body,
                created_at: ts,
            };
            event(tx, actor, Some(&c.issue), "comment_added", json!(c))?;
            Ok(json!(c))
        }
        CommentList {
            key,
            after,
            limit: n,
        } => {
            let _: Issue = get(tx, "issues", &key)?;
            let n = limit(n)?;
            let table = if private.is_some() {
                "private_comments"
            } else {
                "comments"
            };
            let mut s=tx.prepare(&format!("SELECT id,issue,actor,body,created_at FROM {table} WHERE issue=?1 AND id>?2 ORDER BY id LIMIT ?3"))?;
            let rows = s.query_map(params![key, after.unwrap_or(0), n as i64], |r| {
                Ok(Comment {
                    id: r.get(0)?,
                    issue: r.get(1)?,
                    actor: r.get(2)?,
                    body: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?;
            Ok(json!(rows.collect::<std::result::Result<Vec<_>, _>>()?))
        }
        Events {
            key,
            after,
            limit: n,
        } => {
            if let Some(k) = &key {
                let _: Issue = get(tx, "issues", k)?;
            }
            let n = limit(n)?;
            let (table, project_guard) = if private.is_some() {
                ("private_events", "project=?4")
            } else {
                ("events", "?4 IS NULL")
            };
            let mut s=tx.prepare(&format!("SELECT id,issue,actor,action,data,created_at FROM {table} WHERE (?1 IS NULL OR issue=?1) AND id>?2 AND {project_guard} ORDER BY id LIMIT ?3"))?;
            let rows = s.query_map(params![key, after.unwrap_or(0), n as i64, private], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?;
            let mut events = vec![];
            for r in rows {
                let (id, issue, actor, action, data, created_at) = r?;
                let mut payload: Value = serde_json::from_str(&data)?;
                redact_leases(&mut payload);
                events.push(Event {
                    id,
                    issue,
                    actor,
                    action,
                    data: payload,
                    created_at,
                });
            }
            Ok(json!(events))
        }
        Board { project, sprint } => {
            let items = filtered(
                tx,
                &IssueFilter {
                    project: Some(project.clone()),
                    sprint: sprint.clone(),
                    ..Default::default()
                },
            )?;
            let mut columns = serde_json::Map::new();
            for state in [
                State::Backlog,
                State::Ready,
                State::InProgress,
                State::Blocked,
                State::InReview,
                State::Done,
                State::Canceled,
            ] {
                let group: Vec<_> = items.iter().filter(|i| i.state == state).collect();
                columns.insert(
                    serde_json::to_value(state)?
                        .as_str()
                        .expect("enum string")
                        .into(),
                    json!(group),
                );
            }
            let ready: Vec<_> = items
                .iter()
                .filter_map(|i| match actionable(tx, i) {
                    Ok(true) => Some(Ok(i.key.clone())),
                    Ok(false) => None,
                    Err(e) => Some(Err(e)),
                })
                .collect::<Result<_>>()?;
            Ok(
                json!({"project":project,"sprint":sprint,"total":items.len(),"columns":columns,"actionable":ready}),
            )
        }
        EpicProgress { key } => {
            let i: Issue = get(tx, "issues", &key)?;
            if i.kind != IssueKind::Epic {
                return Err(invalid("expected an epic"));
            }
            let children = descendants(tx, &key)?;
            let done = children.iter().filter(|i| i.state == State::Done).count();
            let canceled = children
                .iter()
                .filter(|i| i.state == State::Canceled)
                .count();
            Ok(
                json!({"epic":i,"total":children.len(),"done":done,"canceled":canceled,"open":children.len()-done-canceled,"descendants":children}),
            )
        }
        SprintCreate {
            project,
            name,
            goal,
        } => {
            let _: Project = get(tx, "projects", &project)?;
            nonempty(&name, "name")?;
            let s = Sprint {
                id: uuid::Uuid::new_v4().to_string(),
                project,
                name,
                goal,
                state: SprintState::Planned,
            };
            put(tx, "sprints", &s.id, &s)?;
            if let Some(project) = private {
                private_event(tx, project, actor, None, "sprint_created", json!(s))?;
            } else {
                event(tx, actor, None, "sprint_created", json!(s))?;
            }
            Ok(json!(s))
        }
        SprintList { project } => {
            let _: Project = get(tx, "projects", &project)?;
            Ok(json!(
                all::<Sprint>(tx, "sprints")?
                    .into_iter()
                    .filter(|s| s.project == project)
                    .collect::<Vec<_>>()
            ))
        }
        SprintTransition { id, state } => {
            let mut s: Sprint = get(tx, "sprints", &id)?;
            if !matches!(
                (s.state, state),
                (SprintState::Planned, SprintState::Active)
                    | (SprintState::Active, SprintState::Completed)
            ) {
                return Err(conflict("sprints move planned -> active -> completed"));
            }
            if state == SprintState::Active
                && all::<Sprint>(tx, "sprints")?
                    .iter()
                    .any(|other| other.project == s.project && other.state == SprintState::Active)
            {
                return Err(conflict("project already has an active sprint"));
            }
            if state == SprintState::Completed
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM issues WHERE sprint=?1 AND state NOT IN ('done','canceled'))",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(conflict(
                    "finish work or move open issues out of sprint before completing",
                ));
            }
            s.state = state;
            put(tx, "sprints", &id, &s)?;
            if let Some(project) = private {
                private_event(tx, project, actor, None, "sprint_transitioned", json!(s))?;
            } else {
                event(tx, actor, None, "sprint_transitioned", json!(s))?;
            }
            Ok(json!(s))
        }
        Workflow {} => {
            let states = [
                State::Backlog,
                State::Ready,
                State::InProgress,
                State::Blocked,
                State::InReview,
                State::Done,
                State::Canceled,
            ];
            let transitions:Vec<_>=states.iter().map(|s|json!({"from":s,"to":states.iter().filter(|t|s.permits(**t)).collect::<Vec<_>>()})).collect();
            Ok(
                json!({"states":states,"transitions":transitions,"hierarchy":"epic -> story/task/bug/spike -> subtask","gates":{"in_review":"issue_submit with assigned worker evidence, releases claim","done":"independent issue_review approval of current submission required"},"external_outcome_verified":false}),
            )
        }
    }
}

// Events that belong to a project: its issues, plus project-level and agent events.
// Parameter ?1 is the project key, or NULL for every event.
const EVENT_SCOPE: &str = "(?1 IS NULL OR e.issue IN (SELECT id FROM issues WHERE project=?1)
    OR (e.issue IS NULL AND (e.action LIKE 'agent_%' OR json_extract(e.data,'$.project')=?1 OR (e.action='project_created' AND json_extract(e.data,'$.key')=?1))))";

// Oldest-first events after a cursor, for push streams and webhook delivery.
fn events_forward(
    tx: &Connection,
    project: Option<&str>,
    after: i64,
    limit: usize,
) -> Result<Vec<Event>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT id,issue,actor,action,data,created_at FROM events e
        WHERE e.id>?2 AND {EVENT_SCOPE} ORDER BY e.id LIMIT ?3"
    ))?;
    event_rows(&mut stmt, params![project, after, limit as i64])
}

fn read_events(tx: &Connection, sql: &str, bind: impl rusqlite::Params) -> Result<Vec<Event>> {
    let mut stmt = tx.prepare_cached(sql)?;
    event_rows(&mut stmt, bind)
}

fn event_rows(
    stmt: &mut rusqlite::Statement<'_>,
    bind: impl rusqlite::Params,
) -> Result<Vec<Event>> {
    let rows = stmt.query_map(bind, |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;
    let mut events = vec![];
    for row in rows {
        let (id, issue, actor, action, data, created_at) = row?;
        let mut payload: Value = serde_json::from_str(&data)?;
        redact_leases(&mut payload);
        events.push(Event {
            id,
            issue,
            actor,
            action,
            data: payload,
            created_at,
        });
    }
    Ok(events)
}

// Newest-first cursor pages for a monitoring feed; independent of the agents'
// forward event cursors used for synchronization.
fn observation_events(
    tx: &Connection,
    project: Option<&str>,
    key: Option<&str>,
    before: Option<i64>,
    private: Option<&str>,
) -> Result<Value> {
    let mut items = if let Some(project) = private {
        read_events(
            tx,
            "SELECT id,issue,actor,action,data,created_at FROM private_events
            WHERE project=?1 AND (?2 IS NULL OR issue=?2) AND (?3 IS NULL OR id<?3)
            ORDER BY id DESC LIMIT 101",
            params![project, key, before],
        )?
    } else {
        read_events(
            tx,
            &format!(
                "SELECT id,issue,actor,action,data,created_at FROM events e
            WHERE {EVENT_SCOPE} AND (?2 IS NULL OR e.issue=?2) AND (?3 IS NULL OR e.id<?3)
            ORDER BY id DESC LIMIT 101"
            ),
            params![project, key, before],
        )?
    };
    let next = if items.len() > 100 {
        items.truncate(100);
        items.last().map(|e| e.id)
    } else {
        None
    };
    Ok(json!({"items":items,"next_before":next}))
}
fn observation_comments(
    tx: &Connection,
    key: &str,
    before: Option<i64>,
    private: bool,
) -> Result<Value> {
    let table = if private {
        "private_comments"
    } else {
        "comments"
    };
    let mut stmt = tx.prepare(&format!("SELECT id,issue,actor,body,created_at FROM {table} WHERE issue=?1 AND (?2 IS NULL OR id<?2) ORDER BY id DESC LIMIT 101"))?;
    let rows = stmt.query_map(params![key, before], |r| {
        Ok(Comment {
            id: r.get(0)?,
            issue: r.get(1)?,
            actor: r.get(2)?,
            body: r.get(3)?,
            created_at: r.get(4)?,
        })
    })?;
    let mut items = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    let next = if items.len() > 100 {
        items.truncate(100);
        items.last().map(|c| c.id)
    } else {
        None
    };
    Ok(json!({"items":items,"next_before":next}))
}
