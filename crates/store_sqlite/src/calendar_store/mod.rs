use super::ChangeOperation;
use crate::BEGIN_IMMEDIATE;
use crate::share_store::calendar_name_shared;
use async_trait::async_trait;
use caldata::parser::ParserError;
use chrono::{DateTime, TimeDelta};
use regex::Regex;
use rustical_ical::visibility::Classes;
use rustical_ical::{CalendarObject, CalendarObjectType};
use rustical_store::calendar_store::{CalendarQuery, CalendarReadStore, CalendarWriteStore};
use rustical_store::synctoken::format_synctoken;
use rustical_store::{
    Calendar, CalendarMetadata, CalendarStorePruneDeleted, CollectionMetadata, CopyRule, Error,
};
use rustical_store::{CollectionOperation, CollectionOperationInfo};
use sqlx::types::chrono::NaiveDateTime;
use sqlx::{Executor, Sqlite, SqliteConnection, SqlitePool, Transaction};
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;
use tracing::{debug, error, instrument, warn};

#[cfg(test)]
mod tests;

#[derive(Clone)]
struct CalendarObjectRow {
    id: String,
    ics: String,
    uid: String,
}

impl From<CalendarObjectRow> for (String, Result<CalendarObject, ParserError>) {
    fn from(row: CalendarObjectRow) -> Self {
        let result = CalendarObject::from_ics(row.ics).inspect(|object| {
            if object.get_uid() != row.uid {
                warn!(
                    "Calendar object {}.ics: UID={} and row uid={} do not match",
                    row.id,
                    object.get_uid(),
                    row.uid
                );
            }
        });

        (row.id, result)
    }
}

impl TryFrom<CalendarObjectRow> for (String, CalendarObject) {
    type Error = caldata::parser::ParserError;

    fn try_from(row: CalendarObjectRow) -> Result<Self, Self::Error> {
        let object = CalendarObject::from_ics(row.ics)?;
        if object.get_uid() != row.uid {
            warn!(
                "Calendar object {}.ics: UID={} and row uid={} do not match",
                row.id,
                object.get_uid(),
                row.uid
            );
        }
        Ok((row.id, object))
    }
}

#[derive(Default, Clone)]
struct CalendarRow {
    principal: String,
    id: String,
    displayname: Option<String>,
    order: i64,
    description: Option<String>,
    color: Option<String>,
    timezone_id: Option<String>,
    deleted_at: Option<NaiveDateTime>,
    synctoken: i64,
    subscription_url: Option<String>,
    push_topic: String,
    comp_event: bool,
    comp_todo: bool,
    comp_journal: bool,
}

impl From<CalendarRow> for Calendar {
    fn from(value: CalendarRow) -> Self {
        let mut components = vec![];
        if value.comp_event {
            components.push(CalendarObjectType::Event);
        }
        if value.comp_todo {
            components.push(CalendarObjectType::Todo);
        }
        if value.comp_journal {
            components.push(CalendarObjectType::Journal);
        }
        Self {
            principal: value.principal,
            id: value.id,
            meta: CalendarMetadata {
                displayname: value.displayname,
                order: value.order,
                description: value.description,
                color: value.color,
            },
            timezone_id: value.timezone_id,
            deleted_at: value.deleted_at,
            synctoken: value.synctoken,
            subscription_url: value.subscription_url,
            push_topic: value.push_topic,
            components,
        }
    }
}

/// The columns of a calendar object row that are derived from the object
pub struct ObjectColumns<'a> {
    pub uid: &'a str,
    pub ics: &'a str,
    pub first_occurence: Option<chrono::NaiveDate>,
    pub last_occurence: Option<DateTime<caldata::types::Tz>>,
    pub etag: String,
    pub object_type: u8,
}

