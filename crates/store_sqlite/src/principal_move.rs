//! Moving principals to other ids, with everything that belongs to them.
use crate::BEGIN_IMMEDIATE;
use sqlx::{AssertSqlSafe, SqliteConnection, SqlitePool, migrate::MigrateError};
use std::collections::{BTreeMap, HashMap};

/// Every column with the id of a principal besides `principals.id`, and what its rows are for
/// people (`None`: nothing they know). The tests fail if a column is missing here.
///
/// `principal_aliases.alias` is not one of them: it holds the ids that principals had before.
const PRINCIPAL_COLUMNS: &[(&str, &str, Option<&str>)] = &[
    ("app_tokens", "principal", Some("app tokens")),
    ("memberships", "principal", Some("groups it is a member of")),
    ("memberships", "member_of", Some("members")),
    ("calendars", "principal", Some("calendars")),
    ("calendarobjects", "principal", Some("events and tasks")),
    ("calendarobjectchangelog", "principal", None),
    ("addressbooks", "principal", Some("addressbooks")),
    ("addressobjects", "principal", Some("contacts")),
    ("addressobjectchangelog", "principal", None),
    ("birthday_calendars", "principal", None),
    ("calendar_shares", "owner", Some("shares given")),
    ("calendar_shares", "sharee", Some("shares received")),
    ("calendar_shares", "created_by", None),
    ("addressbook_shares", "owner", Some("shares given")),
    ("addressbook_shares", "sharee", Some("shares received")),
    ("addressbook_shares", "created_by", None),
    ("calendar_visibility", "principal", None),
    ("calendar_object_sharees", "owner", None),
    ("calendar_object_sharees", "sharee", None),
    ("calendar_object_authors", "owner", None),
    (
        "calendar_object_authors",
        "author",
        Some("events and tasks created for others"),
    ),
    ("addressbook_object_sharees", "owner", None),
    ("addressbook_object_sharees", "sharee", None),
    ("principal_emails", "principal", None),
    ("principal_aliases", "principal", Some("earlier ids")),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrincipalMove {
    pub from: String,
    pub to: String,
}

/// What a principal has, with the number of each. Nothing that is not there
pub type Content = BTreeMap<&'static str, u64>;

#[must_use]
pub fn describe(content: &Content) -> String {
    let parts: Vec<_> = content
        .iter()
        .map(|(what, count)| format!("{what}: {count}"))
        .collect();
    parts.join(", ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    /// Somebody moved it before, so there was nothing to do
    MovedBefore,
    Moved {
        /// There was an empty principal with the new id. It is gone
        replaced: bool,
        content: Content,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    /// All reasons, not only the first
    #[error("{}", .0.join("\n"))]
    Refused(Vec<String>),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Migration(#[from] MigrateError),
}

/// Moves principals to other ids: all of them or, after an error, none.
///
/// Everything that belongs to them goes along and stays as it is, down to the sync tokens. The old
/// id stays as an alias, see `AuthenticationProvider::get_principal_of_alias`. A move that was
/// done before is no error. The new id must be free, or belong to a principal that is empty: that
/// one is replaced.
///
/// Brings the database up to date in the same transaction. With `dry_run` everything is done as
/// well, and undone at the end.
pub async fn move_principals(
    db: &SqlitePool,
    moves: &[PrincipalMove],
    dry_run: bool,
) -> Result<Vec<MoveOutcome>, MoveError> {
    let mut tx = db.begin_with(BEGIN_IMMEDIATE).await?;
    sqlx::migrate!("./migrations").run(&mut *tx).await?;

    let mut problems = duplicates(moves);
    let mut plans = vec![];
    for PrincipalMove { from, to } in moves {
        match plan(&mut tx, from, to).await? {
            Ok(plan) => plans.push(plan),
            Err(problem) => problems.push(problem),
        }
    }
    if !problems.is_empty() {
        return Err(MoveError::Refused(problems));
    }

    // Until all tables have the new ids
    sqlx::query("PRAGMA defer_foreign_keys = ON")
        .execute(&mut *tx)
        .await?;
    let mut outcomes = vec![];
    for (PrincipalMove { from, to }, plan) in moves.iter().zip(plans) {
        outcomes.push(match plan {
            Plan::MovedBefore => MoveOutcome::MovedBefore,
            Plan::Move { replace } => MoveOutcome::Moved {
                replaced: replace,
                content: move_principal(&mut tx, from, to).await?,
            },
        });
    }
    if dry_run {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
    }
    Ok(outcomes)
}

enum Plan {
    MovedBefore,
    Move { replace: bool },
}

/// Moves in one list do not build on each other, so that their order makes no difference
fn duplicates(moves: &[PrincipalMove]) -> Vec<String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for PrincipalMove { from, to } in moves {
        *seen.entry(from).or_default() += 1;
        *seen.entry(to).or_default() += 1;
    }
    let mut problems: Vec<_> = seen
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(id, _)| format!("{id:?} is in the list more than once"))
        .collect();
    problems.sort();
    problems
}

fn check_new_id(id: &str) -> Result<(), String> {
    let problem = if id.trim().is_empty() {
        "is empty"
    } else if id != id.trim() {
        "has spaces around it"
    } else if id.len() > 255 {
        "is longer than 255 bytes"
    } else if matches!(id, "." | "..") || id.contains([':', '$', '/']) {
        "is '.' or '..', or contains ':', '$' or '/'"
    } else if id
        .chars()
        .any(|char| char.is_control() || matches!(char, '\u{fffe}' | '\u{ffff}'))
    {
        "contains control characters"
    } else {
        return Ok(());
    };
    Err(format!("the new id {id:?} {problem}"))
}

/// What to do, or why it is refused
async fn plan(
    conn: &mut SqliteConnection,
    from: &str,
    to: &str,
) -> Result<Result<Plan, String>, sqlx::Error> {
    if let Err(problem) = check_new_id(to) {
        return Ok(Err(format!("{from:?}: {problem}")));
    }
    let moved_to = principal_of_alias(conn, from).await?;
    if let Some(moved_to) = moved_to {
        return Ok(if moved_to == to {
            Ok(Plan::MovedBefore)
        } else {
            Err(format!("{from:?} has been moved to {moved_to:?} before"))
        });
    }
    if !exists(conn, from).await? {
        return Ok(Err(format!("{from:?} does not exist")));
    }
    // Back to an id it had before is fine
    if let Some(other) = principal_of_alias(conn, to).await?
        && other != from
    {
        return Ok(Err(format!(
            "{from:?}: the new id {to:?} is an earlier one of {other:?}"
        )));
    }
    if !exists(conn, to).await? {
        return Ok(Ok(Plan::Move { replace: false }));
    }
    let mut content = Content::new();
    // Whoever knows it must not get into the account that is moved here
    if has_password(conn, to).await? {
        content.insert("passwords", 1);
    }
    for (table, column, what) in PRINCIPAL_COLUMNS {
        // The identity provider assigns both at a login. `move_principal` keeps them
        if matches!(
            (*table, *column),
            ("principal_emails" | "memberships", "principal")
        ) {
            continue;
        }
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            r#"SELECT COUNT(*) FROM "{table}" WHERE "{column}" = ?"#
        )))
        .bind(to)
        .fetch_one(&mut *conn)
        .await?;
        if count > 0 {
            *content.entry(what.unwrap_or("other things")).or_default() += count.cast_unsigned();
        }
    }
    Ok(if content.is_empty() {
        Ok(Plan::Move { replace: true })
    } else {
        Err(format!(
            "{from:?}: the new id {to:?} exists and is not empty ({})",
            describe(&content)
        ))
    })
}

