use super::ChangeOperation;
use crate::BEGIN_IMMEDIATE;
use crate::share_store::addressbook_name_shared;
use async_trait::async_trait;
use caldata::parser::ParserError;
use chrono::NaiveDateTime;
use rustical_ical::AddressObject;
use rustical_store::{
    Addressbook, AddressbookReadStore, AddressbookWriteStore, CollectionMetadata,
    CollectionOperation, CollectionOperationInfo, CopyRule, Error, synctoken::format_synctoken,
};
use sqlx::{Executor, Sqlite, SqliteConnection, SqlitePool, Transaction};
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;
use tracing::{debug, error, info, instrument, warn};

pub mod birthday_calendar;

#[cfg(test)]
mod tests;

/// For the column `uid`. Contacts may have none, and an empty one says no more than that
pub fn uid_of(object: &AddressObject) -> &str {
    object
        .get_uid()
        .filter(|uid| !uid.trim().is_empty())
        .unwrap_or_default()
}

#[derive(Clone)]
struct AddressObjectRow {
    id: String,
    vcf: String,
}
impl From<AddressObjectRow> for (String, Result<AddressObject, ParserError>) {
    fn from(row: AddressObjectRow) -> Self {
        let result = AddressObject::from_vcf(row.vcf);
        (row.id, result)
    }
}

impl TryFrom<AddressObjectRow> for (String, AddressObject) {
    type Error = rustical_store::Error;

    fn try_from(value: AddressObjectRow) -> Result<Self, Self::Error> {
        Ok((value.id, AddressObject::from_vcf(value.vcf)?))
    }
}

#[derive(Debug, Clone)]
pub struct SqliteAddressbookStore {
    db: SqlitePool,
    sender: Sender<CollectionOperation>,
    skip_broken: bool,
}

impl SqliteAddressbookStore {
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