impl<'a> ObjectColumns<'a> {
    pub fn of(object: &'a CalendarObject) -> Self {
        Self {
            uid: object.get_uid(),
            ics: object.get_ics(),
            first_occurence: object
                .get_inner()
                .get_inner()
                .get_first_occurence()
                .as_ref()
                .map(DateTime::date_naive),
            last_occurence: object.get_inner().get_inner().get_last_occurence(),
            etag: object.get_etag(),
            object_type: object.get_object_type() as u8,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SqliteCalendarStore {
    db: SqlitePool,
    sender: Sender<CollectionOperation>,
    skip_broken: bool,
}

impl SqliteCalendarStore {
    #[must_use]
    pub const fn new(
        db: SqlitePool,
        sender: Sender<CollectionOperation>,
        skip_broken: bool,
    ) -> Self {
        Self {
            db,
            sender,
            skip_broken,
        }
    }

    // Logs an operation to the events
    pub(crate) async fn log_object_operation(
        tx: &mut Transaction<'_, Sqlite>,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        operation: ChangeOperation,
    ) -> Result<String, Error> {
        struct Synctoken {
            synctoken: i64,
        }
        let Synctoken { synctoken } = sqlx::query_as!(
            Synctoken,
            r#"
        UPDATE calendars
        SET synctoken = synctoken + 1
        WHERE (principal, id) = (?1, ?2)
        RETURNING synctoken"#,
            principal,
            cal_id
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(crate::Error::from)?;

        sqlx::query!(
            r#"
        INSERT INTO calendarobjectchangelog (principal, cal_id, object_id, "operation", synctoken)
        VALUES (?1, ?2, ?3, ?4, (
            SELECT synctoken FROM calendars WHERE (principal, id) = (?1, ?2)
        ))"#,
            principal,
            cal_id,
            object_id,
            operation
        )
        .execute(&mut **tx)
        .await
        .map_err(crate::Error::from)?;
        Ok(format_synctoken(synctoken))
    }

    fn send_push_notification(&self, data: CollectionOperationInfo, topic: String) {
        // A full queue drops the notification, clients still sync regularly.
        // Closed means DAV Push is disabled.
        if let Err(TrySendError::Full(_)) =
            self.sender.try_send(CollectionOperation { topic, data })
        {
            debug!("DAV Push queue is full, dropping notification");
        }
    }

    #[allow(clippy::missing_panics_doc)]
    pub async fn validate_objects(&self, principal: &str) -> Result<(), Error> {
        let mut success = true;
        for calendar in self.get_calendars(principal).await? {
            for (object_id, res) in
                Self::get_objects_impl(&self.db, principal, &calendar.id).await?
            {
                if let Err(err) = res {
                    warn!(
                        "Invalid calendar object found at {principal}/{cal_id}/{object_id}.ics. Error: {err}",
                        cal_id = calendar.id,
                        err = rustical_ical::without_content(&err)
                    );
                    success = false;
                }
            }
        }
        if !success {
            if self.skip_broken {
                error!(
                    "Not all calendar objects are valid. Since data_store.sqlite.skip_broken=true they will be hidden. You are still advised to manually remove or repair the object. If you need help feel free to open up an issue on GitHub."
                );
            } else {
                error!(
                    "Not all calendar objects are valid. Since data_store.sqlite.skip_broken=false this causes a panic. Remove or repair the broken objects manually or set data_store.sqlite.skip_broken=false as a temporary solution to ignore the error. If you need help feel free to open up an issue on GitHub."
                );
                panic!();
            }
        }
        Ok(())
    }

    /// In the past exports generated objects with invalid VERSION:4.0
    /// This repair sets them to VERSION:2.0
    #[allow(clippy::missing_panics_doc)]
    pub async fn repair_invalid_version_4_0(&self) -> Result<(), Error> {
        struct Row {
            principal: String,
            cal_id: String,
            id: String,
            ics: String,
        }

        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        #[allow(clippy::missing_panics_doc)]
        let version_pattern = Regex::new(r"(?mi)^VERSION:4.0").unwrap();

        let repairs: Vec<Row> = sqlx::query_as!(
            Row,
            r#"SELECT principal, cal_id, id, ics FROM calendarobjects WHERE ics LIKE '%VERSION:4.0%';"#
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(crate::Error::from)?
            .into_iter()
            .filter_map(|mut row| {
                version_pattern.find(&row.ics)?;
                let new_ics = version_pattern.replace(&row.ics, "VERSION:2.0");
                // Safeguard that we really only changed the version
                assert_eq!(row.ics.len(), new_ics.len());
                row.ics = new_ics.to_string();
                Some(row)
            })
            .collect();

        if repairs.is_empty() {
            return Ok(());
        }
        warn!(
            "Found {} calendar objects with invalid VERSION:4.0. Repairing by setting to VERSION:2.0",
            repairs.len()
        );

        for repair in &repairs {
            // calendarobjectchangelog is used by sync-collection to fetch changes
            // By deleting entries we will later regenerate new entries such that clients will notice
            // the objects have changed
            warn!(
                "Repairing VERSION for {}/{}/{}.ics",
                repair.principal, repair.cal_id, repair.id
            );
            sqlx::query!(
                "DELETE FROM calendarobjectchangelog WHERE (principal, cal_id, object_id) = (?, ?, ?);",
                repair.principal, repair.cal_id, repair.id
            ).execute(&mut *tx).await
            .map_err(crate::Error::from)?;

            sqlx::query!(
                "UPDATE calendarobjects SET ics = ? WHERE (principal, cal_id, id) = (?, ?, ?);",
                repair.ics,
                repair.principal,
                repair.cal_id,
                repair.id
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }

        tx.commit().await.map_err(crate::Error::from)?;

        Ok(())
    }

    // Commit "orphaned" objects to the changelog table
    pub async fn repair_orphans(&self) -> Result<(), Error> {
        struct Row {
            principal: String,
            cal_id: String,
            id: String,
            deleted: bool,
        }

        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        let rows = sqlx::query_as!(
            Row,
            r#"
                SELECT principal, cal_id, id, (deleted_at IS NOT NULL) AS "deleted: bool"
                    FROM calendarobjects
                    WHERE (principal, cal_id, id) NOT IN (
                        SELECT DISTINCT principal, cal_id, object_id FROM calendarobjectchangelog
                    )
                ;
                "#,
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(crate::Error::from)?;

        for row in rows {
            let operation = if row.deleted {
                ChangeOperation::Delete
            } else {
                ChangeOperation::Add
            };
            warn!(
                "Commiting orphaned calendar object ({},{},{}), deleted={}",
                &row.principal, &row.cal_id, &row.id, &row.deleted
            );
            Self::log_object_operation(&mut tx, &row.principal, &row.cal_id, &row.id, operation)
                .await?;
        }
        tx.commit().await.map_err(crate::Error::from)?;

        Ok(())
    }

    async fn get_calendar_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        id: &str,
        show_deleted: bool,
    ) -> Result<Calendar, Error> {
        let cal = sqlx::query_as!(
            CalendarRow,
            r#"SELECT *
                FROM calendars
                WHERE (principal, id) = (?, ?)
                AND ((deleted_at IS NULL) OR ?) "#,
            principal,
            id,
            show_deleted
        )
        .fetch_one(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(cal.into())
    }

    async fn get_calendars_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
    ) -> Result<Vec<Calendar>, Error> {
        let cals = sqlx::query_as!(
            CalendarRow,
            r#"SELECT *
                FROM calendars
                WHERE principal = ? AND deleted_at IS NULL"#,
            principal
        )
        .fetch_all(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(cals.into_iter().map(Calendar::from).collect())
    }

    async fn get_deleted_calendars_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
    ) -> Result<Vec<Calendar>, Error> {
        let cals = sqlx::query_as!(
            CalendarRow,
            r#"SELECT principal, id, displayname, "order", description, color, timezone_id, deleted_at, synctoken, subscription_url, push_topic, comp_event, comp_todo, comp_journal
                FROM calendars
                WHERE principal = ? AND deleted_at IS NOT NULL"#,
            principal
        )
        .fetch_all(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(cals.into_iter().map(Calendar::from).collect())
    }

    async fn insert_calendar_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        calendar: Calendar,
    ) -> Result<(), Error> {
        let comp_event = calendar.components.contains(&CalendarObjectType::Event);
        let comp_todo = calendar.components.contains(&CalendarObjectType::Todo);
        let comp_journal = calendar.components.contains(&CalendarObjectType::Journal);

        sqlx::query!(
            r#"INSERT INTO calendars (principal, id, displayname, description, "order", color, subscription_url, timezone_id, push_topic, comp_event, comp_todo, comp_journal)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
            calendar.principal,
            calendar.id,
            calendar.meta.displayname,
            calendar.meta.description,
            calendar.meta.order,
            calendar.meta.color,
            calendar.subscription_url,
            calendar.timezone_id,
            calendar.push_topic,
            comp_event, comp_todo, comp_journal
        )
        .execute(executor)
        .await.map_err(crate::Error::missing_principal)?;

        Ok(())
    }

    async fn update_calendar_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        id: &str,
        calendar: Calendar,
    ) -> Result<(), Error> {
        let comp_event = calendar.components.contains(&CalendarObjectType::Event);
        let comp_todo = calendar.components.contains(&CalendarObjectType::Todo);
        let comp_journal = calendar.components.contains(&CalendarObjectType::Journal);

        let result = sqlx::query!(
            r#"UPDATE calendars SET principal = ?, id = ?, displayname = ?, description = ?, "order" = ?, color = ?, timezone_id = ?, push_topic = ?, comp_event = ?, comp_todo = ?, comp_journal = ?
                WHERE (principal, id) = (?, ?)"#,
            calendar.principal,
            calendar.id,
            calendar.meta.displayname,
            calendar.meta.description,
            calendar.meta.order,
            calendar.meta.color,
            calendar.timezone_id,
            calendar.push_topic,
            comp_event, comp_todo, comp_journal,
            principal,
            id
        ).execute(executor).await.map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(rustical_store::Error::NotFound);
        }
        Ok(())
    }

    async fn delete_calendar_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        id: &str,
        use_trashbin: bool,
    ) -> Result<(), Error> {
        if use_trashbin {
            sqlx::query!(
                r#"UPDATE calendars SET deleted_at = datetime() WHERE (principal, id) = (?, ?)"#,
                principal,
                id
            )
            .execute(executor)
            .await
            .map_err(crate::Error::from)?
        } else {
            sqlx::query!(
                r#"DELETE FROM calendars WHERE (principal, id) = (?, ?)"#,
                principal,
                id
            )
            .execute(executor)
            .await
            .map_err(crate::Error::from)?
        };
        Ok(())
    }

    async fn restore_calendar_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        id: &str,
    ) -> Result<(), Error> {
        sqlx::query!(
            r"UPDATE calendars SET deleted_at = NULL WHERE (principal, id) = (?, ?)",
            principal,
            id
        )
        .execute(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(())
    }

    async fn prune_deleted_calendars_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        before: chrono::NaiveDate,
    ) -> Result<u64, Error> {
        sqlx::query!(
            r"DELETE FROM calendars WHERE deleted_at IS NOT NULL AND date(deleted_at) < date(?)",
            before,
        )
        .execute(executor)
        .await
        .map(|result| result.rows_affected())
        .map_err(crate::Error::from)
        .map_err(Into::into)
    }

    /// Whether the owner of the calendar may write this object, in the transaction of the write:
    /// what a sharee created and did not make PUBLIC is hidden from it
    async fn hidden_from_owner(
        conn: &mut SqliteConnection,
        principal: &str,
        cal_id: &str,
        object_id: &str,
    ) -> Result<bool, Error> {
        let ics = Self::ics_of_sharee(conn, principal, cal_id, object_id).await?;
        Ok(ics.is_some_and(|ics| !Classes::of(&ics).is_public()))
    }

    /// The stored object if a sharee created it, also in the trash bin
    async fn ics_of_sharee(
        conn: &mut SqliteConnection,
        principal: &str,
        cal_id: &str,
        object_id: &str,
    ) -> Result<Option<String>, Error> {
        Ok(sqlx::query_scalar!(
            r#"SELECT o.ics FROM calendarobjects AS o
                JOIN calendar_object_authors AS a
                    ON (a.owner, a.cal_id, a.object_id, a.uid) = (o.principal, o.cal_id, o.id, o.uid)
                WHERE (o.principal, o.cal_id, o.id) = (?, ?, ?)"#,
            principal,
            cal_id,
            object_id
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(crate::Error::from)?)
    }

    /// Clients may add a deleted object again under a new name: then the one in the trash bin with
    /// the UID of `object` gets the name `object_id`, unless it is hidden from the owner
    async fn claim_trashed_object(
        conn: &mut SqliteConnection,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        object: &CalendarObject,
    ) -> Result<(), Error> {
        let uid = object.get_uid();
        let trashed = sqlx::query_scalar!(
            r#"SELECT id FROM calendarobjects
                WHERE (principal, cal_id, uid) = (?1, ?2, ?3) AND deleted_at IS NOT NULL
                    AND NOT EXISTS (
                        SELECT 1 FROM calendarobjects WHERE (principal, cal_id, id) = (?1, ?2, ?4))"#,
            principal,
            cal_id,
            uid,
            object_id
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        let Some(trashed) = trashed else {
            return Ok(());
        };
        if Self::hidden_from_owner(&mut *conn, principal, cal_id, &trashed).await? {
            return Ok(());
        }
        sqlx::query!(
            r#"UPDATE calendarobjects SET id = ? WHERE (principal, cal_id, id) = (?, ?, ?)"#,
            object_id,
            principal,
            cal_id,
            trashed
        )
        .execute(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        Ok(())
    }

    /// The rules for a write of the owner to an object of a sharee: it must see the object, and
    /// only who created an object decides who sees it
    async fn check_owner_write(
        conn: &mut SqliteConnection,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        object: &CalendarObject,
    ) -> Result<(), Error> {
        let Some(stored) = Self::ics_of_sharee(&mut *conn, principal, cal_id, object_id).await?
        else {
            return Ok(());
        };
        let class = Classes::of(&stored);
        if !class.is_public() {
            return Err(CopyRule::Level.into());
        }
        // With another UID the owner's object takes the place of the sharee's
        let uid = object.get_uid();
        let replaced = sqlx::query!(
            r#"DELETE FROM calendar_object_authors
                WHERE (owner, cal_id, object_id) = (?, ?, ?) AND "uid" != ?"#,
            principal,
            cal_id,
            object_id,
            uid
        )
        .execute(&mut *conn)
        .await
        .map_err(crate::Error::from)?
        .rows_affected()
            > 0;
        if !replaced && !Classes::of(object.get_ics()).same_class(class) {
            return Err(CopyRule::Class.into());
        }
        Ok(())
    }

    async fn list_objects_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
    ) -> Result<Vec<(u64, bool)>, rustical_store::Error> {
        struct ObjectEntry {
            length: u64,
            deleted: bool,
            ics_of_sharee: Option<String>,
        }
        Ok(sqlx::query_as!(
            ObjectEntry,
            r#"SELECT length(o.ics) AS "length!: u64", o.deleted_at AS "deleted!: bool",
                    CASE WHEN a.author IS NOT NULL THEN o.ics END AS "ics_of_sharee?: String"
                FROM calendarobjects AS o
                LEFT JOIN calendar_object_authors AS a
                    ON (a.owner, a.cal_id, a.object_id, a.uid) = (o.principal, o.cal_id, o.id, o.uid)
                WHERE o.principal = ? AND o.cal_id = ?"#,
            principal,
            cal_id
        )
        .fetch_all(executor)
        .await.map_err(crate::Error::from)?
        .into_iter()
        // The counts are for the owner
        .filter(|row| {
            row.ics_of_sharee
                .as_ref()
                .is_none_or(|ics| Classes::of(ics).is_public())
        })
        .map(|row| (row.length, row.deleted))
        .collect())
    }

    async fn get_objects_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
    ) -> Result<impl Iterator<Item = (String, Result<CalendarObject, ParserError>)>, Error> {
        Ok(sqlx::query_as!(
            CalendarObjectRow,
            "SELECT id, uid, ics FROM calendarobjects WHERE principal = ? AND cal_id = ? AND deleted_at IS NULL",
            principal,
            cal_id
        )
        .fetch_all(executor)
        .await.map_err(crate::Error::from)?
        .into_iter()
        .map(Into::into)
        )
    }

    async fn calendar_query_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
        query: CalendarQuery,
    ) -> Result<impl Iterator<Item = (String, Result<CalendarObject, ParserError>)>, Error> {
        // We extend our query interval by one day in each direction since we really don't want to
        // miss any objects because of timezone differences
        // I've previously tried NaiveDate::MIN,MAX, but it seems like sqlite cannot handle these
        let start = query.time_start.map(|start| start - TimeDelta::days(1));
        let end = query.time_end.map(|end| end + TimeDelta::days(1));

        Ok(sqlx::query_as!(
            CalendarObjectRow,
            r"SELECT id, uid, ics FROM calendarobjects
                WHERE principal = ? AND cal_id = ? AND deleted_at IS NULL
                    AND (last_occurence IS NULL OR ? IS NULL OR last_occurence >= date(?))
                    AND (first_occurence IS NULL OR ? IS NULL OR first_occurence <= date(?))
            ",
            principal,
            cal_id,
            start,
            start,
            end,
            end,
        )
        .fetch_all(executor)
        .await
        .map_err(crate::Error::from)?
        .into_iter()
        .map(Into::into))
    }

    async fn get_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        show_deleted: bool,
    ) -> Result<CalendarObject, Error> {
        let (row_id, object) = sqlx::query_as!(
            CalendarObjectRow,
            "SELECT id, uid, ics FROM calendarobjects WHERE (principal, cal_id, id) = (?, ?, ?) AND ((deleted_at IS NULL) OR ?)",
            principal,
            cal_id,
            object_id,
            show_deleted
        )
        .fetch_one(executor)
        .await
        .map_err(crate::Error::from)?
        .try_into()?;
        assert_eq!(object_id, row_id);
        Ok(object)
    }

    #[instrument(skip(object))]
    async fn put_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        object: &CalendarObject,
        overwrite: bool,
    ) -> Result<(), Error> {
        let ObjectColumns {
            uid,
            ics,
            first_occurence,
            last_occurence,
            etag,
            object_type,
        } = ObjectColumns::of(object);

        (if overwrite {
            // Not REPLACE: with the UNIQUE uid constraint it would silently delete a different object
            // that holds the same UID (without a changelog entry). Overwrite only the object with this id;
            // a live object with the same UID under another id is a conflict (AlreadyExists, error.rs;
            // the caller makes CopyRule::ForeignUid of it).
            sqlx::query!(
                "INSERT INTO calendarobjects (principal, cal_id, id, uid, ics, first_occurence, last_occurence, etag, object_type) VALUES (?, ?, ?, ?, ?, date(?), date(?), ?, ?) ON CONFLICT (principal, cal_id, id) DO UPDATE SET uid = excluded.uid, ics = excluded.ics, first_occurence = excluded.first_occurence, last_occurence = excluded.last_occurence, etag = excluded.etag, object_type = excluded.object_type, deleted_at = NULL, updated_at = datetime()",
                principal,
                cal_id,
                object_id,
                uid,
                ics,
                first_occurence,
                last_occurence,
                etag,
                object_type,
            )
        } else {
            // If the object already exists a database error is thrown and handled in error.rs
            sqlx::query!(
                "INSERT INTO calendarobjects (principal, cal_id, id, uid, ics, first_occurence, last_occurence, etag, object_type) VALUES (?, ?, ?, ?, ?, date(?), date(?), ?, ?)",
                principal,
                cal_id,
                object_id,
                uid,
                ics,
                first_occurence,
                last_occurence,
                etag,
                object_type,
            )
        })
        .execute(executor)
        .await
        .map_err(crate::Error::from)?;

        Ok(())
    }