async fn exists(conn: &mut SqliteConnection, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT 1 FROM principals WHERE id = ?) AS "exists!: bool""#,
        id
    )
    .fetch_one(conn)
    .await
}

async fn has_password(conn: &mut SqliteConnection, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT 1 FROM principals WHERE id = ? AND password_hash IS NOT NULL)
            AS "has!: bool""#,
        id
    )
    .fetch_one(conn)
    .await
}

async fn principal_of_alias(
    conn: &mut SqliteConnection,
    alias: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT principal FROM principal_aliases WHERE alias = ?"#,
        alias
    )
    .fetch_optional(conn)
    .await
}

async fn move_principal(
    conn: &mut SqliteConnection,
    from: &str,
    to: &str,
) -> Result<Content, sqlx::Error> {
    // An empty principal: only what its own logins and administrators have set counts
    let replaced = sqlx::query!(
        r#"SELECT displayname, disabled, email AS "email?: String"
            FROM principals LEFT JOIN principal_emails ON principal = id WHERE id = ?"#,
        to
    )
    .fetch_optional(&mut *conn)
    .await?;
    sqlx::query!(
        r#"INSERT OR IGNORE INTO memberships (principal, member_of)
            SELECT ?1, member_of FROM memberships WHERE principal = ?2 AND member_of <> ?1"#,
        from,
        to
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(r#"DELETE FROM principals WHERE id = ?"#, to)
        .execute(&mut *conn)
        .await?;
    sqlx::query!(r#"DELETE FROM principal_aliases WHERE alias = ?"#, to)
        .execute(&mut *conn)
        .await?;

    let (displayname, disabled, email) =
        replaced.map_or_default(|row| (row.displayname, row.disabled, row.email));
    // Without a name others have seen the id, so that they go on seeing the old one
    sqlx::query!(
        r#"UPDATE principals SET
            id = ?1,
            displayname = COALESCE(displayname, ?2, id),
            disabled = disabled OR ?3
            WHERE id = ?4"#,
        to,
        displayname,
        disabled,
        from
    )
    .execute(&mut *conn)
    .await?;

    let mut content = Content::new();
    for (table, column, what) in PRINCIPAL_COLUMNS {
        let count = sqlx::query(AssertSqlSafe(format!(
            r#"UPDATE "{table}" SET "{column}" = ? WHERE "{column}" = ?"#
        )))
        .bind(to)
        .bind(from)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if count > 0
            && let Some(what) = what
        {
            *content.entry(*what).or_default() += count;
        }
    }

    if let Some(email) = email {
        sqlx::query!(
            r#"INSERT INTO principal_emails (principal, email) VALUES (?, ?)
                ON CONFLICT (principal) DO UPDATE SET email = excluded.email"#,
            to,
            email
        )
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query!(
        r#"INSERT INTO principal_aliases (alias, principal) VALUES (?, ?)"#,
        from,
        to
    )
    .execute(&mut *conn)
    .await?;
    Ok(content)
}

#[cfg(test)]
mod tests;