    /// Contacts from before the column `uid`. In parts, so that an interruption costs little: the
    /// rest follows at the next start
    pub async fn fill_uids(&self) -> Result<(), Error> {
        let mut last = i64::MIN;
        loop {
            let mut tx = self
                .db
                .begin_with(BEGIN_IMMEDIATE)
                .await
                .map_err(crate::Error::from)?;
            let rows = sqlx::query!(
                r#"SELECT rowid AS "rowid!: i64", vcf FROM addressobjects
                    WHERE rowid > ? AND uid IS NULL ORDER BY rowid LIMIT 500"#,
                last
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
            let Some(row) = rows.last() else {
                return Ok(());
            };
            last = row.rowid;
            info!("Storing the UIDs of {} contacts", rows.len());
            for row in rows {
                // Broken ones are reported by `validate_objects`
                let object = AddressObject::from_vcf(row.vcf).ok();
                let uid = object.as_ref().map_or("", uid_of);
                sqlx::query!(
                    "UPDATE addressobjects SET uid = ? WHERE rowid = ?",
                    uid,
                    row.rowid
                )
                .execute(&mut *tx)
                .await
                .map_err(crate::Error::from)?;
            }
            tx.commit().await.map_err(crate::Error::from)?;
        }
    }

    // Commit "orphaned" objects to the changelog table
    pub async fn repair_orphans(&self) -> Result<(), Error> {
        struct Row {
            principal: String,
            addressbook_id: String,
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
                SELECT principal, addressbook_id, id, (deleted_at IS NOT NULL) AS "deleted: bool"
                    FROM addressobjects
                    WHERE (principal, addressbook_id, id) NOT IN (
                        SELECT DISTINCT principal, addressbook_id, object_id FROM addressobjectchangelog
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
                "Commiting orphaned addressbook object ({},{},{}), deleted={}",
                &row.principal, &row.addressbook_id, &row.id, &row.deleted
            );
            Self::log_object_operation(
                &mut tx,
                &row.principal,
                &row.addressbook_id,
                &row.id,
                operation,
            )
            .await?;
        }
        tx.commit().await.map_err(crate::Error::from)?;

        Ok(())
    }

    #[allow(clippy::missing_panics_doc)]
    pub async fn validate_objects(&self, principal: &str) -> Result<(), Error> {
        let mut success = true;
        for addressbook in self.get_addressbooks(principal).await? {
            for (object_id, res) in
                Self::get_objects_impl(&self.db, principal, &addressbook.id).await?
            {
                if let Err(err) = res {
                    warn!(
                        "Invalid address object found at {principal}/{addr_id}/{object_id}.vcf. Error: {err}",
                        addr_id = addressbook.id,
                        err = rustical_ical::without_content(&err)
                    );
                    success = false;
                }
            }
        }
        if !success {
            if self.skip_broken {
                error!(
                    "Not all address objects are valid. Since data_store.sqlite.skip_broken=true they will be hidden. You are still advised to manually remove or repair the object. If you need help feel free to open up an issue on GitHub."
                );
            } else {
                error!(
                    "Not all address objects are valid. Since data_store.sqlite.skip_broken=false this causes a panic. Remove or repair the broken objects manually or set data_store.sqlite.skip_broken=false as a temporary solution to ignore the error. If you need help feel free to open up an issue on GitHub."
                );
                panic!();
            }
        }
        Ok(())
    }

    // Logs an operation to an address object
    pub(crate) async fn log_object_operation(
        tx: &mut Transaction<'_, Sqlite>,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
        operation: ChangeOperation,
    ) -> Result<String, Error> {
        struct Synctoken {
            synctoken: i64,
        }
        let Synctoken { synctoken } = sqlx::query_as!(
            Synctoken,
            r#"
        UPDATE addressbooks
        SET synctoken = synctoken + 1
        WHERE (principal, id) = (?1, ?2)
        RETURNING synctoken"#,
            principal,
            addressbook_id
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(crate::Error::from)?;

        sqlx::query!(
        r#"
        INSERT INTO addressobjectchangelog (principal, addressbook_id, object_id, "operation", synctoken)
        VALUES (?1, ?2, ?3, ?4, ?5)"#,
        principal,
        addressbook_id,
        object_id,
        operation,
        synctoken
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

    async fn get_addressbook_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        id: &str,
        show_deleted: bool,
    ) -> Result<Addressbook, rustical_store::Error> {
        let addressbook = sqlx::query_as!(
            Addressbook,
            r#"SELECT principal, id, synctoken, displayname, description, deleted_at, push_topic
                FROM addressbooks
                WHERE (principal, id) = (?, ?)
                AND ((deleted_at IS NULL) OR ?) "#,
            principal,
            id,
            show_deleted
        )
        .fetch_one(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(addressbook)
    }

    async fn get_addressbooks_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
    ) -> Result<Vec<Addressbook>, rustical_store::Error> {
        let addressbooks = sqlx::query_as!(
            Addressbook,
            r#"SELECT principal, id, synctoken, displayname, description, deleted_at, push_topic
                FROM addressbooks
                WHERE principal = ? AND deleted_at IS NULL"#,
            principal
        )
        .fetch_all(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(addressbooks)
    }

    async fn get_deleted_addressbooks_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
    ) -> Result<Vec<Addressbook>, rustical_store::Error> {
        let addressbooks = sqlx::query_as!(
            Addressbook,
            r#"SELECT principal, id, synctoken, displayname, description, deleted_at, push_topic
                FROM addressbooks
                WHERE principal = ? AND deleted_at IS NOT NULL"#,
            principal
        )
        .fetch_all(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(addressbooks)
    }

    async fn update_addressbook_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        id: &str,
        addressbook: &Addressbook,
    ) -> Result<(), rustical_store::Error> {
        let result = sqlx::query!(
            r#"UPDATE addressbooks SET principal = ?, id = ?, displayname = ?, description = ?, push_topic = ?
                WHERE (principal, id) = (?, ?)"#,
            addressbook.principal,
            addressbook.id,
            addressbook.displayname,
            addressbook.description,
            addressbook.push_topic,
            principal,
            id
        )
        .execute(executor)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(rustical_store::Error::NotFound);
        }
        Ok(())
    }

    async fn insert_addressbook_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        addressbook: &Addressbook,
    ) -> Result<(), rustical_store::Error> {
        sqlx::query!(
            r#"INSERT INTO addressbooks (principal, id, displayname, description, push_topic)
                VALUES (?, ?, ?, ?, ?)"#,
            addressbook.principal,
            addressbook.id,
            addressbook.displayname,
            addressbook.description,
            addressbook.push_topic,
        )
        .execute(executor)
        .await
        .map_err(crate::Error::missing_principal)?;
        Ok(())
    }

    async fn delete_addressbook_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
        use_trashbin: bool,
    ) -> Result<(), rustical_store::Error> {
        if use_trashbin {
            sqlx::query!(
                r#"UPDATE addressbooks SET deleted_at = datetime() WHERE (principal, id) = (?, ?)"#,
                principal,
                addressbook_id
            )
            .execute(executor)
            .await
            .map_err(crate::Error::from)?;
        } else {
            sqlx::query!(
                r#"DELETE FROM addressbooks WHERE (principal, id) = (?, ?)"#,
                principal,
                addressbook_id
            )
            .execute(executor)
            .await
            .map_err(crate::Error::from)?;
        }

        Ok(())
    }

