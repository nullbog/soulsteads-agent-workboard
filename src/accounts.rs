//! Local human accounts. Neither an account nor a session is a board actor.
use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version,
    password_hash::SaltString,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) const TTL: i64 = 8 * 60 * 60;
pub const MAX_PASSWORD: usize = 256;
const DB: &str = "accounts.sqlite3";
const APP_ID: u32 = 0x5742_4841;
const VERSION: u32 = 1;
const PENDING_VERSION: u32 = 2;
const OPERATOR_VERSION: u32 = 3;
const ENROLLMENT_TTL: i64 = 30 * 60;
const MAX_ACCOUNTS: u32 = 256;
const MAX_SESSIONS: u32 = 8;
const MEMORY: u32 = 19 * 1024;
const ITERATIONS: u32 = 2;
const LANES: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    BoardViewer,
    BoardOperator,
    ActivityReader,
    AccountAdmin,
}
impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::BoardViewer => "board_viewer",
            Self::BoardOperator => "board_operator",
            Self::ActivityReader => "activity_reader",
            Self::AccountAdmin => "account_admin",
        }
    }
    fn parse(s: &str) -> Result<Self, Error> {
        match s {
            "board_viewer" => Ok(Self::BoardViewer),
            "board_operator" => Ok(Self::BoardOperator),
            "activity_reader" => Ok(Self::ActivityReader),
            "account_admin" => Ok(Self::AccountAdmin),
            _ => Err(Error::Storage),
        }
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct Identity {
    pub username: String,
    pub role: Role,
}
#[derive(Serialize)]
pub struct Account {
    #[serde(flatten)]
    identity: Identity,
    enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("account storage is unavailable or not private")]
    Storage,
    #[error("invalid username or password")]
    Credentials,
    #[error("account administrator credentials are required")]
    Forbidden,
    #[error("account or account store already exists, or account limit reached")]
    Exists,
    #[error("owner enrollment is unavailable or the code is invalid or expired")]
    Enrollment,
    #[error("account not found")]
    Missing,
    #[error("cannot disable or demote the last active account administrator")]
    LastAdmin,
    #[error(
        "username must be 1–64 lowercase ASCII letters, digits, underscores or hyphens, beginning with a letter or digit"
    )]
    Username,
    #[error("password must be 12–256 UTF-8 bytes without control characters")]
    Password,
}
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Storage
    }
}

pub enum Change<'a> {
    Create(Role, &'a str),
    Role(Role),
    Password(&'a str),
    Enable(bool),
    Revoke,
}

/// Authority to act as a Board Operator while the account transaction is held.
pub(crate) struct AuthorizedOperator<'a> {
    identity: Identity,
    _reservation: &'a rusqlite::Transaction<'a>,
}

impl AuthorizedOperator<'_> {
    pub(crate) fn username(&self) -> &str {
        &self.identity.username
    }
}

#[derive(Clone)]
pub struct Accounts(
    PathBuf,
    #[cfg(test)] Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
);

fn validate_dir(dir: &Path) -> Result<(), Error> {
    let uid = unsafe { libc::geteuid() };
    if !dir.is_absolute() || dir == Path::new("/") {
        return Err(Error::Storage);
    }
    // Only the service UID and root may control namespace changes. Refuse
    // symlinks and writable ancestors, even when the final directory is 0700.
    let mut prefix = PathBuf::new();
    for part in dir.components() {
        if !matches!(part, Component::RootDir | Component::Normal(_)) {
            return Err(Error::Storage);
        }
        prefix.push(part);
        let md = fs::symlink_metadata(&prefix)?;
        if !md.is_dir() || (md.uid() != uid && md.uid() != 0) || md.mode() & 0o022 != 0 {
            return Err(Error::Storage);
        }
        if prefix == dir && (md.uid() != uid || md.mode() & 0o7777 != 0o700) {
            return Err(Error::Storage);
        }
    }
    Ok(())
}