    #[instrument]
    async fn delete_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        use_trashbin: bool,
    ) -> Result<(), Error> {
        if use_trashbin {
            // Deleting it again keeps the time: it decides who may add the object again
            sqlx::query!(
                "UPDATE calendarobjects SET deleted_at = coalesce(deleted_at, datetime()), updated_at = datetime() WHERE (principal, cal_id, id) = (?, ?, ?)",
                principal,
                cal_id,
                object_id
            )
            .execute(executor)
            .await.map_err(crate::Error::from)?;
        } else {
            sqlx::query!(
                "DELETE FROM calendarobjects WHERE (principal, cal_id, id) = (?, ?, ?)",
                principal,
                cal_id,
                object_id
            )
            .execute(executor)
            .await
            .map_err(crate::Error::from)?;
        }
        Ok(())
    }

    #[instrument]
    async fn restore_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        cal_id: &str,
        object_id: &str,
    ) -> Result<(), Error> {
        sqlx::query!(
            r#"UPDATE calendarobjects SET deleted_at = NULL, updated_at = datetime() WHERE (principal, cal_id, id) = (?, ?, ?)"#,
            principal,
            cal_id,
            object_id
        )
        .execute(executor)
        .await.map_err(crate::Error::from)?;
        Ok(())
    }

    async fn sync_changes_impl(
        conn: &mut SqliteConnection,
        principal: &str,
        cal_id: &str,
        synctoken: i64,
        skip_broken: bool,
    ) -> Result<(Vec<(String, CalendarObject)>, Vec<String>, i64), Error> {
        struct Row {
            object_id: String,
        }

        let changes = sqlx::query_as!(
            Row,
            r#"
                SELECT DISTINCT object_id
                FROM (
                    SELECT
                        object_id,
                        synctoken,
                        ROW_NUMBER() OVER (PARTITION BY object_id ORDER BY synctoken DESC) as rn
                    FROM calendarobjectchangelog
                    WHERE (principal, cal_id) = (?, ?)
                    AND synctoken > ?
                )
                WHERE rn = 1
                ORDER BY synctoken ASC
            "#,
            principal,
            cal_id,
            synctoken
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(crate::Error::from)?;

        let calendar = Self::get_calendar_impl(&mut *conn, principal, cal_id, false).await?;

        let mut updated_objects = vec![];
        let mut deleted_objects = vec![];

        for Row { object_id, .. } in changes {
            match Self::get_object_impl(&mut *conn, principal, cal_id, &object_id, false).await {
                Ok(object) => updated_objects.push((object_id, object)),
                Err(rustical_store::Error::NotFound) => deleted_objects.push(object_id),
                // Skip broken object
                Err(rustical_store::Error::IcalError(_)) if skip_broken => (),
                Err(err) => return Err(err),
            }
        }

        Ok((updated_objects, deleted_objects, calendar.synctoken))
    }

    async fn prune_deleted_objects_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        before: chrono::NaiveDate,
    ) -> Result<u64, Error> {
        sqlx::query!(
            r"DELETE FROM calendarobjects WHERE deleted_at IS NOT NULL AND date(deleted_at) < date(?)",
            before,
        )
        .execute(executor)
        .await
        .map(|result| result.rows_affected())
        .map_err(crate::Error::from)
        .map_err(Into::into)
    }
}