    async fn restore_addressbook_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
    ) -> Result<(), rustical_store::Error> {
        sqlx::query!(
            r"UPDATE addressbooks SET deleted_at = NULL WHERE (principal, id) = (?, ?)",
            principal,
            addressbook_id
        )
        .execute(executor)
        .await
        .map_err(crate::Error::from)?;
        Ok(())
    }

    async fn sync_changes_impl(
        conn: &mut SqliteConnection,
        principal: &str,
        addressbook_id: &str,
        synctoken: i64,
    ) -> Result<(Vec<(String, AddressObject)>, Vec<String>, i64), rustical_store::Error> {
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
                    FROM addressobjectchangelog
                    WHERE (principal, addressbook_id) = (?, ?)
                    AND synctoken > ?
                )
                WHERE rn = 1
                ORDER BY synctoken ASC
            "#,
            principal,
            addressbook_id,
            synctoken
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(crate::Error::from)?;

        let addressbook =
            Self::get_addressbook_impl(&mut *conn, principal, addressbook_id, false).await?;

        let mut updated_objects = vec![];
        let mut deleted_objects = vec![];

        for Row { object_id, .. } in changes {
            match Self::get_object_impl(&mut *conn, principal, addressbook_id, &object_id, false)
                .await
            {
                Ok(object) => updated_objects.push((object_id, object)),
                Err(rustical_store::Error::NotFound) => deleted_objects.push(object_id),
                Err(err) => return Err(err),
            }
        }

        Ok((updated_objects, deleted_objects, addressbook.synctoken))
    }

    async fn list_objects_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
    ) -> Result<Vec<(u64, bool)>, rustical_store::Error> {
        struct ObjectEntry {
            length: u64,
            deleted: bool,
        }
        Ok(sqlx::query_as!(
            ObjectEntry,
            "SELECT length(vcf) AS 'length!: u64', deleted_at AS 'deleted!: bool' FROM addressobjects WHERE principal = ? AND addressbook_id = ?",
            principal,
            addressbook_id
        )
        .fetch_all(executor)
        .await.map_err(crate::Error::from)?
        .into_iter()
        .map(|row| (row.length, row.deleted))
        .collect())
    }

    async fn get_objects_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
    ) -> Result<impl Iterator<Item = (String, Result<AddressObject, ParserError>)>, Error> {
        Ok(sqlx::query_as!(
            AddressObjectRow,
            "SELECT id, vcf FROM addressobjects WHERE principal = ? AND addressbook_id = ? AND deleted_at IS NULL",
            principal,
            addressbook_id
        )
        .fetch_all(executor)
        .await.map_err(crate::Error::from)?
        .into_iter()
        .map(Into::into)
        )
    }

    async fn get_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
        show_deleted: bool,
    ) -> Result<AddressObject, rustical_store::Error> {
        let (id, object) = sqlx::query_as!(
            AddressObjectRow,
            "SELECT id, vcf FROM addressobjects WHERE (principal, addressbook_id, id) = (?, ?, ?) AND ((deleted_at IS NULL) OR ?)",
            principal,
            addressbook_id,
            object_id,
            show_deleted
        )
        .fetch_one(executor)
        .await
        .map_err(crate::Error::from)?
        .try_into()?;
        assert_eq!(id, object_id);
        Ok(object)
    }

    async fn put_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
        object: &AddressObject,
        overwrite: bool,
    ) -> Result<(), rustical_store::Error> {
        let vcf = object.get_vcf();
        let uid = uid_of(object);

        (if overwrite {
            sqlx::query!(
            "REPLACE INTO addressobjects (principal, addressbook_id, id, vcf, uid) VALUES (?, ?, ?, ?, ?)",
            principal,
            addressbook_id,
            object_id,
            vcf,
            uid
        )
        } else {
            // If the object already exists a database error is thrown and handled in error.rs
            sqlx::query!(
            "INSERT INTO addressobjects (principal, addressbook_id, id, vcf, uid) VALUES (?, ?, ?, ?, ?)",
            principal,
            addressbook_id,
            object_id,
            vcf,
            uid
        )
        })
        .execute(executor)
        .await
        .map_err(crate::Error::from)?;

        Ok(())
    }

    /// Clients may add a deleted contact again under a new name: then the one in the trash bin with
    /// the UID of `object` gets the name `object_id`, as with calendar objects. Nothing happens if
    /// there is a contact with this name.
    ///
    /// For a sharee (`shared_since`) it is [`CopyRule::ForeignUid`] if that contact was deleted
    /// before, or if a live one has the UID: somebody else was faster.
    pub(crate) async fn claim_trashed_object(
        conn: &mut SqliteConnection,
        principal: &str,
        addressbook_id: &str,
        shared_since: Option<NaiveDateTime>,
        object_id: &str,
        object: &AddressObject,
    ) -> Result<(), Error> {
        let uid = uid_of(object);
        if uid.is_empty() {
            return Ok(());
        }
        let name_used = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM addressobjects
                WHERE (principal, addressbook_id, id) = (?, ?, ?)) AS "used!: bool""#,
            principal,
            addressbook_id,
            object_id
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        if name_used {
            return Ok(());
        }
        let same_uid = sqlx::query!(
            r#"SELECT id, deleted_at AS "deleted_at: NaiveDateTime" FROM addressobjects
                WHERE (principal, addressbook_id, uid) = (?, ?, ?)
                ORDER BY deleted_at DESC"#,
            principal,
            addressbook_id,
            uid
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        // The one deleted last
        let Some(trashed) = same_uid.first() else {
            return Ok(());
        };
        let live = same_uid.iter().any(|row| row.deleted_at.is_none());
        let before = |since| trashed.deleted_at.is_some_and(|at| at < since);
        if live || shared_since.is_some_and(before) {
            return match shared_since {
                Some(_) => Err(CopyRule::ForeignUid.into()),
                // The owner's contacts may have the same UID
                None => Ok(()),
            };
        }
        sqlx::query!(
            r#"UPDATE addressobjects SET id = ? WHERE (principal, addressbook_id, id) = (?, ?, ?)"#,
            object_id,
            principal,
            addressbook_id,
            trashed.id
        )
        .execute(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        Ok(())
    }

    async fn delete_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
        use_trashbin: bool,
    ) -> Result<(), rustical_store::Error> {
        if use_trashbin {
            // Deleting it again keeps the time: it decides who may add the object again
            sqlx::query!(
                "UPDATE addressobjects SET deleted_at = coalesce(deleted_at, datetime()), updated_at = datetime() WHERE (principal, addressbook_id, id) = (?, ?, ?)",
                principal,
                addressbook_id,
                object_id
            )
            .execute(executor)
            .await.map_err(crate::Error::from)?;
        } else {
            sqlx::query!(
                "DELETE FROM addressobjects WHERE (principal, addressbook_id, id) = (?, ?, ?)",
                principal,
                addressbook_id,
                object_id
            )
            .execute(executor)
            .await
            .map_err(crate::Error::from)?;
        }
        Ok(())
    }

    async fn restore_object_impl<'e, E: Executor<'e, Database = Sqlite>>(
        executor: E,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
    ) -> Result<(), rustical_store::Error> {
        sqlx::query!(
            r#"UPDATE addressobjects SET deleted_at = NULL, updated_at = datetime() WHERE (principal, addressbook_id, id) = (?, ?, ?)"#,
            principal,
            addressbook_id,
            object_id
        )
        .execute(executor)
        .await.map_err(crate::Error::from)?;
        Ok(())
    }
}