fn private_file(md: &fs::Metadata) -> Result<(), Error> {
    if !md.is_file()
        || md.nlink() != 1
        || md.uid() != unsafe { libc::geteuid() }
        || md.mode() & 0o7777 != 0o600
    {
        return Err(Error::Storage);
    }
    Ok(())
}

fn now() -> Result<i64, Error> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Storage)?
        .as_secs();
    i64::try_from(seconds).map_err(|_| Error::Storage)
}
fn username_ok(value: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    value.len() <= 64
        && value.bytes().next().is_some_and(alnum)
        && value.bytes().all(|b| alnum(b) || matches!(b, b'_' | b'-'))
}
fn password_ok(value: &str) -> bool {
    (12..=MAX_PASSWORD).contains(&value.len()) && !value.chars().any(char::is_control)
}
fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut buf = [0; N];
    getrandom::fill(&mut buf).map_err(|_| Error::Storage)?;
    Ok(buf)
}
fn verifier(password: &str) -> Result<String, Error> {
    if !password_ok(password) {
        return Err(Error::Password);
    }
    let salt = SaltString::encode_b64(&random::<16>()?).map_err(|_| Error::Storage)?;
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(MEMORY, ITERATIONS, LANES, Some(32)).map_err(|_| Error::Storage)?,
    )
    .hash_password(password.as_bytes(), &salt)
    .map(|p| p.to_string())
    .map_err(|_| Error::Storage)
}
pub(crate) fn dummy_verifier() -> Result<String, Error> {
    verifier(&URL_SAFE_NO_PAD.encode(random::<32>()?))
}
fn verify(password: &str, hash: &str) -> Result<bool, Error> {
    if hash.len() > 128 {
        return Err(Error::Storage);
    }
    let parsed = PasswordHash::new(hash).map_err(|_| Error::Storage)?;
    if parsed.algorithm.as_str() != "argon2id"
        || parsed.version != Some(19)
        || parsed.params.get_decimal("m") != Some(MEMORY)
        || parsed.params.get_decimal("t") != Some(ITERATIONS)
        || parsed.params.get_decimal("p") != Some(LANES)
        || parsed.hash.is_none_or(|h| h.len() != 32)
    {
        return Err(Error::Storage);
    }
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::Password) => Ok(false),
        Err(_) => Err(Error::Storage),
    }
}
fn digest(token: &str) -> Option<[u8; 32]> {
    if token.len() != 43 {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(token).ok()?;
    if decoded.len() != 32 {
        return None;
    }
    Some(Sha256::digest(decoded).into())
}

fn enrollment_mac(code: &str) -> Result<Hmac<Sha256>, Error> {
    let bytes = URL_SAFE_NO_PAD
        .decode(code)
        .map_err(|_| Error::Enrollment)?;
    if code.len() != 43 || bytes.len() != 32 {
        return Err(Error::Enrollment);
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(&bytes).map_err(|_| Error::Enrollment)?;
    mac.update(b"workboard-human-owner-enrollment-v1");
    Ok(mac)
}

type PendingEnrollment = (Vec<u8>, i64, i64);

fn pending_enrollment(conn: &Connection) -> Result<Option<PendingEnrollment>, Error> {
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == VERSION || version == OPERATOR_VERSION {
        return Ok(None);
    }
    if version != PENDING_VERSION {
        return Err(Error::Storage);
    }
    let accounts: u32 = conn.query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))?;
    let sessions: u32 = conn.query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))?;
    let (digest, issued, expires): PendingEnrollment = conn.query_row(
        "SELECT digest,issued_at,expires_at FROM owner_enrollment WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if accounts != 0
        || sessions != 0
        || digest.len() != 32
        || expires.checked_sub(issued) != Some(ENROLLMENT_TTL)
    {
        return Err(Error::Storage);
    }
    Ok(Some((digest, issued, expires)))
}