#[async_trait]
impl CalendarReadStore for SqliteCalendarStore {
    #[instrument]
    async fn get_calendar(
        &self,
        principal: &str,
        id: &str,
        show_deleted: bool,
    ) -> Result<Calendar, Error> {
        Self::get_calendar_impl(&self.db, principal, id, show_deleted).await
    }

    #[instrument]
    async fn get_calendars(&self, principal: &str) -> Result<Vec<Calendar>, Error> {
        Self::get_calendars_impl(&self.db, principal).await
    }

    #[instrument]
    async fn get_deleted_calendars(&self, principal: &str) -> Result<Vec<Calendar>, Error> {
        Self::get_deleted_calendars_impl(&self.db, principal).await
    }

    #[instrument]
    async fn calendar_query(
        &self,
        principal: &str,
        cal_id: &str,
        query: CalendarQuery,
    ) -> Result<Vec<(String, CalendarObject)>, Error> {
        let objects = Self::calendar_query_impl(&self.db, principal, cal_id, query).await?;
        if self.skip_broken {
            Ok(objects
                .filter_map(|(id, res)| Some((id, res.ok()?)))
                .collect())
        } else {
            Ok(objects
                .map(|(id, res)| res.map(|obj| (id, obj)))
                .collect::<Result<Vec<_>, _>>()?)
        }
    }