#[async_trait]
impl AddressbookReadStore for SqliteAddressbookStore {
    #[instrument]
    async fn get_addressbook(
        &self,
        principal: &str,
        id: &str,
        show_deleted: bool,
    ) -> Result<Addressbook, rustical_store::Error> {
        Self::get_addressbook_impl(&self.db, principal, id, show_deleted).await
    }

    #[instrument]
    async fn get_addressbooks(
        &self,
        principal: &str,
    ) -> Result<Vec<Addressbook>, rustical_store::Error> {
        Self::get_addressbooks_impl(&self.db, principal).await
    }

    #[instrument]
    async fn get_deleted_addressbooks(
        &self,
        principal: &str,
    ) -> Result<Vec<Addressbook>, rustical_store::Error> {
        Self::get_deleted_addressbooks_impl(&self.db, principal).await
    }

    #[instrument]
    async fn sync_changes(
        &self,
        principal: &str,
        addressbook_id: &str,
        synctoken: i64,
    ) -> Result<(Vec<(String, AddressObject)>, Vec<String>, i64), rustical_store::Error> {
        // One snapshot: a change between reading the log and the token would be lost for the client
        let mut tx = self.db.begin().await.map_err(crate::Error::from)?;
        Self::sync_changes_impl(&mut tx, principal, addressbook_id, synctoken).await
    }