fn create_store(
    dir: &Path,
    account: Option<(&str, &str)>,
    pending: Option<&PendingEnrollment>,
) -> Result<(), Error> {
    validate_dir(dir)?;
    if account.is_some() == pending.is_some() {
        return Err(Error::Storage);
    }
    match fs::symlink_metadata(dir.join(DB)) {
        Ok(_) => return Err(Error::Exists),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(_) => return Err(Error::Storage),
    }
    let staged = tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .tempfile_in(dir)?;
    let mut conn = connect(staged.path())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.pragma_update(None, "application_id", APP_ID)?;
    tx.pragma_update(
        None,
        "user_version",
        if pending.is_some() {
            PENDING_VERSION
        } else {
            VERSION
        },
    )?;
    tx.execute_batch("CREATE TABLE accounts (
        username TEXT PRIMARY KEY NOT NULL, verifier TEXT NOT NULL,
        role TEXT NOT NULL CHECK(role IN ('board_viewer','activity_reader','account_admin')),
        enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)), generation INTEGER NOT NULL DEFAULT 0
    ); CREATE TABLE sessions (
        digest BLOB PRIMARY KEY NOT NULL CHECK(length(digest)=32),
        username TEXT NOT NULL REFERENCES accounts(username), expires_at INTEGER NOT NULL
    ); CREATE INDEX session_account ON sessions(username, expires_at);")?;
    if let Some((username, hash)) = account {
        tx.execute(
            "INSERT INTO accounts(username,verifier,role) VALUES(?1,?2,?3)",
            params![username, hash, Role::AccountAdmin.name()],
        )?;
    } else if let Some((digest, issued, expires)) = pending {
        tx.execute_batch("CREATE TABLE owner_enrollment (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), digest BLOB NOT NULL CHECK(length(digest)=32),
            issued_at INTEGER NOT NULL, expires_at INTEGER NOT NULL
        );")?;
        tx.execute(
            "INSERT INTO owner_enrollment VALUES(1,?1,?2,?3)",
            params![digest, issued, expires],
        )?;
    }
    tx.commit()?;
    drop(conn);
    staged.as_file().sync_all()?;
    let installed = staged.persist_noclobber(dir.join(DB)).map_err(|e| {
        if e.error.kind() == io::ErrorKind::AlreadyExists {
            Error::Exists
        } else {
            Error::Storage
        }
    })?;
    private_file(&installed.metadata()?)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

impl Accounts {
    /// Existing local bootstrap remains supported, without browser enrollment.
    pub fn bootstrap(dir: &Path, username: &str, password: &str) -> Result<(), Error> {
        if !username_ok(username) {
            return Err(Error::Username);
        }
        validate_dir(dir)?;
        match fs::symlink_metadata(dir.join(DB)) {
            Ok(_) => return Err(Error::Exists),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(Error::Storage),
        }
        let hash = verifier(password)?;
        create_store(dir, Some((username, &hash)), None)
    }