    async fn calendar_metadata(
        &self,
        principal: &str,
        cal_id: &str,
    ) -> Result<CollectionMetadata, Error> {
        let mut sizes = vec![];
        let mut deleted_sizes = vec![];
        for (size, deleted) in Self::list_objects_impl(&self.db, principal, cal_id).await? {
            if deleted {
                deleted_sizes.push(size);
            } else {
                sizes.push(size);
            }
        }
        Ok(CollectionMetadata {
            len: sizes.len(),
            deleted_len: deleted_sizes.len(),
            size: sizes.iter().sum(),
            deleted_size: deleted_sizes.iter().sum(),
        })
    }

    #[instrument]
    async fn get_objects(
        &self,
        principal: &str,
        cal_id: &str,
    ) -> Result<Vec<(String, CalendarObject)>, Error> {
        let objects = Self::get_objects_impl(&self.db, principal, cal_id).await?;
        if self.skip_broken {
            Ok(objects
                .filter_map(|(id, res)| Some((id, res.ok()?)))
                .collect())
        } else {
            Ok(objects
                .map(|(id, res)| res.map(|obj| (id, obj)))
                .collect::<Result<Vec<_>, _>>()?)
        }
    }

    #[instrument]
    async fn get_object(
        &self,
        principal: &str,
        cal_id: &str,
        object_id: &str,
        show_deleted: bool,
    ) -> Result<CalendarObject, Error> {
        Self::get_object_impl(&self.db, principal, cal_id, object_id, show_deleted).await
    }