    #[instrument]
    async fn addressbook_metadata(
        &self,
        principal: &str,
        addressbook_id: &str,
    ) -> Result<CollectionMetadata, rustical_store::Error> {
        let mut sizes = vec![];
        let mut deleted_sizes = vec![];
        for (size, deleted) in Self::list_objects_impl(&self.db, principal, addressbook_id).await? {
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
        addressbook_id: &str,
    ) -> Result<Vec<(String, AddressObject)>, rustical_store::Error> {
        let objects = Self::get_objects_impl(&self.db, principal, addressbook_id).await?;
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
        addressbook_id: &str,
        object_id: &str,
        show_deleted: bool,
    ) -> Result<AddressObject, rustical_store::Error> {
        Self::get_object_impl(&self.db, principal, addressbook_id, object_id, show_deleted).await
    }
}

#[async_trait]
impl AddressbookWriteStore for SqliteAddressbookStore {
    #[instrument(skip(addressbook))]
    async fn update_addressbook(
        &self,
        principal: &str,
        id: &str,
        addressbook: Addressbook,
    ) -> Result<(), rustical_store::Error> {
        assert_eq!(principal, &addressbook.principal);
        assert_eq!(id, &addressbook.id);
        Self::update_addressbook_impl(&self.db, principal, id, &addressbook).await
    }

    #[instrument(skip(displayname))]
    async fn rename_addressbook(
        &self,
        principal: &str,
        id: &str,
        displayname: &str,
    ) -> Result<(), rustical_store::Error> {
        let result = sqlx::query!(
            r#"UPDATE addressbooks SET displayname = ? WHERE (principal, id) = (?, ?) AND deleted_at IS NULL"#,
            displayname,
            principal,
            id
        )
        .execute(&self.db)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(rustical_store::Error::NotFound);
        }
        Ok(())
    }