    /// Host-only explicit opt-in, or renewal of an existing pending store.
    /// No account can be reset, and ordinary v1 stores are never modified.
    pub fn issue_enrollment(dir: &Path) -> Result<String, Error> {
        validate_dir(dir)?;
        let code = URL_SAFE_NO_PAD.encode(random::<32>()?);
        let issued = now()?;
        let expires = issued.checked_add(ENROLLMENT_TTL).ok_or(Error::Storage)?;
        let digest = enrollment_mac(&code)?.finalize().into_bytes().to_vec();
        let pending = (digest, issued, expires);
        match fs::symlink_metadata(dir.join(DB)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                create_store(dir, None, Some(&pending))?
            }
            Ok(_) => {
                let store = Self::open(dir)?;
                let mut conn = store.connection()?;
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if pending_enrollment(&tx)?.is_none() {
                    return Err(Error::Exists);
                }
                tx.execute("UPDATE owner_enrollment SET digest=?1,issued_at=?2,expires_at=?3 WHERE singleton=1",
                    params![pending.0, pending.1, pending.2])?;
                tx.commit()?;
            }
            Err(_) => return Err(Error::Storage),
        }
        Ok(code)
    }

    pub(crate) fn enrollment_pending(&self) -> Result<bool, Error> {
        Ok(pending_enrollment(&self.connection()?)?.is_some())
    }

    pub(crate) fn enroll(&self, code: &str, username: &str, password: &str) -> Result<(), Error> {
        if !username_ok(username) {
            return Err(Error::Username);
        }
        let mac = enrollment_mac(code)?;
        let hash = verifier(password)?;
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((digest, issued, expires)) = pending_enrollment(&tx)? else {
            return Err(Error::Enrollment);
        };
        let at = now()?;
        if at < issued || at >= expires || mac.verify_slice(&digest).is_err() {
            return Err(Error::Enrollment);
        }
        tx.execute(
            "INSERT INTO accounts(username,verifier,role) VALUES(?1,?2,?3)",
            params![username, hash, Role::AccountAdmin.name()],
        )?;
        tx.execute("DROP TABLE owner_enrollment", [])?;
        // The completed store is the same established v1 schema. The old
        // runtime cannot open a pending v2 store or accidentally enroll it.
        tx.pragma_update(None, "user_version", VERSION)?;
        tx.commit()?;
        Ok(())
    }

    pub fn open(dir: &Path) -> Result<Self, Error> {
        let result = Self(
            dir.to_path_buf(),
            #[cfg(test)]
            None,
        );
        result.connection()?;
        Ok(result)
    }
    fn connection(&self) -> Result<Connection, Error> {
        validate_dir(&self.0)?;
        for name in [
            "accounts.sqlite3-journal",
            "accounts.sqlite3-wal",
            "accounts.sqlite3-shm",
        ] {
            match fs::symlink_metadata(self.0.join(name)) {
                Ok(md) if name.ends_with("-journal") => private_file(&md)?,
                Ok(_) => return Err(Error::Storage), // We do not use WAL for this store.
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(_) => return Err(Error::Storage),
            }
        }
        let path = self.0.join(DB);
        let mut file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        private_file(&file.metadata()?)?;
        let mut header = [0_u8; 100];
        file.read_exact(&mut header)?;
        if &header[..16] != b"SQLite format 3\0"
            || header[18..20] != [1, 1]
            || (header[60..64] != VERSION.to_be_bytes()
                && header[60..64] != PENDING_VERSION.to_be_bytes()
                && header[60..64] != OPERATOR_VERSION.to_be_bytes())
            || header[68..72] != APP_ID.to_be_bytes()
        {
            return Err(Error::Storage);
        }
        let conn = connect(&path)?;
        pending_enrollment(&conn)?;
        Ok(conn)
    }

    pub(crate) fn login(
        &self,
        username: &str,
        password: &str,
        dummy: &str,
        previous: Option<&str>,
    ) -> Result<String, Error> {
        if !username_ok(username) || !password_ok(password) {
            return Err(Error::Credentials);
        }
        let mut conn = self.connection()?;
        let record: Option<(String, i64)> = conn
            .query_row(
                "SELECT verifier,generation FROM accounts WHERE username=?1 AND enabled=1",
                [username],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let verified = verify(password, record.as_ref().map_or(dummy, |(hash, _)| hash))?;
        let (_, generation) = record.filter(|_| verified).ok_or(Error::Credentials)?;
        let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
        let hash = digest(&token).ok_or(Error::Storage)?;
        // A change concurrent with Argon2 verification invalidates the credential
        // snapshot. The compare and insertion share the same write transaction.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let time = now()?;
        tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", [time])?;
        if tx.execute(
            "INSERT INTO sessions(digest,username,expires_at)
            SELECT ?1,username,?2 FROM accounts WHERE username=?3 AND enabled=1 AND generation=?4",
            params![&hash[..], time + TTL, username, generation],
        )? != 1
        {
            return Err(Error::Credentials);
        }
        if let Some(previous) = previous.and_then(digest) {
            tx.execute("DELETE FROM sessions WHERE digest=?1", [&previous[..]])?;
        }
        // Bound durable state without evicting unrelated users. Retain the
        // just-minted session even when several logins occurred in one second.
        tx.execute(
            "DELETE FROM sessions WHERE username=?1 AND digest != ?2 AND digest NOT IN (
            SELECT digest FROM sessions WHERE username=?1 AND digest != ?2
            ORDER BY expires_at DESC, rowid DESC LIMIT ?3)",
            params![username, &hash[..], MAX_SESSIONS - 1],
        )?;
        tx.commit()?;
        Ok(token)
    }

    pub(crate) fn identify(&self, token: &str) -> Result<Option<Identity>, Error> {
        identify(&self.connection()?, token)
    }

    #[cfg(test)]
    pub(crate) fn on_operator_contention(&mut self, hook: impl Fn() + Send + Sync + 'static) {
        self.1 = Some(std::sync::Arc::new(hook));
    }

    // A separate SQLite database owns account lifecycle. Hold its writer
    // reservation over the protected board operation so a completed revoke,
    // replacement login or demotion cannot slip between admission and commit.
    // This runs only on the blocking pool. No account path acquires the board.
    pub(crate) fn with_operator<T>(
        &self,
        token: &str,
        operation: impl FnOnce(&AuthorizedOperator<'_>) -> T,
    ) -> Result<T, Error> {
        let mut conn = self.connection()?;
        #[cfg(test)]
        if let Some(hook) = &self.1 {
            // Signal only after SQLite confirms the account writer is busy.
            conn.busy_timeout(Duration::ZERO)?;
            let error = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .expect_err("test account writer must hold a reservation");
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
            conn.busy_timeout(Duration::from_secs(5))?;
            hook();
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let identity = identify(&tx, token)?.ok_or(Error::Credentials)?;
        if identity.role != Role::BoardOperator {
            return Err(Error::Forbidden);
        }
        Ok(operation(&AuthorizedOperator {
            identity,
            _reservation: &tx,
        }))
    }
    pub(crate) fn logout(&self, token: &str) -> Result<bool, Error> {
        let Some(hash) = digest(token) else {
            return Ok(false);
        };
        Ok(self.connection()?.execute(
            "DELETE FROM sessions WHERE digest=?1 AND expires_at>?2",
            params![&hash[..], now()?],
        )? == 1)
    }

    pub(crate) fn roster(&self, token: &str) -> Result<Vec<Account>, Error> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        let hash = digest(token).ok_or(Error::Credentials)?;
        let role: Option<String> = tx
            .query_row(
                "SELECT a.role FROM sessions s JOIN accounts a ON a.username=s.username
            WHERE s.digest=?1 AND s.expires_at>?2 AND a.enabled=1",
                params![&hash[..], now()?],
                |r| r.get(0),
            )
            .optional()?;
        let role = role.ok_or(Error::Credentials)?;
        if role != Role::AccountAdmin.name() {
            return Err(Error::Forbidden);
        }
        roster(&tx)
    }

    pub fn list(&self, operator: &str, password: &str) -> Result<Vec<Account>, Error> {
        let mut conn = self.connection()?;
        let tx = conn.transaction()?;
        check_admin(&tx, operator, password)?;
        roster(&tx)
    }

    pub fn change(
        &self,
        operator: &str,
        admin_password: &str,
        username: &str,
        change: Change<'_>,
    ) -> Result<(), Error> {
        if !username_ok(username) {
            return Err(Error::Username);
        }
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_admin(&tx, operator, admin_password)?;
        if matches!(
            change,
            Change::Create(Role::BoardOperator, _) | Change::Role(Role::BoardOperator)
        ) {
            enable_board_operator(&tx)?;
        }
        if let Change::Create(role, password) = change {
            let count: u32 = tx.query_row("SELECT count(*) FROM accounts", [], |row| row.get(0))?;
            if count >= MAX_ACCOUNTS {
                return Err(Error::Exists);
            }
            let hash = verifier(password)?;
            if tx.execute("INSERT INTO accounts(username,verifier,role) VALUES(?1,?2,?3) ON CONFLICT(username) DO NOTHING", params![username, hash, role.name()])? != 1 {
                return Err(Error::Exists);
            }
        } else {
            let updated = match change {
                Change::Create(..) => unreachable!(),
                Change::Role(role) => tx.execute(
                    "UPDATE accounts SET role=?2 WHERE username=?1",
                    params![username, role.name()],
                )?,
                Change::Password(password) => tx.execute(
                    "UPDATE accounts SET verifier=?2 WHERE username=?1",
                    params![username, verifier(password)?],
                )?,
                Change::Enable(enabled) => tx.execute(
                    "UPDATE accounts SET enabled=?2 WHERE username=?1",
                    params![username, enabled],
                )?,
                Change::Revoke => tx.execute(
                    "UPDATE accounts SET generation=generation WHERE username=?1",
                    [username],
                )?,
            };
            if updated != 1 {
                return Err(Error::Missing);
            }
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE role='account_admin' AND enabled=1)",
                [],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::LastAdmin);
            }
            tx.execute(
                "UPDATE accounts SET generation=generation+1 WHERE username=?1",
                [username],
            )?;
            tx.execute("DELETE FROM sessions WHERE username=?1", [username])?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Fence older account runtimes on the first explicit grant. Ordinary stores,
