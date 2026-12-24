//! Database schema and migrations.
//!
//! Issues stay JSON documents, which remain the single source of truth. Everything
//! used to find them quickly is *derived*:
//!
//! * **Generated columns** expose document fields to SQL so they can be indexed.
//!   They are computed by SQLite from `doc`, so they cannot drift out of sync and
//!   need no backfill or maintenance code.
//! * **Triggers** keep the full-text index and the label table current, so that no
//!   code path can forget to update them. Saving an issue whose text and labels did
//!   not change (a heartbeat, a state transition) does not touch either.
use crate::store::Error;
use rusqlite::{Connection, TransactionBehavior};

pub const VERSION: i64 = 6;
pub const ARTIFACT_VERSION: i64 = 7;
pub const PRIVATE_PROJECT_VERSION: i64 = 8;

pub(crate) fn enable_private_projects(conn: &Connection) -> Result<(), Error> {
    if conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
        < PRIVATE_PROJECT_VERSION
    {
        enable_submission_artifacts(conn)?;
        conn.execute_batch("DROP TRIGGER issues_fts_insert; DROP TRIGGER issues_fts_update;")?;
        conn.execute_batch(&triggers(true))?;
        conn.pragma_update(None, "user_version", PRIVATE_PROJECT_VERSION)?;
    }
    Ok(())
}

/// Expand comment authors on the first named human comment. The columns and
/// cursor ordering stay wire- and storage-compatible with earlier board readers;
/// the account store, not the board version, fences older authentication code.
/// Keep this independent of the private-project activation fence.
pub(crate) fn enable_human_comments(conn: &Connection) -> Result<(), Error> {
    if exists(conn, "trigger", "human_or_agent_comment")? {
        return Ok(());
    }
    let private = conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?
        >= PRIVATE_PROJECT_VERSION;
    conn.execute_batch("DROP TRIGGER issues_fts_insert;
        DROP TRIGGER issues_fts_update;
        DROP TRIGGER comments_fts_insert;
        CREATE TABLE new_comments (
            id INTEGER PRIMARY KEY AUTOINCREMENT, issue TEXT NOT NULL REFERENCES issues(id),
            actor TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL
        );
        INSERT INTO new_comments SELECT id,issue,actor,body,created_at FROM comments;
        DELETE FROM sqlite_sequence WHERE name='new_comments';
        INSERT INTO sqlite_sequence(name,seq) SELECT 'new_comments',seq FROM sqlite_sequence WHERE name='comments';
        DROP TABLE comments;
        ALTER TABLE new_comments RENAME TO comments;
        CREATE INDEX comments_issue ON comments(issue,id);
        CREATE TABLE new_private_comments (
            issue TEXT NOT NULL REFERENCES issues(id), id INTEGER NOT NULL, actor TEXT NOT NULL,
            body TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY(issue,id)
        ) WITHOUT ROWID;
        INSERT INTO new_private_comments SELECT issue,id,actor,body,created_at FROM private_comments;
        DROP TABLE private_comments;
        ALTER TABLE new_private_comments RENAME TO private_comments;
        CREATE TRIGGER human_or_agent_comment BEFORE INSERT ON comments
        WHEN new.actor NOT GLOB 'human:?*' AND NOT EXISTS(SELECT 1 FROM agents WHERE id=new.actor)
        BEGIN SELECT RAISE(ABORT, 'unknown comment actor'); END;
        CREATE TRIGGER human_or_agent_private_comment BEFORE INSERT ON private_comments
        WHEN new.actor NOT GLOB 'human:?*' AND NOT EXISTS(SELECT 1 FROM agents WHERE id=new.actor)
        BEGIN SELECT RAISE(ABORT, 'unknown comment actor'); END;")?;
    conn.execute_batch(&triggers(private))?;
    Ok(())
}

/// Activate the artifact document format in the same transaction as its first
/// write. Earlier binaries can still open boards without artifact submissions.
pub(crate) fn enable_submission_artifacts(conn: &Connection) -> Result<(), Error> {
    if conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? < ARTIFACT_VERSION {
        conn.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS preserve_submission_artifact
             BEFORE UPDATE OF doc ON issues
             WHEN json_type(OLD.doc,'$.submission.artifact') = 'object'
              AND json_extract(NEW.doc,'$.submission.id') = json_extract(OLD.doc,'$.submission.id')
              AND json_extract(NEW.doc,'$.submission.artifact') IS NOT json_extract(OLD.doc,'$.submission.artifact')
             BEGIN
                 SELECT RAISE(ABORT, 'artifact identity cannot change on an existing submission');
             END;",
        )?;
        conn.pragma_update(None, "user_version", ARTIFACT_VERSION)?;
    }
    Ok(())
}