    #[instrument(skip(addressbook), fields(principal = addressbook.principal, id = addressbook.id))]
    async fn insert_addressbook(
        &self,
        addressbook: Addressbook,
    ) -> Result<(), rustical_store::Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        // The name may not be taken by an addressbook shared with this principal
        if addressbook_name_shared(&mut tx, &addressbook.principal, &addressbook.id).await? {
            return Err(Error::AlreadyExists);
        }
        Self::insert_addressbook_impl(&mut *tx, &addressbook).await?;
        let birthday_cal = Self::default_birthday_calendar(addressbook);
        Self::insert_birthday_calendar_impl(&mut *tx, &birthday_cal).await?;
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(())
    }

    #[instrument]
    async fn delete_addressbook(
        &self,
        principal: &str,
        addressbook_id: &str,
        use_trashbin: bool,
    ) -> Result<(), rustical_store::Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        let addressbook =
            match Self::get_addressbook_impl(&mut *tx, principal, addressbook_id, use_trashbin)
                .await
            {
                Ok(addressbook) => Some(addressbook),
                Err(Error::NotFound) => None,
                Err(err) => return Err(err),
            };

        Self::delete_addressbook_impl(&mut *tx, principal, addressbook_id, use_trashbin).await?;
        tx.commit().await.map_err(crate::Error::from)?;

        if let Some(addressbook) = addressbook {
            self.send_push_notification(CollectionOperationInfo::Delete, addressbook.push_topic);
        }

        Ok(())
    }

    #[instrument]
    async fn restore_addressbook(
        &self,
        principal: &str,
        addressbook_id: &str,
    ) -> Result<(), rustical_store::Error> {
        Self::restore_addressbook_impl(&self.db, principal, addressbook_id).await
    }

    #[instrument(skip(object))]
    async fn put_object(
        &self,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
        object: AddressObject,
        overwrite: bool,
    ) -> Result<(), rustical_store::Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        if overwrite {
            Self::claim_trashed_object(
                &mut tx,
                principal,
                addressbook_id,
                None,
                object_id,
                &object,
            )
            .await?;
        }
        Self::put_object_impl(
            &mut *tx,
            principal,
            addressbook_id,
            object_id,
            &object,
            overwrite,
        )
        .await?;

        let sync_token = Self::log_object_operation(
            &mut tx,
            principal,
            addressbook_id,
            object_id,
            ChangeOperation::Add,
        )
        .await
        .map_err(crate::Error::from)?;

        tx.commit().await.map_err(crate::Error::from)?;

        self.send_push_notification(
            CollectionOperationInfo::Content { sync_token },
            self.get_addressbook(principal, addressbook_id, false)
                .await?
                .push_topic,
        );

        Ok(())
    }

    #[instrument]
    async fn delete_object(
        &self,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
        use_trashbin: bool,
    ) -> Result<(), rustical_store::Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        Self::delete_object_impl(&mut *tx, principal, addressbook_id, object_id, use_trashbin)
            .await?;

        let sync_token = Self::log_object_operation(
            &mut tx,
            principal,
            addressbook_id,
            object_id,
            ChangeOperation::Delete,
        )
        .await
        .map_err(crate::Error::from)?;

        tx.commit().await.map_err(crate::Error::from)?;

        self.send_push_notification(
            CollectionOperationInfo::Content { sync_token },
            self.get_addressbook(principal, addressbook_id, false)
                .await?
                .push_topic,
        );
        Ok(())
    }

    #[instrument]
    async fn restore_object(
        &self,
        principal: &str,
        addressbook_id: &str,
        object_id: &str,
    ) -> Result<(), rustical_store::Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        Self::restore_object_impl(&mut *tx, principal, addressbook_id, object_id).await?;

        let sync_token = Self::log_object_operation(
            &mut tx,
            principal,
            addressbook_id,
            object_id,
            ChangeOperation::Add,
        )
        .await
        .map_err(crate::Error::from)?;
        tx.commit().await.map_err(crate::Error::from)?;

        self.send_push_notification(
            CollectionOperationInfo::Content { sync_token },
            self.get_addressbook(principal, addressbook_id, false)
                .await?
                .push_topic,
        );

        Ok(())
    }

    #[instrument(skip(objects))]
    async fn import_addressbook(
        &self,
        addressbook: Addressbook,
        objects: Vec<(String, AddressObject)>,
        merge_existing: bool,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;

        let existing = match Self::get_addressbook_impl(
            &mut *tx,
            &addressbook.principal,
            &addressbook.id,
            true,
        )
        .await
        {
            Ok(addressbook) => Some(addressbook),
            Err(Error::NotFound) => None,
            Err(err) => return Err(err),
        };
        if existing.is_some() && !merge_existing {
            return Err(Error::AlreadyExists);
        }
        if existing.is_none() {
            if addressbook_name_shared(&mut tx, &addressbook.principal, &addressbook.id).await? {
                return Err(Error::AlreadyExists);
            }
            Self::insert_addressbook_impl(&mut *tx, &addressbook).await?;
        }

        let mut sync_token = None;
        for (object_id, object) in objects {
            Self::put_object_impl(
                &mut *tx,
                &addressbook.principal,
                &addressbook.id,
                &object_id,
                &object,
                false,
            )
            .await?;

            sync_token = Some(
                Self::log_object_operation(
                    &mut tx,
                    &addressbook.principal,
                    &addressbook.id,
                    &object_id,
                    ChangeOperation::Add,
                )
                .await?,
            );
        }

        tx.commit().await.map_err(crate::Error::from)?;
        if let Some(sync_token) = sync_token {
            self.send_push_notification(
                CollectionOperationInfo::Content { sync_token },
                self.get_addressbook(&addressbook.principal, &addressbook.id, true)
                    .await?
                    .push_topic,
            );
        }
        Ok(())
    }
}