// pending enrollment, and existing roles/sessions stay unchanged otherwise.
fn enable_board_operator(tx: &rusqlite::Transaction<'_>) -> Result<(), Error> {
    match tx.pragma_query_value(None, "user_version", |row| row.get(0))? {
        OPERATOR_VERSION => return Ok(()),
        VERSION => (),
        _ => return Err(Error::Storage),
    }
    tx.execute_batch("ALTER TABLE accounts RENAME TO old_accounts;
        ALTER TABLE sessions RENAME TO old_sessions;
        DROP INDEX session_account;
        CREATE TABLE accounts (
            username TEXT PRIMARY KEY NOT NULL, verifier TEXT NOT NULL,
            role TEXT NOT NULL CHECK(role IN ('board_viewer','activity_reader','account_admin','board_operator')),
            enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)), generation INTEGER NOT NULL DEFAULT 0
        ); CREATE TABLE sessions (
            digest BLOB PRIMARY KEY NOT NULL CHECK(length(digest)=32),
            username TEXT NOT NULL REFERENCES accounts(username), expires_at INTEGER NOT NULL
        ); CREATE INDEX session_account ON sessions(username, expires_at);
        INSERT INTO accounts SELECT username, verifier, role, enabled, generation FROM old_accounts;
        INSERT INTO sessions SELECT digest, username, expires_at FROM old_sessions;
        DROP TABLE old_sessions;
        DROP TABLE old_accounts;")?;
    tx.pragma_update(None, "user_version", OPERATOR_VERSION)?;
    Ok(())
}