/// Document fields exposed as virtual generated columns of `issues`.
const ISSUE_COLUMNS: &[(&str, &str)] = &[
    (
        "project",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.project')) VIRTUAL",
    ),
    (
        "kind",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.kind')) VIRTUAL",
    ),
    (
        "state",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.state')) VIRTUAL",
    ),
    (
        "priority",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.priority')) VIRTUAL",
    ),
    (
        "assignee",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.assignee')) VIRTUAL",
    ),
    (
        "parent",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.parent')) VIRTUAL",
    ),
    (
        "sprint",
        "TEXT GENERATED ALWAYS AS (json_extract(doc,'$.sprint')) VIRTUAL",
    ),
    // Sort keys. Together they reproduce the board order: priority, age, then the
    // number in the issue key (the digits after its last '-').
    (
        "prio_rank",
        "INTEGER GENERATED ALWAYS AS (CASE json_extract(doc,'$.priority') WHEN 'critical' THEN 0 WHEN 'high' THEN 1 WHEN 'medium' THEN 2 ELSE 3 END) VIRTUAL",
    ),
    (
        "created",
        "INTEGER GENERATED ALWAYS AS (json_extract(doc,'$.created_at')) VIRTUAL",
    ),
    (
        "seq",
        "INTEGER GENERATED ALWAYS AS (CAST(substr(id,length(rtrim(id,'0123456789'))+1) AS INTEGER)) VIRTUAL",
    ),
    (
        "lease_expires",
        "INTEGER GENERATED ALWAYS AS (json_extract(doc,'$.lease.expires_at')) VIRTUAL",
    ),
];