    #[instrument]
    async fn sync_changes(
        &self,
        principal: &str,
        cal_id: &str,
        synctoken: i64,
    ) -> Result<(Vec<(String, CalendarObject)>, Vec<String>, i64), Error> {
        // One snapshot: a change between reading the log and the token would be lost for the client
        let mut tx = self.db.begin().await.map_err(crate::Error::from)?;
        Self::sync_changes_impl(&mut tx, principal, cal_id, synctoken, self.skip_broken).await
    }

    fn is_read_only(&self, _cal_id: &str) -> bool {
        false
    }
}

#[async_trait]
impl CalendarWriteStore for SqliteCalendarStore {
    #[instrument(skip(calendar), fields(principal = calendar.principal, id = calendar.id))]
    async fn insert_calendar(&self, calendar: Calendar) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        // The name may not be taken by a calendar shared with this principal
        if calendar_name_shared(&mut tx, &calendar.principal, &calendar.id).await? {
            return Err(Error::AlreadyExists);
        }
        Self::insert_calendar_impl(&mut *tx, calendar).await?;
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(())
    }

    #[instrument(skip(calendar))]
    async fn update_calendar(
        &self,
        principal: &str,
        id: &str,
        calendar: Calendar,
    ) -> Result<(), Error> {
        Self::update_calendar_impl(&self.db, principal, id, calendar).await
    }

    #[instrument(skip(displayname))]
    async fn rename_calendar(
        &self,
        principal: &str,
        id: &str,
        displayname: &str,
    ) -> Result<(), Error> {
        let result = sqlx::query!(
            r#"UPDATE calendars SET displayname = ? WHERE (principal, id) = (?, ?) AND deleted_at IS NULL"#,
            displayname,
            principal,
            id
        )
        .execute(&self.db)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    // Does not actually delete the calendar but just disables it
    #[instrument]
    async fn delete_calendar(
        &self,
        principal: &str,
        id: &str,
        use_trashbin: bool,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        let cal = match Self::get_calendar_impl(&mut *tx, principal, id, true).await {
            Ok(cal) => Some(cal),
            Err(Error::NotFound) => None,
            Err(err) => return Err(err),
        };

        Self::delete_calendar_impl(&mut *tx, principal, id, use_trashbin).await?;
        tx.commit().await.map_err(crate::Error::from)?;

        if let Some(cal) = cal {
            self.send_push_notification(CollectionOperationInfo::Delete, cal.push_topic);
        }
        Ok(())
    }

    #[instrument]
    async fn restore_calendar(&self, principal: &str, id: &str) -> Result<(), Error> {
        Self::restore_calendar_impl(&self.db, principal, id).await
    }

    #[instrument(skip(objects))]
    async fn import_calendar(
        &self,
        calendar: Calendar,
        objects: Vec<CalendarObject>,
        merge_existing: bool,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        let existing_cal = match Self::get_calendar_impl(
            &mut *tx,
            &calendar.principal,
            &calendar.id,
            true,
        )
        .await
        {
            Ok(cal) => Some(cal),
            Err(Error::NotFound) => None,
            Err(err) => return Err(err),
        };
        if existing_cal.is_some() && !merge_existing {
            return Err(Error::AlreadyExists);
        }
        if existing_cal.is_none() {
            if calendar_name_shared(&mut tx, &calendar.principal, &calendar.id).await? {
                return Err(Error::AlreadyExists);
            }
            Self::insert_calendar_impl(&mut *tx, calendar.clone()).await?;
        }

        let mut sync_token = None;
        for object in objects {
            let object_id = object.get_uid();
            Self::put_object_impl(
                &mut *tx,
                &calendar.principal,
                &calendar.id,
                object_id,
                &object,
                false,
            )
            .await?;

            sync_token = Some(
                Self::log_object_operation(
                    &mut tx,
                    &calendar.principal,
                    &calendar.id,
                    object_id,
                    ChangeOperation::Add,
                )
                .await?,
            );
        }

        tx.commit().await.map_err(crate::Error::from)?;

        if let Some(sync_token) = sync_token {
            self.send_push_notification(
                CollectionOperationInfo::Content { sync_token },
                self.get_calendar(&calendar.principal, &calendar.id, true)
                    .await?
                    .push_topic,
            );
        }
        Ok(())
    }

    #[instrument(skip(objects))]
    async fn put_objects(
        &self,
        principal: &str,
        cal_id: &str,
        objects: Vec<(String, CalendarObject)>,
        overwrite: bool,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        let calendar = Self::get_calendar_impl(&mut *tx, principal, cal_id, true).await?;
        if calendar.subscription_url.is_some() {
            // We cannot commit an object to a subscription calendar
            return Err(Error::ReadOnly);
        }

        let mut sync_token = None;
        for (object_id, object) in objects {
            sync_token = Some(
                Self::log_object_operation(
                    &mut tx,
                    principal,
                    cal_id,
                    &object_id,
                    ChangeOperation::Add,
                )
                .await?,
            );
            if overwrite {
                Self::claim_trashed_object(&mut tx, principal, cal_id, &object_id, &object).await?;
            }
            Self::check_owner_write(&mut tx, principal, cal_id, &object_id, &object).await?;
            Self::put_object_impl(&mut *tx, principal, cal_id, &object_id, &object, overwrite)
                .await
                .map_err(|err| match err {
                    // An object with this name would be overwritten: another one has the UID
                    Error::AlreadyExists if overwrite => CopyRule::ForeignUid.into(),
                    err => err,
                })?;
        }

        tx.commit().await.map_err(crate::Error::from)?;

        if let Some(sync_token) = sync_token {
            self.send_push_notification(
                CollectionOperationInfo::Content { sync_token },
                self.get_calendar(principal, cal_id, true).await?.push_topic,
            );
        }
        Ok(())
    }

    #[instrument]
    async fn delete_object(
        &self,
        principal: &str,
        cal_id: &str,
        id: &str,
        use_trashbin: bool,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        if Self::hidden_from_owner(&mut tx, principal, cal_id, id).await? {
            return Err(Error::NotFound);
        }
        Self::delete_object_impl(&mut *tx, principal, cal_id, id, use_trashbin).await?;

        let sync_token =
            Self::log_object_operation(&mut tx, principal, cal_id, id, ChangeOperation::Delete)
                .await?;
        tx.commit().await.map_err(crate::Error::from)?;

        self.send_push_notification(
            CollectionOperationInfo::Content { sync_token },
            self.get_calendar(principal, cal_id, true).await?.push_topic,
        );

        Ok(())
    }

    #[instrument]
    async fn restore_object(
        &self,
        principal: &str,
        cal_id: &str,
        object_id: &str,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        if Self::hidden_from_owner(&mut tx, principal, cal_id, object_id).await? {
            return Err(Error::NotFound);
        }
        Self::restore_object_impl(&mut *tx, principal, cal_id, object_id).await?;

        let sync_token =
            Self::log_object_operation(&mut tx, principal, cal_id, object_id, ChangeOperation::Add)
                .await?;
        tx.commit().await.map_err(crate::Error::from)?;

        self.send_push_notification(
            CollectionOperationInfo::Content { sync_token },
            self.get_calendar(principal, cal_id, true).await?.push_topic,
        );
        Ok(())
    }
}

#[async_trait]
impl CalendarStorePruneDeleted for SqliteCalendarStore {
    #[instrument(skip(self), fields(count = tracing::field::Empty))]
    async fn prune_deleted_calendars(&self, before: chrono::NaiveDate) -> Result<(), Error> {
        let count = Self::prune_deleted_calendars_impl(&self.db, before).await?;
        tracing::Span::current().record("count", count);
        Ok(())
    }

    #[instrument(skip(self), fields(count = tracing::field::Empty))]
    async fn prune_deleted_objects(&self, before: chrono::NaiveDate) -> Result<(), Error> {
        let count = Self::prune_deleted_objects_impl(&self.db, before).await?;
        tracing::Span::current().record("count", count);
        Ok(())
    }
}