fn identify(conn: &Connection, token: &str) -> Result<Option<Identity>, Error> {
    let Some(hash) = digest(token) else {
        return Ok(None);
    };
    conn.query_row(
        "SELECT a.username,a.role FROM sessions s JOIN accounts a ON a.username=s.username
            WHERE s.digest=?1 AND s.expires_at>?2 AND a.enabled=1",
        params![&hash[..], now()?],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .optional()?
    .map(|(username, role)| {
        Ok(Identity {
            username,
            role: Role::parse(&role)?,
        })
    })
    .transpose()
}

fn connect(path: &Path) -> Result<Connection, Error> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    Ok(conn)
}
fn roster(conn: &Connection) -> Result<Vec<Account>, Error> {
    let mut stmt =
        conn.prepare("SELECT username,role,enabled FROM accounts ORDER BY username LIMIT ?1")?;
    stmt.query_map([MAX_ACCOUNTS], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
    })?
    .map(|row| {
        let (username, role, enabled) = row?;
        Ok(Account {
            identity: Identity {
                username,
                role: Role::parse(&role)?,
            },
            enabled,
        })
    })
    .collect()
}
fn check_admin(conn: &Connection, username: &str, password: &str) -> Result<(), Error> {
    if !username_ok(username) || !password_ok(password) {
        return Err(Error::Forbidden);
    }
    let hash: Option<String> = conn.query_row("SELECT verifier FROM accounts WHERE username=?1 AND enabled=1 AND role='account_admin'", [username], |r| r.get(0)).optional()?;
    match hash {
        Some(hash) if verify(password, &hash)? => Ok(()),
        _ => Err(Error::Forbidden),
    }
}