const BASE: &str = "
CREATE TABLE IF NOT EXISTS agents(id TEXT PRIMARY KEY, doc TEXT NOT NULL CHECK(json_valid(doc)));
CREATE TABLE IF NOT EXISTS projects(id TEXT PRIMARY KEY, doc TEXT NOT NULL CHECK(json_valid(doc)));
CREATE TABLE IF NOT EXISTS issues(id TEXT PRIMARY KEY, doc TEXT NOT NULL CHECK(json_valid(doc)));
CREATE TABLE IF NOT EXISTS sprints(id TEXT PRIMARY KEY, doc TEXT NOT NULL CHECK(json_valid(doc)));
CREATE TABLE IF NOT EXISTS counters(project TEXT PRIMARY KEY REFERENCES projects(id), value INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS links(source TEXT REFERENCES issues(id),target TEXT REFERENCES issues(id),kind TEXT NOT NULL,PRIMARY KEY(source,target,kind),CHECK(source<>target));
CREATE TABLE IF NOT EXISTS comments(id INTEGER PRIMARY KEY AUTOINCREMENT,issue TEXT NOT NULL REFERENCES issues(id),actor TEXT NOT NULL REFERENCES agents(id),body TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY AUTOINCREMENT,issue TEXT,actor TEXT NOT NULL,action TEXT NOT NULL,data TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS comments_issue ON comments(issue,id);
CREATE INDEX IF NOT EXISTS events_issue ON events(issue,id);
CREATE TABLE IF NOT EXISTS api_keys(id TEXT PRIMARY KEY,agent TEXT NOT NULL REFERENCES agents(id),label TEXT NOT NULL,key_hash TEXT NOT NULL UNIQUE,created_at INTEGER NOT NULL,revoked_at INTEGER);
CREATE TABLE IF NOT EXISTS idempotency(actor TEXT NOT NULL,key TEXT NOT NULL,request_hash TEXT NOT NULL,response TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(actor,key));
CREATE INDEX IF NOT EXISTS idempotency_created ON idempotency(created_at);
CREATE TABLE IF NOT EXISTS webhooks(id TEXT PRIMARY KEY,doc TEXT NOT NULL CHECK(json_valid(doc)),secret TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS saved_filters(name TEXT PRIMARY KEY,owner TEXT NOT NULL REFERENCES agents(id),query TEXT NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS private_projects(project TEXT PRIMARY KEY REFERENCES projects(id),owner TEXT NOT NULL REFERENCES agents(id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS project_members(project TEXT NOT NULL REFERENCES private_projects(project),agent TEXT NOT NULL REFERENCES agents(id),PRIMARY KEY(project,agent)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS private_events(project TEXT NOT NULL REFERENCES private_projects(project),id INTEGER NOT NULL,issue TEXT REFERENCES issues(id),actor TEXT NOT NULL,action TEXT NOT NULL,data TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(project,id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS private_events_issue ON private_events(project,issue,id);
CREATE TABLE IF NOT EXISTS private_idempotency(project TEXT NOT NULL REFERENCES private_projects(project),actor TEXT NOT NULL,key TEXT NOT NULL,request_hash TEXT NOT NULL,response TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(project,actor,key)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS private_idempotency_created ON private_idempotency(project,created_at);
CREATE TABLE IF NOT EXISTS private_comments(issue TEXT NOT NULL REFERENCES issues(id),id INTEGER NOT NULL,actor TEXT NOT NULL REFERENCES agents(id),body TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(issue,id)) WITHOUT ROWID;
";

const INDEXES: &str = "
DROP INDEX IF EXISTS issues_project;
CREATE INDEX IF NOT EXISTS issues_board ON issues(project,state,prio_rank,created,seq);
CREATE INDEX IF NOT EXISTS issues_assignee ON issues(assignee,state) WHERE assignee IS NOT NULL;
CREATE INDEX IF NOT EXISTS issues_parent ON issues(parent) WHERE parent IS NOT NULL;
CREATE INDEX IF NOT EXISTS issues_sprint ON issues(sprint,state) WHERE sprint IS NOT NULL;
CREATE INDEX IF NOT EXISTS issues_lease ON issues(project,lease_expires) WHERE lease_expires IS NOT NULL;
CREATE INDEX IF NOT EXISTS links_target ON links(target,kind);
CREATE INDEX IF NOT EXISTS issue_labels_issue ON issue_labels(issue);
";

/// The values of one FTS row, built from `src`: a row alias or `new`.
/// An internal U+001F token separates entries without combining their phrases.
/// The query parser rejects that control code; raw text cannot supply separators.
fn fts_values(src: &str) -> String {
    format!(
        "{src}.rowid, {src}.id,
         replace(json_extract({src}.doc,'$.title'),char(31),' '),
         replace(json_extract({src}.doc,'$.description'),char(31),' '),
         (SELECT COALESCE(group_concat(replace(value,char(31),' '),' ' || char(31) || ' '),'')
            FROM json_each({src}.doc,'$.labels')),
         (SELECT COALESCE(group_concat(replace(value,char(31),' '),char(10) || char(31) || char(10)),'')
            FROM json_each({src}.doc,'$.acceptance_criteria')),
         (SELECT COALESCE(group_concat(replace(body,char(31),' '),char(10) || char(31) || char(10) ORDER BY id),'')
            FROM comments WHERE issue={src}.id)"
    )
}
const FTS_COLUMNS: &str = "rowid,key,title,description,labels,criteria,comments";
const TEXT_CHANGED: &str = "json_extract(old.doc,'$.title') IS NOT json_extract(new.doc,'$.title')
    OR json_extract(old.doc,'$.description') IS NOT json_extract(new.doc,'$.description')
    OR json_extract(old.doc,'$.labels') IS NOT json_extract(new.doc,'$.labels')
    OR json_extract(old.doc,'$.acceptance_criteria') IS NOT json_extract(new.doc,'$.acceptance_criteria')";

fn triggers(private_projects: bool) -> String {
    let index_new = if private_projects {
        "NOT EXISTS (SELECT 1 FROM private_projects WHERE project=new.project)"
    } else {
        "1"
    };
    let new = fts_values("new");
    let joined = fts_values("i");
    format!(
        "
CREATE TRIGGER IF NOT EXISTS issues_fts_insert AFTER INSERT ON issues BEGIN
  INSERT INTO issue_fts({FTS_COLUMNS}) SELECT {new} WHERE {index_new};
  INSERT OR IGNORE INTO issue_labels(issue,label) SELECT new.id, value FROM json_each(new.doc,'$.labels');
END;
CREATE TRIGGER IF NOT EXISTS issues_fts_update AFTER UPDATE OF doc ON issues WHEN ({TEXT_CHANGED}) AND {index_new} BEGIN
  DELETE FROM issue_fts WHERE rowid=old.rowid;
  INSERT INTO issue_fts({FTS_COLUMNS}) SELECT {new};
END;
CREATE TRIGGER IF NOT EXISTS issues_labels_update AFTER UPDATE OF doc ON issues
  WHEN json_extract(old.doc,'$.labels') IS NOT json_extract(new.doc,'$.labels') BEGIN
  DELETE FROM issue_labels WHERE issue=old.id;
  INSERT OR IGNORE INTO issue_labels(issue,label) SELECT new.id, value FROM json_each(new.doc,'$.labels');
END;
CREATE TRIGGER IF NOT EXISTS issues_fts_delete AFTER DELETE ON issues BEGIN
  DELETE FROM issue_fts WHERE rowid=old.rowid;
  DELETE FROM issue_labels WHERE issue=old.id;
END;
CREATE TRIGGER IF NOT EXISTS comments_fts_insert AFTER INSERT ON comments BEGIN
  DELETE FROM issue_fts WHERE rowid=(SELECT rowid FROM issues WHERE id=new.issue);
  INSERT INTO issue_fts({FTS_COLUMNS}) SELECT {joined} FROM issues i WHERE i.id=new.issue;
END;
"
    )
}

fn exists(conn: &Connection, kind: &str, name: &str) -> Result<bool, Error> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type=?1 AND name=?2",
            [kind, name],
            |_| Ok(()),
        )
        .is_ok())
}
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, Error> {
    // Generated columns are hidden from table_info but listed by table_xinfo.
    let mut stmt = conn.prepare(&format!("PRAGMA table_xinfo({table})"))?;
    let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Brings an older database (or an empty file) up to the base [`VERSION`], atomically.
/// Artifact use upgrades it to [`ARTIFACT_VERSION`].
///
/// Every step is idempotent and the version is re-read after taking the write lock,
/// because several processes may open a database that needs migrating at once: the
/// loser must find the work already done, not fail on it.
pub fn migrate(conn: &mut Connection) -> Result<(), Error> {
    let newer = || Error::Invalid("database schema is newer than this binary".into());
    let mut version = conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    if version > PRIVATE_PROJECT_VERSION {
        return Err(newer());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    version = tx.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    if version > PRIVATE_PROJECT_VERSION {
        return Err(newer());
    }
    tx.execute_batch(BASE)?;
    for (name, definition) in ISSUE_COLUMNS {
        if !has_column(&tx, "issues", name)? {
            tx.execute_batch(&format!(
                "ALTER TABLE issues ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    let fresh_labels = !exists(&tx, "table", "issue_labels")?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS issue_labels(
            issue TEXT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
            label TEXT NOT NULL,
            PRIMARY KEY(label,issue)) WITHOUT ROWID;",
    )?;
    if version < 6 {
        // Rebuild only derived search state, never the stored board documents.
        // Drop the old triggers before recreating the index so all future
        // inserts and updates use the same entry boundaries as the backfill.
        tx.execute_batch(
            "DROP TRIGGER IF EXISTS issues_fts_insert;
             DROP TRIGGER IF EXISTS issues_fts_update;
             DROP TRIGGER IF EXISTS issues_fts_delete;
             DROP TRIGGER IF EXISTS comments_fts_insert;
             DROP TABLE IF EXISTS issue_fts;",
        )?;
    }
    let fresh_fts = !exists(&tx, "table", "issue_fts")?;
    // Porter stemming lets "claiming" find "claim"; prefix indexes keep `claim*` fast.
    tx.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS issue_fts USING fts5(
            key,title,description,labels,criteria,comments,
            tokenize='porter unicode61 tokenchars ''\u{1f}''',prefix='2 3');",
    )?;
    tx.execute_batch(INDEXES)?;
    // Backfill before the triggers exist, so no row is indexed twice.
    if fresh_labels {
        tx.execute_batch(
            "INSERT OR IGNORE INTO issue_labels(issue,label)
               SELECT i.id, j.value FROM issues i, json_each(i.doc,'$.labels') j;",
        )?;
    }
    if fresh_fts {
        let row = fts_values("i");
        tx.execute_batch(&format!(
            "INSERT INTO issue_fts({FTS_COLUMNS}) SELECT {row} FROM issues i
             WHERE NOT EXISTS (SELECT 1 FROM private_projects WHERE project=i.project);"
        ))?;
    }
    tx.execute_batch(&triggers(version >= PRIVATE_PROJECT_VERSION))?;
    if version < 5 {
        // Historical events are issue documents, and cached claim responses wrap
        // the issue in `claimed`. Preserve the audit and retry records themselves.
        tx.execute_batch(
            "UPDATE events SET data=json_remove(data,'$.lease.token')
               WHERE json_type(data,'$.lease.token') IS NOT NULL;
             UPDATE idempotency SET response=json_remove(response,'$.lease.token','$.claimed.lease.token')
               WHERE json_type(response,'$.lease.token') IS NOT NULL
                  OR json_type(response,'$.claimed.lease.token') IS NOT NULL;",
        )?;
    }
    tx.pragma_update(None, "user_version", version.max(VERSION))?;
    tx.commit()?;
    Ok(())
}