#[cfg(test)]
mod enrollment_tests {
    use super::*;

    fn private_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap()
    }

    #[test]
    fn explicit_pending_store_reissue_and_completion_preserve_existing_roles() {
        let home = private_dir();
        let dir = home.path();
        assert!(Accounts::open(dir).is_err());
        let first = Accounts::issue_enrollment(dir).unwrap();
        let pending = Accounts::open(dir).unwrap();
        assert!(pending.enrollment_pending().unwrap());
        assert!(matches!(
            Accounts::bootstrap(dir, "operator", "long-test-password"),
            Err(Error::Exists)
        ));
        let replacement = Accounts::issue_enrollment(dir).unwrap();
        assert_ne!(first, replacement);
        assert!(matches!(
            pending.enroll(&first, "operator", "long-test-password"),
            Err(Error::Enrollment)
        ));
        assert!(pending.enrollment_pending().unwrap());
        pending
            .enroll(&replacement, "operator", "long-test-password")
            .unwrap();
        let reopened = Accounts::open(dir).unwrap();
        assert!(!reopened.enrollment_pending().unwrap());
        assert!(matches!(
            Accounts::issue_enrollment(dir),
            Err(Error::Exists)
        ));
        assert!(matches!(
            reopened.enroll(&replacement, "another", "another-test-password"),
            Err(Error::Enrollment)
        ));
        let roster = reopened.list("operator", "long-test-password").unwrap();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].identity.role.name(), "account_admin");
        let legacy = private_dir();
        Accounts::bootstrap(legacy.path(), "existing", "long-test-password").unwrap();
        assert!(matches!(
            Accounts::issue_enrollment(legacy.path()),
            Err(Error::Exists)
        ));
        assert!(
            !Accounts::open(legacy.path())
                .unwrap()
                .enrollment_pending()
                .unwrap()
        );
    }
    #[test]
    fn concurrent_redemption_creates_only_one_owner() {
        let home = private_dir();
        let code = Accounts::issue_enrollment(home.path()).unwrap();
        let store = Accounts::open(home.path()).unwrap();
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| store.enroll(&code, "first", "long-test-password"));
            let second = scope.spawn(|| store.enroll(&code, "second", "long-test-password"));
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(!store.enrollment_pending().unwrap());
        let conn = store.connection().unwrap();
        let count: u32 = conn
            .query_row(
                "SELECT count(*) FROM accounts WHERE role='account_admin'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn expired_pending_store_can_only_be_renewed_locally() {
        let home = private_dir();
        let code = Accounts::issue_enrollment(home.path()).unwrap();
        let store = Accounts::open(home.path()).unwrap();
        let conn = store.connection().unwrap();
        let expired = now().unwrap() - 1;
        conn.execute(
            "UPDATE owner_enrollment SET issued_at=?1,expires_at=?2",
            params![expired - ENROLLMENT_TTL, expired],
        )
        .unwrap();
        assert!(matches!(
            store.enroll(&code, "operator", "long-test-password"),
            Err(Error::Enrollment)
        ));
        assert!(store.enrollment_pending().unwrap());
        let renewed = Accounts::issue_enrollment(home.path()).unwrap();
        store
            .enroll(&renewed, "operator", "long-test-password")
            .unwrap();
        assert!(!store.enrollment_pending().unwrap());
    }
}
