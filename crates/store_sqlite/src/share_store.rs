use crate::calendar_store::ObjectColumns;
use crate::{BEGIN_IMMEDIATE, ChangeOperation, SqliteAddressbookStore, SqliteCalendarStore};
use async_trait::async_trait;
use rustical_ical::visibility::{self, Classes, Creator, FULL, HIDDEN, Policy};
use rustical_ical::{AddressObject, CalendarObject};
use rustical_store::{
    Access, AddressbookShare, CalendarShare, CollectionOperation, CollectionOperationInfo,
    CopyRule, Error, PersonalData, Preconditions, ShareRejection, ShareStore, ShareViewUpdate,
};
use sqlx::types::chrono::NaiveDateTime;
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::collections::HashMap;
use tokio::sync::mpsc::Sender;
use tracing::{error_span, instrument, warn};

#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod tests;

/// Calendar ids with this prefix belong to the birthday calendars of addressbooks
const BIRTHDAYS_PREFIX: &str = "_birthdays_";

#[derive(Debug, Clone)]
pub struct SqliteShareStore {
    db: SqlitePool,
    // Push notifications for changes made through shares
    sender: Sender<CollectionOperation>,
}

/// An object somebody created in a calendar shared with it
pub struct AuthoredObject {
    pub owner: String,
    pub cal_id: String,
    pub object_id: String,
    pub public: bool,
}

/// Whom to share with
#[derive(Clone, Copy)]
enum Sharee<'a> {
    Id(&'a str),
    IdOrEmail(&'a str),
}

impl SqliteShareStore {
    #[must_use]
    pub const fn new(db: SqlitePool, sender: Sender<CollectionOperation>) -> Self {
        Self { db, sender }
    }
}

struct CalendarShareRow {
    owner: String,
    cal_id: String,
    sharee: String,
    name: String,
    access: String,
    displayname: Option<String>,
    color: Option<String>,
    order: Option<i64>,
    created_at: NaiveDateTime,
    created_by: Option<String>,
}

impl TryFrom<CalendarShareRow> for CalendarShare {
    type Error = Error;

    fn try_from(row: CalendarShareRow) -> Result<Self, Error> {
        Ok(Self {
            owner: row.owner,
            cal_id: row.cal_id,
            sharee: row.sharee,
            name: row.name,
            access: row.access.parse()?,
            displayname: row.displayname,
            color: row.color,
            order: row.order,
            created_at: row.created_at,
            created_by: row.created_by,
        })
    }
}

struct AddressbookShareRow {
    owner: String,
    addressbook_id: String,
    sharee: String,
    name: String,
    access: String,
    displayname: Option<String>,
    color: Option<String>,
    created_at: NaiveDateTime,
    created_by: Option<String>,
}

impl TryFrom<AddressbookShareRow> for AddressbookShare {
    type Error = Error;

    fn try_from(row: AddressbookShareRow) -> Result<Self, Error> {
        Ok(Self {
            owner: row.owner,
            addressbook_id: row.addressbook_id,
            sharee: row.sharee,
            name: row.name,
            access: row.access.parse()?,
            displayname: row.displayname,
            color: row.color,
            created_at: row.created_at,
            created_by: row.created_by,
        })
    }
}

fn collect<R, T: TryFrom<R, Error = Error>>(rows: Vec<R>) -> Result<Vec<T>, Error> {
    rows.into_iter().map(T::try_from).collect()
}

/// Whether a collection name in the home of `sharee` is already used by a share.
/// Called by the calendar and addressbook stores before they create a collection.
pub async fn calendar_name_shared(
    tx: &mut Transaction<'_, Sqlite>,
    sharee: &str,
    name: &str,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT 1 FROM calendar_shares WHERE (sharee, name) = (?, ?)) AS "taken!: bool""#,
        sharee,
        name
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(crate::Error::from)?)
}

/// See [`calendar_name_shared`]
pub async fn addressbook_name_shared(
    tx: &mut Transaction<'_, Sqlite>,
    sharee: &str,
    name: &str,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS(SELECT 1 FROM addressbook_shares WHERE (sharee, name) = (?, ?)) AS "taken!: bool""#,
        sharee,
        name
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(crate::Error::from)?)
}

/// Sets or removes the e-mail address of a principal; an address another principal had moves
/// to this one (the newest claim of the identity provider wins). The one implementation for the
/// share store and the principal store.
pub async fn set_principal_email(
    db: &SqlitePool,
    principal: &str,
    email: Option<&str>,
) -> Result<(), Error> {
    let mut tx = db
        .begin_with(BEGIN_IMMEDIATE)
        .await
        .map_err(crate::Error::from)?;
    match email.map(str::trim).filter(|email| !email.is_empty()) {
        None => {
            sqlx::query!(
                r#"DELETE FROM principal_emails WHERE principal = ?"#,
                principal
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        Some(email) => {
            let email = email.to_lowercase();
            // The newest claim wins: the identity provider is the authority on addresses
            let moved = sqlx::query!(
                r#"DELETE FROM principal_emails WHERE email = ? AND principal != ?"#,
                email,
                principal
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
            if moved.rows_affected() > 0 {
                warn!("E-mail address {email} moved to principal {principal}");
            }
            sqlx::query!(
                r#"INSERT INTO principal_emails (principal, email) VALUES (?, ?)
                    ON CONFLICT(principal) DO UPDATE SET email = excluded.email"#,
                principal,
                email
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
    }
    tx.commit().await.map_err(crate::Error::from)?;
    Ok(())
}

impl SqliteShareStore {
    /// Resolves a principal id or an e-mail address to a principal id.
    async fn resolve_sharee(
        tx: &mut Transaction<'_, Sqlite>,
        sharee: Sharee<'_>,
    ) -> Result<String, Error> {
        let input = match sharee {
            Sharee::Id(id) => id,
            Sharee::IdOrEmail(input) => input.trim(),
        };
        let by_id = sqlx::query_scalar!(r#"SELECT id FROM principals WHERE id = ?"#, input)
            .fetch_optional(&mut **tx)
            .await
            .map_err(crate::Error::from)?;
        if matches!(sharee, Sharee::Id(_)) {
            return by_id.ok_or_else(|| ShareRejection::UnknownSharee.into());
        }
        let email = input.to_lowercase();
        let by_email = sqlx::query_scalar!(
            r#"SELECT principal FROM principal_emails WHERE email = ?"#,
            email
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?;
        // Nobody can share with an earlier id. But whoever types it means that principal, not
        // somebody else who has it as e-mail address
        let by_name = match by_id {
            None if by_email.is_some() => sqlx::query_scalar!(
                r#"SELECT principal FROM principal_aliases WHERE alias = ?"#,
                input
            )
            .fetch_optional(&mut **tx)
            .await
            .map_err(crate::Error::from)?,
            by_id => by_id,
        };
        match (by_name, by_email) {
            (Some(id), Some(other)) if id != other => Err(ShareRejection::AmbiguousSharee.into()),
            (Some(id), _) | (None, Some(id)) => Ok(id),
            (None, None) => Err(ShareRejection::UnknownSharee.into()),
        }
    }

    /// The rules every share obeys, whatever is shared
    async fn check_sharee(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        sharee: &str,
    ) -> Result<(), Error> {
        if owner == sharee {
            return Err(ShareRejection::Owner.into());
        }
        let member = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM memberships WHERE (principal, member_of) = (?, ?)) AS "member!: bool""#,
            sharee,
            owner
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(crate::Error::from)?;
        if member {
            return Err(ShareRejection::OwnerMember.into());
        }
        Ok(())
    }

    async fn free_calendar_name(
        tx: &mut Transaction<'_, Sqlite>,
        sharee: &str,
        base: &str,
    ) -> Result<String, Error> {
        let mut candidate = base.to_owned();
        for n in 2.. {
            let taken = sqlx::query_scalar!(
                r#"SELECT (
                    EXISTS(SELECT 1 FROM calendars WHERE (principal, id) = (?1, ?2))
                    OR EXISTS(SELECT 1 FROM calendar_shares WHERE (sharee, name) = (?1, ?2))
                ) AS "taken!: bool""#,
                sharee,
                candidate
            )
            .fetch_one(&mut **tx)
            .await
            .map_err(crate::Error::from)?;
            if !taken {
                break;
            }
            candidate = format!("{base}-{n}");
        }
        Ok(candidate)
    }

    async fn free_addressbook_name(
        tx: &mut Transaction<'_, Sqlite>,
        sharee: &str,
        base: &str,
    ) -> Result<String, Error> {
        let mut candidate = base.to_owned();
        for n in 2.. {
            let taken = sqlx::query_scalar!(
                r#"SELECT (
                    EXISTS(SELECT 1 FROM addressbooks WHERE (principal, id) = (?1, ?2))
                    OR EXISTS(SELECT 1 FROM addressbook_shares WHERE (sharee, name) = (?1, ?2))
                ) AS "taken!: bool""#,
                sharee,
                candidate
            )
            .fetch_one(&mut **tx)
            .await
            .map_err(crate::Error::from)?;
            if !taken {
                break;
            }
            candidate = format!("{base}-{n}");
        }
        Ok(candidate)
    }

    async fn get_calendar_share_impl(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        cal_id: &str,
        sharee: &str,
    ) -> Result<Option<CalendarShare>, Error> {
        sqlx::query_as!(
            CalendarShareRow,
            r#"SELECT owner, cal_id, sharee, name, access, displayname, color, "order", created_at AS "created_at: NaiveDateTime", created_by
                FROM calendar_shares WHERE (owner, cal_id, sharee) = (?, ?, ?)"#,
            owner,
            cal_id,
            sharee
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?
        .map(CalendarShare::try_from)
        .transpose()
    }

    async fn get_addressbook_share_impl(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
    ) -> Result<Option<AddressbookShare>, Error> {
        sqlx::query_as!(
            AddressbookShareRow,
            r#"SELECT owner, addressbook_id, sharee, name, access, displayname, color, created_at AS "created_at: NaiveDateTime", created_by
                FROM addressbook_shares WHERE (owner, addressbook_id, sharee) = (?, ?, ?)"#,
            owner,
            addressbook_id,
            sharee
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?
        .map(AddressbookShare::try_from)
        .transpose()
    }

    async fn share_calendar_impl(
        &self,
        owner: &str,
        cal_id: &str,
        sharee: Sharee<'_>,
        access: Access,
        created_by: Option<&str>,
    ) -> Result<CalendarShare, Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        if cal_id.starts_with(BIRTHDAYS_PREFIX) {
            return Err(ShareRejection::NotShareable.into());
        }
        let subscription = sqlx::query_scalar!(
            r#"SELECT subscription_url IS NOT NULL AS "subscription!: bool"
                FROM calendars WHERE (principal, id) = (?, ?) AND deleted_at IS NULL"#,
            owner,
            cal_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        if subscription {
            return Err(ShareRejection::NotShareable.into());
        }
        let sharee = Self::resolve_sharee(&mut tx, sharee).await?;
        Self::check_sharee(&mut tx, owner, &sharee).await?;

        let access_str = access.as_str();
        if Self::get_calendar_share_impl(&mut tx, owner, cal_id, &sharee)
            .await?
            .is_some()
        {
            sqlx::query!(
                r#"UPDATE calendar_shares SET access = ? WHERE (owner, cal_id, sharee) = (?, ?, ?)"#,
                access_str,
                owner,
                cal_id,
                sharee
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        } else {
            let name =
                Self::free_calendar_name(&mut tx, &sharee, &format!("{cal_id}_shared_by_{owner}"))
                    .await?;
            sqlx::query!(
                r#"INSERT INTO calendar_shares (owner, cal_id, sharee, name, access, created_by)
                    VALUES (?, ?, ?, ?, ?, ?)"#,
                owner,
                cal_id,
                sharee,
                name,
                access_str,
                created_by
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        let share = Self::get_calendar_share_impl(&mut tx, owner, cal_id, &sharee)
            .await?
            .ok_or(Error::NotFound)?;
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(share)
    }

    async fn share_addressbook_impl(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: Sharee<'_>,
        access: Access,
        created_by: Option<&str>,
    ) -> Result<AddressbookShare, Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM addressbooks WHERE (principal, id) = (?, ?) AND deleted_at IS NULL) AS "exists!: bool""#,
            owner,
            addressbook_id
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        if !exists {
            return Err(Error::NotFound);
        }
        let sharee = Self::resolve_sharee(&mut tx, sharee).await?;
        Self::check_sharee(&mut tx, owner, &sharee).await?;

        let access_str = access.as_str();
        if Self::get_addressbook_share_impl(&mut tx, owner, addressbook_id, &sharee)
            .await?
            .is_some()
        {
            sqlx::query!(
                r#"UPDATE addressbook_shares SET access = ? WHERE (owner, addressbook_id, sharee) = (?, ?, ?)"#,
                access_str,
                owner,
                addressbook_id,
                sharee
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        } else {
            let name = Self::free_addressbook_name(
                &mut tx,
                &sharee,
                &format!("{addressbook_id}_shared_by_{owner}"),
            )
            .await?;
            sqlx::query!(
                r#"INSERT INTO addressbook_shares (owner, addressbook_id, sharee, name, access, created_by)
                    VALUES (?, ?, ?, ?, ?, ?)"#,
                owner,
                addressbook_id,
                sharee,
                name,
                access_str,
                created_by
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        let share = Self::get_addressbook_share_impl(&mut tx, owner, addressbook_id, &sharee)
            .await?
            .ok_or(Error::NotFound)?;
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(share)
    }
}

#[async_trait]
impl ShareStore for SqliteShareStore {
    #[instrument]
    async fn share_calendar(
        &self,
        owner: &str,
        cal_id: &str,
        sharee: &str,
        access: Access,
        created_by: Option<&str>,
    ) -> Result<CalendarShare, Error> {
        let sharee = Sharee::IdOrEmail(sharee);
        self.share_calendar_impl(owner, cal_id, sharee, access, created_by)
            .await
    }

    #[instrument]
    async fn share_calendar_with_id(
        &self,
        owner: &str,
        cal_id: &str,
        sharee: &str,
        access: Access,
        created_by: Option<&str>,
    ) -> Result<CalendarShare, Error> {
        let sharee = Sharee::Id(sharee);
        self.share_calendar_impl(owner, cal_id, sharee, access, created_by)
            .await
    }

    #[instrument]
    async fn unshare_calendar(&self, owner: &str, cal_id: &str, sharee: &str) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        // The personal alarms end with the share. As in `set_visibility`: a share created again
        // has the same name, and its sharee may sync with a token from before
        let mut changed = Self::personal_data_impl(&mut tx, owner, cal_id, sharee, None).await?;
        changed.retain(|data| data.alarms.is_some());
        let result = sqlx::query!(
            r#"DELETE FROM calendar_shares WHERE (owner, cal_id, sharee) = (?, ?, ?)"#,
            owner,
            cal_id,
            sharee
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        // Private objects stay the sharee's: hidden from the owner, there again if it is shared
        // again. All others are the owner's from now on
        for object in Self::authored_objects(&mut tx, sharee, Some((owner, cal_id))).await? {
            if object.public {
                Self::forget_author(&mut tx, &object).await?;
            }
        }
        for data in &changed {
            SqliteCalendarStore::log_object_operation(
                &mut tx,
                owner,
                cal_id,
                &data.object_id,
                ChangeOperation::Add,
            )
            .await?;
        }
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(())
    }

    #[instrument]
    async fn set_calendar_share_access(
        &self,
        owner: &str,
        cal_id: &str,
        sharee: &str,
        access: Access,
    ) -> Result<(), Error> {
        let access = access.as_str();
        let result = sqlx::query!(
            r#"UPDATE calendar_shares SET access = ? WHERE (owner, cal_id, sharee) = (?, ?, ?)"#,
            access,
            owner,
            cal_id,
            sharee
        )
        .execute(&self.db)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    #[instrument]
    async fn list_calendar_shares(
        &self,
        owner: &str,
        cal_id: &str,
    ) -> Result<Vec<CalendarShare>, Error> {
        collect(
            sqlx::query_as!(
                CalendarShareRow,
                r#"SELECT owner, cal_id, sharee, name, access, displayname, color, "order", created_at AS "created_at: NaiveDateTime", created_by
                    FROM calendar_shares WHERE (owner, cal_id) = (?, ?) ORDER BY sharee"#,
                owner,
                cal_id
            )
            .fetch_all(&self.db)
            .await
            .map_err(crate::Error::from)?,
        )
    }

    #[instrument]
    async fn calendars_shared_with(&self, sharee: &str) -> Result<Vec<CalendarShare>, Error> {
        collect(
            sqlx::query_as!(
                CalendarShareRow,
                r#"SELECT s.owner, s.cal_id, s.sharee, s.name, s.access, s.displayname, s.color, s."order", s.created_at AS "created_at: NaiveDateTime", s.created_by
                    FROM calendar_shares AS s
                    JOIN calendars AS c ON (c.principal, c.id) = (s.owner, s.cal_id)
                    WHERE s.sharee = ? AND c.deleted_at IS NULL
                    ORDER BY s.name"#,
                sharee
            )
            .fetch_all(&self.db)
            .await
            .map_err(crate::Error::from)?,
        )
    }

    #[instrument]
    async fn get_calendar_share(
        &self,
        sharee: &str,
        name: &str,
    ) -> Result<Option<CalendarShare>, Error> {
        sqlx::query_as!(
            CalendarShareRow,
            r#"SELECT s.owner, s.cal_id, s.sharee, s.name, s.access, s.displayname, s.color, s."order", s.created_at AS "created_at: NaiveDateTime", s.created_by
                FROM calendar_shares AS s
                JOIN calendars AS c ON (c.principal, c.id) = (s.owner, s.cal_id)
                WHERE (s.sharee, s.name) = (?, ?) AND c.deleted_at IS NULL"#,
            sharee,
            name
        )
        .fetch_optional(&self.db)
        .await
        .map_err(crate::Error::from)?
        .map(CalendarShare::try_from)
        .transpose()
    }

    #[instrument]
    async fn update_calendar_share_view(
        &self,
        sharee: &str,
        name: &str,
        update: ShareViewUpdate,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM calendar_shares WHERE (sharee, name) = (?, ?)) AS "exists!: bool""#,
            sharee,
            name
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        if !exists {
            return Err(Error::NotFound);
        }
        // Only the changed columns are written
        if let Some(displayname) = update.displayname {
            sqlx::query!(
                r#"UPDATE calendar_shares SET displayname = ? WHERE (sharee, name) = (?, ?)"#,
                displayname,
                sharee,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        if let Some(color) = update.color {
            sqlx::query!(
                r#"UPDATE calendar_shares SET color = ? WHERE (sharee, name) = (?, ?)"#,
                color,
                sharee,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        if let Some(order) = update.order {
            sqlx::query!(
                r#"UPDATE calendar_shares SET "order" = ? WHERE (sharee, name) = (?, ?)"#,
                order,
                sharee,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(())
    }

    #[instrument]
    async fn share_addressbook(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
        access: Access,
        created_by: Option<&str>,
    ) -> Result<AddressbookShare, Error> {
        let sharee = Sharee::IdOrEmail(sharee);
        self.share_addressbook_impl(owner, addressbook_id, sharee, access, created_by)
            .await
    }

    #[instrument]
    async fn share_addressbook_with_id(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
        access: Access,
        created_by: Option<&str>,
    ) -> Result<AddressbookShare, Error> {
        let sharee = Sharee::Id(sharee);
        self.share_addressbook_impl(owner, addressbook_id, sharee, access, created_by)
            .await
    }

    #[instrument]
    async fn unshare_addressbook(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
    ) -> Result<(), Error> {
        let result = sqlx::query!(
            r#"DELETE FROM addressbook_shares WHERE (owner, addressbook_id, sharee) = (?, ?, ?)"#,
            owner,
            addressbook_id,
            sharee
        )
        .execute(&self.db)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    #[instrument]
    async fn set_addressbook_share_access(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
        access: Access,
    ) -> Result<(), Error> {
        let access = access.as_str();
        let result = sqlx::query!(
            r#"UPDATE addressbook_shares SET access = ? WHERE (owner, addressbook_id, sharee) = (?, ?, ?)"#,
            access,
            owner,
            addressbook_id,
            sharee
        )
        .execute(&self.db)
        .await
        .map_err(crate::Error::from)?;
        if result.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    #[instrument]
    async fn list_addressbook_shares(
        &self,
        owner: &str,
        addressbook_id: &str,
    ) -> Result<Vec<AddressbookShare>, Error> {
        collect(
            sqlx::query_as!(
                AddressbookShareRow,
                r#"SELECT owner, addressbook_id, sharee, name, access, displayname, color, created_at AS "created_at: NaiveDateTime", created_by
                    FROM addressbook_shares WHERE (owner, addressbook_id) = (?, ?) ORDER BY sharee"#,
                owner,
                addressbook_id
            )
            .fetch_all(&self.db)
            .await
            .map_err(crate::Error::from)?,
        )
    }

    #[instrument]
    async fn addressbooks_shared_with(&self, sharee: &str) -> Result<Vec<AddressbookShare>, Error> {
        collect(
            sqlx::query_as!(
                AddressbookShareRow,
                r#"SELECT s.owner, s.addressbook_id, s.sharee, s.name, s.access, s.displayname, s.color, s.created_at AS "created_at: NaiveDateTime", s.created_by
                    FROM addressbook_shares AS s
                    JOIN addressbooks AS a ON (a.principal, a.id) = (s.owner, s.addressbook_id)
                    WHERE s.sharee = ? AND a.deleted_at IS NULL
                    ORDER BY s.name"#,
                sharee
            )
            .fetch_all(&self.db)
            .await
            .map_err(crate::Error::from)?,
        )
    }

    #[instrument]
    async fn get_addressbook_share(
        &self,
        sharee: &str,
        name: &str,
    ) -> Result<Option<AddressbookShare>, Error> {
        sqlx::query_as!(
            AddressbookShareRow,
            r#"SELECT s.owner, s.addressbook_id, s.sharee, s.name, s.access, s.displayname, s.color, s.created_at AS "created_at: NaiveDateTime", s.created_by
                FROM addressbook_shares AS s
                JOIN addressbooks AS a ON (a.principal, a.id) = (s.owner, s.addressbook_id)
                WHERE (s.sharee, s.name) = (?, ?) AND a.deleted_at IS NULL"#,
            sharee,
            name
        )
        .fetch_optional(&self.db)
        .await
        .map_err(crate::Error::from)?
        .map(AddressbookShare::try_from)
        .transpose()
    }

    #[instrument]
    async fn update_addressbook_share_view(
        &self,
        sharee: &str,
        name: &str,
        update: ShareViewUpdate,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM addressbook_shares WHERE (sharee, name) = (?, ?)) AS "exists!: bool""#,
            sharee,
            name
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        if !exists {
            return Err(Error::NotFound);
        }
        if let Some(displayname) = update.displayname {
            sqlx::query!(
                r#"UPDATE addressbook_shares SET displayname = ? WHERE (sharee, name) = (?, ?)"#,
                displayname,
                sharee,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        if let Some(color) = update.color {
            sqlx::query!(
                r#"UPDATE addressbook_shares SET color = ? WHERE (sharee, name) = (?, ?)"#,
                color,
                sharee,
                name
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        tx.commit().await.map_err(crate::Error::from)?;
        Ok(())
    }

    #[instrument]
    async fn set_principal_email(&self, principal: &str, email: Option<&str>) -> Result<(), Error> {
        set_principal_email(&self.db, principal, email).await
    }

    #[instrument]
    async fn principal_email(&self, principal: &str) -> Result<Option<String>, Error> {
        Ok(sqlx::query_scalar!(
            r#"SELECT email FROM principal_emails WHERE principal = ?"#,
            principal
        )
        .fetch_optional(&self.db)
        .await
        .map_err(crate::Error::from)?)
    }

    #[instrument]
    async fn resolve_email(&self, email: &str) -> Result<Option<String>, Error> {
        let email = email.trim().to_lowercase();
        Ok(sqlx::query_scalar!(
            r#"SELECT principal FROM principal_emails WHERE email = ?"#,
            email
        )
        .fetch_optional(&self.db)
        .await
        .map_err(crate::Error::from)?)
    }

    #[instrument]
    async fn get_visibility(&self, owner: &str, cal_id: &str) -> Result<Policy, Error> {
        let mut conn = self.db.acquire().await.map_err(crate::Error::from)?;
        Self::get_visibility_impl(&mut conn, owner, cal_id).await
    }

    #[instrument]
    async fn set_visibility(&self, owner: &str, cal_id: &str, policy: Policy) -> Result<(), Error> {
        let policy =
            Policy::new(policy.private, policy.confidential).ok_or(Error::InvalidVisibility)?;
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        let calendar = sqlx::query!(
            r#"SELECT push_topic FROM calendars
                WHERE (principal, id) = (?, ?) AND deleted_at IS NULL"#,
            owner,
            cal_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        let old = Self::get_visibility_impl(&mut tx, owner, cal_id).await?;
        if old == policy {
            return Ok(());
        }
        sqlx::query!(
            r#"INSERT INTO calendar_visibility (principal, cal_id, private, confidential) VALUES (?, ?, ?, ?)
                ON CONFLICT(principal, cal_id) DO UPDATE SET (private, confidential) = (excluded.private, excluded.confidential)"#,
            owner,
            cal_id,
            policy.private,
            policy.confidential
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;

        // Every object whose view changes is logged, shared now or not: a share ended and
        // created again has the same name, and its sharee may sync with a token from before.
        // Only objects with a CLASS other than PUBLIC are parsed, the text test is cheap.
        let objects = sqlx::query!(
            r#"SELECT id, ics FROM calendarobjects
                WHERE (principal, cal_id) = (?, ?) AND deleted_at IS NULL"#,
            owner,
            cal_id
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let changed: Vec<String> = objects
            .into_iter()
            .filter(|object| {
                visibility::may_depend_on_policy(&object.ics) && {
                    let classes = Classes::of(&object.ics);
                    classes.level(old) != classes.level(policy)
                }
            })
            .map(|object| object.id)
            .collect();
        let mut sync_token = None;
        for object_id in &changed {
            sync_token = Some(
                SqliteCalendarStore::log_object_operation(
                    &mut tx,
                    owner,
                    cal_id,
                    object_id,
                    ChangeOperation::Add,
                )
                .await?,
            );
        }
        tx.commit().await.map_err(crate::Error::from)?;
        if let Some(sync_token) = sync_token {
            self.notify(calendar.push_topic, sync_token);
        }
        Ok(())
    }

    #[instrument]
    async fn personal_data(
        &self,
        owner: &str,
        cal_id: &str,
        viewer: &str,
        object_id: Option<&str>,
    ) -> Result<Vec<PersonalData>, Error> {
        let mut conn = self.db.acquire().await.map_err(crate::Error::from)?;
        Self::personal_data_impl(&mut conn, owner, cal_id, viewer, object_id).await
    }

    #[instrument(skip(object))]
    async fn put_copy_object(
        &self,
        owner: &str,
        cal_id: &str,
        sharee: &str,
        object_id: &str,
        object: CalendarObject,
        preconditions: Preconditions<'_>,
    ) -> Result<Option<String>, Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        Self::check_calendar_write(&mut tx, owner, cal_id, sharee).await?;
        let topic = Self::writable_calendar(&mut tx, owner, cal_id).await?;
        let policy = Self::get_visibility_impl(&mut tx, owner, cal_id).await?;
        let uid = object.get_uid();
        // Clients may undo their deletion under a new name: then the object moves there
        sqlx::query!(
            r#"UPDATE calendarobjects AS o SET id = ?1
                WHERE (o.principal, o.cal_id, o.uid) = (?2, ?3, ?4) AND o.id != ?1
                    AND EXISTS (
                        SELECT 1 FROM calendar_object_sharees AS p
                            WHERE (p.owner, p.cal_id, p.object_id, p.uid) = (o.principal, o.cal_id, o.id, o.uid)
                            AND p.sharee = ?5 AND p.trashed_at = o.deleted_at)
                    AND NOT EXISTS (
                        SELECT 1 FROM calendarobjects WHERE (principal, cal_id, id) = (?2, ?3, ?1))"#,
            object_id,
            owner,
            cal_id,
            uid,
            sharee
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let row = sqlx::query!(
            r#"SELECT o.uid, o.ics, o.deleted_at IS NOT NULL AS "deleted!: bool",
                    p.trashed_at IS NOT NULL AND p.trashed_at = o.deleted_at AS "own_deletion!: bool"
                FROM calendarobjects AS o
                LEFT JOIN calendar_object_sharees AS p
                    ON (p.owner, p.cal_id, p.object_id, p.uid) = (o.principal, o.cal_id, o.id, o.uid)
                    AND p.sharee = ?
                WHERE (o.principal, o.cal_id, o.id) = (?, ?, ?)"#,
            sharee,
            owner,
            cal_id,
            object_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let personal =
            Self::personal_data_impl(&mut tx, owner, cal_id, sharee, Some(object_id)).await?;
        let personal = personal.first();
        // Who creates an object always sees it, also as CLASS:PRIVATE
        let creator = match &row {
            None => Creator::Viewer,
            Some(_) => personal.map_or(Creator::Owner, |data| data.creator),
        };

        let stored = match row {
            // What the owner moved to the trash bin is never overwritten nor revived
            Some(row) if row.deleted && !row.own_deletion => {
                return Err(CopyRule::TrashHref.into());
            }
            Some(row) => {
                let stored = CalendarObject::from_ics(row.ics)?;
                if visibility::personal_level(&stored, policy, creator) < FULL {
                    return Err(CopyRule::Level.into());
                }
                let seen = if row.deleted {
                    // Undo of the sharee's own deletion: for it there is no object now
                    None
                } else {
                    visibility::personal_view(
                        &stored,
                        policy,
                        creator,
                        personal.and_then(|data| data.alarms.as_deref()),
                    )
                };
                preconditions.check(seen.as_ref().map(CalendarObject::get_etag).as_deref())?;
                if object.get_uid() != row.uid {
                    return Err(CopyRule::UidChanged.into());
                }
                // It would hide the object from the others, also from who created it, or show it
                if creator != Creator::Viewer
                    && !Classes::of(object.get_ics()).same_class(Classes::of(stored.get_ics()))
                {
                    return Err(CopyRule::Class.into());
                }
                Some(stored)
            }
            None => {
                preconditions.check(None)?;
                let uid = object.get_uid();
                let taken = sqlx::query_scalar!(
                    r#"SELECT EXISTS(SELECT 1 FROM calendarobjects WHERE (principal, cal_id, uid) = (?, ?, ?)) AS "taken!: bool""#,
                    owner,
                    cal_id,
                    uid
                )
                .fetch_one(&mut *tx)
                .await
                .map_err(crate::Error::from)?;
                if taken {
                    return Err(CopyRule::ForeignUid.into());
                }
                None
            }
        };

        // The alarms in the object are the owner's and kept; those sent are the sharee's own
        let alarms = visibility::alarms_of(&object);
        let merged = visibility::with_stored_alarms(&object, stored.as_ref()).ok_or_else(|| {
            Error::Other(
                std::io::Error::other(format!("calendar object {object_id} cannot be merged"))
                    .into(),
            )
        })?;
        let ObjectColumns {
            uid,
            ics,
            first_occurence,
            last_occurence,
            etag,
            object_type,
        } = ObjectColumns::of(&merged);
        let written = if stored.is_some() {
            sqlx::query!(
                r#"UPDATE calendarobjects
                    SET uid = ?, ics = ?, first_occurence = date(?), last_occurence = date(?), etag = ?, object_type = ?, updated_at = datetime(), deleted_at = NULL
                    WHERE (principal, cal_id, id) = (?, ?, ?)"#,
                uid,
                ics,
                first_occurence,
                last_occurence,
                etag,
                object_type,
                owner,
                cal_id,
                object_id
            )
            .execute(&mut *tx)
            .await
        } else {
            sqlx::query!(
                r#"INSERT INTO calendarobjects (principal, cal_id, id, uid, ics, first_occurence, last_occurence, etag, object_type)
                    VALUES (?, ?, ?, ?, ?, date(?), date(?), ?, ?)"#,
                owner,
                cal_id,
                object_id,
                uid,
                ics,
                first_occurence,
                last_occurence,
                etag,
                object_type
            )
            .execute(&mut *tx)
            .await
        };
        match written.map_err(crate::Error::from).map_err(Error::from) {
            // The checks above make this impossible; the database stays the second guard
            Err(Error::AlreadyExists) => return Err(CopyRule::ForeignUid.into()),
            Err(err) => return Err(err),
            Ok(_) => {}
        }
        sqlx::query!(
            r#"INSERT INTO calendar_object_sharees (owner, cal_id, object_id, sharee, "uid", alarms)
                VALUES (?, ?, ?, ?, ?, ?)
                ON CONFLICT (owner, cal_id, sharee, object_id) DO UPDATE
                SET "uid" = excluded."uid", alarms = excluded.alarms, trashed_at = NULL"#,
            owner,
            cal_id,
            object_id,
            sharee,
            uid,
            alarms
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        if stored.is_none() {
            sqlx::query!(
                r#"INSERT INTO calendar_object_authors (owner, cal_id, object_id, "uid", author)
                    VALUES (?, ?, ?, ?, ?)"#,
                owner,
                cal_id,
                object_id,
                uid,
                sharee
            )
            .execute(&mut *tx)
            .await
            .map_err(crate::Error::from)?;
        }
        let sync_token = SqliteCalendarStore::log_object_operation(
            &mut tx,
            owner,
            cal_id,
            object_id,
            ChangeOperation::Add,
        )
        .await?;
        tx.commit().await.map_err(crate::Error::from)?;
        self.notify(topic, sync_token);

        let seen = visibility::personal_view(&merged, policy, creator, alarms.as_deref());
        Ok(seen
            .filter(|seen| seen.get_ics() == object.get_ics())
            .map(|seen| seen.get_etag()))
    }

    #[instrument]
    async fn delete_copy_object(
        &self,
        owner: &str,
        cal_id: &str,
        sharee: &str,
        object_id: &str,
        preconditions: Preconditions<'_>,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        Self::check_calendar_write(&mut tx, owner, cal_id, sharee).await?;
        let topic = Self::writable_calendar(&mut tx, owner, cal_id).await?;
        let policy = Self::get_visibility_impl(&mut tx, owner, cal_id).await?;
        let ics = sqlx::query_scalar!(
            r#"SELECT ics FROM calendarobjects
                WHERE (principal, cal_id, id) = (?, ?, ?) AND deleted_at IS NULL"#,
            owner,
            cal_id,
            object_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        let stored = CalendarObject::from_ics(ics)?;
        let personal =
            Self::personal_data_impl(&mut tx, owner, cal_id, sharee, Some(object_id)).await?;
        let personal = personal.first();
        let creator = personal.map_or(Creator::Owner, |data| data.creator);
        match visibility::personal_level(&stored, policy, creator) {
            HIDDEN => return Err(Error::NotFound),
            FULL => {}
            _ => return Err(CopyRule::Level.into()),
        }
        let seen = visibility::personal_view(
            &stored,
            policy,
            creator,
            personal.and_then(|data| data.alarms.as_deref()),
        );
        preconditions.check(seen.as_ref().map(CalendarObject::get_etag).as_deref())?;
        // Always into the owner's trash bin
        sqlx::query!(
            r#"UPDATE calendarobjects SET deleted_at = datetime(), updated_at = datetime()
                WHERE (principal, cal_id, id) = (?, ?, ?)"#,
            owner,
            cal_id,
            object_id
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        // Only who deleted an object last can undo that
        sqlx::query!(
            r#"UPDATE calendar_object_sharees SET trashed_at = NULL
                WHERE (owner, cal_id, object_id) = (?, ?, ?)"#,
            owner,
            cal_id,
            object_id
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        // So that the sharee, and only it, can undo this
        sqlx::query!(
            r#"INSERT INTO calendar_object_sharees (owner, cal_id, object_id, sharee, "uid", trashed_at)
                SELECT principal, cal_id, id, ?, "uid", deleted_at FROM calendarobjects
                    WHERE (principal, cal_id, id) = (?, ?, ?)
                ON CONFLICT (owner, cal_id, sharee, object_id) DO UPDATE
                SET alarms = CASE WHEN "uid" = excluded."uid" THEN alarms END,
                    "uid" = excluded."uid",
                    trashed_at = excluded.trashed_at"#,
            sharee,
            owner,
            cal_id,
            object_id
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let sync_token = SqliteCalendarStore::log_object_operation(
            &mut tx,
            owner,
            cal_id,
            object_id,
            ChangeOperation::Delete,
        )
        .await?;
        tx.commit().await.map_err(crate::Error::from)?;
        self.notify(topic, sync_token);
        Ok(())
    }

    #[instrument(skip(object))]
    async fn put_copy_address_object(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
        object_id: &str,
        object: AddressObject,
        preconditions: Preconditions<'_>,
    ) -> Result<Option<String>, Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        Self::check_addressbook_write(&mut tx, owner, addressbook_id, sharee).await?;
        let topic = Self::live_addressbook(&mut tx, owner, addressbook_id).await?;
        Self::claim_trashed_contact(&mut tx, owner, addressbook_id, sharee, object_id, &object)
            .await?;
        let row = sqlx::query!(
            r#"SELECT o.vcf, o.deleted_at IS NOT NULL AS "deleted!: bool",
                    p.trashed_at IS NOT NULL AND p.trashed_at = o.deleted_at AS "own_deletion!: bool"
                FROM addressobjects AS o
                LEFT JOIN addressbook_object_sharees AS p
                    ON (p.owner, p.addressbook_id, p.object_id) = (o.principal, o.addressbook_id, o.id)
                    AND p.sharee = ?
                WHERE (o.principal, o.addressbook_id, o.id) = (?, ?, ?)"#,
            sharee,
            owner,
            addressbook_id,
            object_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let vcf = object.get_vcf();
        match row {
            Some(row) if row.deleted && !row.own_deletion => {
                return Err(CopyRule::TrashHref.into());
            }
            Some(row) => {
                let stored = AddressObject::from_vcf(row.vcf)?;
                // Undo of the sharee's own deletion: for it there is no contact now
                let seen = (!row.deleted).then(|| stored.get_etag());
                preconditions.check(seen.as_deref())?;
                sqlx::query!(
                    r#"UPDATE addressobjects SET vcf = ?, updated_at = datetime(), deleted_at = NULL
                        WHERE (principal, addressbook_id, id) = (?, ?, ?)"#,
                    vcf,
                    owner,
                    addressbook_id,
                    object_id
                )
                .execute(&mut *tx)
                .await
                .map_err(crate::Error::from)?;
            }
            None => {
                preconditions.check(None)?;
                let inserted = sqlx::query!(
                    r#"INSERT INTO addressobjects (principal, addressbook_id, id, vcf) VALUES (?, ?, ?, ?)"#,
                    owner,
                    addressbook_id,
                    object_id,
                    vcf
                )
                .execute(&mut *tx)
                .await
                .map_err(crate::Error::from)
                .map_err(Error::from);
                match inserted {
                    Err(Error::AlreadyExists) => return Err(CopyRule::TrashHref.into()),
                    Err(err) => return Err(err),
                    Ok(_) => {}
                }
            }
        }
        // The contact is live: there is no deletion to undo anymore
        sqlx::query!(
            r#"DELETE FROM addressbook_object_sharees
                WHERE (owner, addressbook_id, object_id, sharee) = (?, ?, ?, ?)"#,
            owner,
            addressbook_id,
            object_id,
            sharee
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let sync_token = SqliteAddressbookStore::log_object_operation(
            &mut tx,
            owner,
            addressbook_id,
            object_id,
            ChangeOperation::Add,
        )
        .await?;
        tx.commit().await.map_err(crate::Error::from)?;
        self.notify(topic, sync_token);
        Ok(Some(object.get_etag()))
    }

    #[instrument]
    async fn delete_copy_address_object(
        &self,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
        object_id: &str,
        preconditions: Preconditions<'_>,
    ) -> Result<(), Error> {
        let mut tx = self
            .db
            .begin_with(BEGIN_IMMEDIATE)
            .await
            .map_err(crate::Error::from)?;
        Self::check_addressbook_write(&mut tx, owner, addressbook_id, sharee).await?;
        let topic = Self::live_addressbook(&mut tx, owner, addressbook_id).await?;
        let vcf = sqlx::query_scalar!(
            r#"SELECT vcf FROM addressobjects
                WHERE (principal, addressbook_id, id) = (?, ?, ?) AND deleted_at IS NULL"#,
            owner,
            addressbook_id,
            object_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        let stored = AddressObject::from_vcf(vcf)?;
        preconditions.check(Some(&stored.get_etag()))?;
        sqlx::query!(
            r#"UPDATE addressobjects SET deleted_at = datetime(), updated_at = datetime()
                WHERE (principal, addressbook_id, id) = (?, ?, ?)"#,
            owner,
            addressbook_id,
            object_id
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        // Only who deleted a contact last can undo that
        sqlx::query!(
            r#"DELETE FROM addressbook_object_sharees
                WHERE (owner, addressbook_id, object_id) = (?, ?, ?)"#,
            owner,
            addressbook_id,
            object_id
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        // So that the sharee, and only it, can undo this
        sqlx::query!(
            r#"INSERT INTO addressbook_object_sharees (owner, addressbook_id, object_id, sharee, trashed_at)
                SELECT principal, addressbook_id, id, ?, deleted_at FROM addressobjects
                    WHERE (principal, addressbook_id, id) = (?, ?, ?)
                ON CONFLICT (owner, addressbook_id, sharee, object_id) DO UPDATE
                SET trashed_at = excluded.trashed_at"#,
            sharee,
            owner,
            addressbook_id,
            object_id
        )
        .execute(&mut *tx)
        .await
        .map_err(crate::Error::from)?;
        let sync_token = SqliteAddressbookStore::log_object_operation(
            &mut tx,
            owner,
            addressbook_id,
            object_id,
            ChangeOperation::Delete,
        )
        .await?;
        tx.commit().await.map_err(crate::Error::from)?;
        self.notify(topic, sync_token);
        Ok(())
    }
}

impl SqliteShareStore {
    fn notify(&self, topic: String, sync_token: String) {
        if let Err(err) = self.sender.try_send(CollectionOperation {
            topic,
            data: CollectionOperationInfo::Content { sync_token },
        }) {
            error_span!(
                "Error trying to send update notification:",
                err = format!("{err}"),
            );
        }
    }

    /// Undo of a deletion under a new name, as for calendar objects: a contact with the UID of
    /// `object` that `sharee` moved to the trash bin gets the name `object_id`. If somebody else
    /// deleted it, it stays deleted ([`CopyRule::ForeignUid`]).
    async fn claim_trashed_contact(
        conn: &mut SqliteConnection,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
        object_id: &str,
        object: &AddressObject,
    ) -> Result<(), Error> {
        let Some(uid) = object.get_uid() else {
            return Ok(());
        };
        let name_used = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM addressobjects
                WHERE (principal, addressbook_id, id) = (?, ?, ?)) AS "used!: bool""#,
            owner,
            addressbook_id,
            object_id
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        if name_used {
            return Ok(());
        }
        // The UID is only in the text of a contact: its start selects the few to parse. It is
        // short and plain enough to be neither folded nor escaped there
        let start: String = uid
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || "-:.@_".contains(*c))
            .take(30)
            .collect();
        let trashed = sqlx::query!(
            r#"SELECT o.id, o.vcf,
                    p.trashed_at IS NOT NULL AND p.trashed_at = o.deleted_at AS "own_deletion!: bool"
                FROM addressobjects AS o
                LEFT JOIN addressbook_object_sharees AS p
                    ON (p.owner, p.addressbook_id, p.object_id) = (o.principal, o.addressbook_id, o.id)
                    AND p.sharee = ?
                WHERE (o.principal, o.addressbook_id) = (?, ?) AND o.deleted_at IS NOT NULL
                    AND instr(o.vcf, ?) > 0
                ORDER BY o.deleted_at DESC"#,
            sharee,
            owner,
            addressbook_id,
            start
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        let trashed: Vec<_> = trashed
            .into_iter()
            .filter(|row| {
                AddressObject::from_vcf(row.vcf.clone())
                    .is_ok_and(|stored| stored.get_uid() == Some(uid))
            })
            .collect();
        let Some(own) = trashed.iter().find(|row| row.own_deletion) else {
            return if trashed.is_empty() {
                Ok(())
            } else {
                Err(CopyRule::ForeignUid.into())
            };
        };
        sqlx::query!(
            r#"UPDATE addressobjects SET id = ? WHERE (principal, addressbook_id, id) = (?, ?, ?)"#,
            object_id,
            owner,
            addressbook_id,
            own.id
        )
        .execute(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        Ok(())
    }

    async fn personal_data_impl(
        conn: &mut SqliteConnection,
        owner: &str,
        cal_id: &str,
        viewer: &str,
        object_id: Option<&str>,
    ) -> Result<Vec<PersonalData>, Error> {
        // Only for the object the data was stored for: its name may be used by another one now
        let rows = sqlx::query!(
            r#"SELECT o.id AS "object_id!", a.author AS "author?: String", NULL AS "alarms?: String"
                FROM calendar_object_authors AS a
                JOIN calendarobjects AS o
                    ON (o.principal, o.cal_id, o.id, o.uid) = (a.owner, a.cal_id, a.object_id, a.uid)
                WHERE (a.owner, a.cal_id) = (?1, ?2) AND (?4 IS NULL OR a.object_id = ?4)
            UNION ALL
            SELECT o.id, NULL, p.alarms
                FROM calendar_object_sharees AS p
                JOIN calendarobjects AS o
                    ON (o.principal, o.cal_id, o.id, o.uid) = (p.owner, p.cal_id, p.object_id, p.uid)
                WHERE (p.owner, p.cal_id, p.sharee) = (?1, ?2, ?3)
                    AND (?4 IS NULL OR p.object_id = ?4)
                    AND p.alarms IS NOT NULL"#,
            owner,
            cal_id,
            viewer,
            object_id
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        let mut objects: HashMap<String, PersonalData> = HashMap::with_capacity(rows.len());
        for row in rows {
            let data = objects
                .entry(row.object_id)
                .or_insert_with_key(|object_id| PersonalData {
                    object_id: object_id.clone(),
                    creator: Creator::Owner,
                    alarms: None,
                });
            if let Some(author) = row.author {
                data.creator = if author == viewer {
                    Creator::Viewer
                } else {
                    Creator::Other
                };
            }
            if row.alarms.is_some() {
                data.alarms = row.alarms;
            }
        }
        Ok(objects.into_values().collect())
    }

    /// What `author` created through shares, also in trash bins, in all calendars or only one
    /// (owner, id)
    pub(crate) async fn authored_objects(
        conn: &mut SqliteConnection,
        author: &str,
        calendar: Option<(&str, &str)>,
    ) -> Result<Vec<AuthoredObject>, Error> {
        let (owner, cal_id) = calendar.unzip();
        let rows = sqlx::query!(
            r#"SELECT o.principal, o.cal_id, o.id, o.ics FROM calendar_object_authors AS a
                JOIN calendarobjects AS o
                    ON (o.principal, o.cal_id, o.id, o.uid) = (a.owner, a.cal_id, a.object_id, a.uid)
                WHERE a.author = ?1 AND (?2 IS NULL OR (a.owner, a.cal_id) = (?2, ?3))"#,
            author,
            owner,
            cal_id
        )
        .fetch_all(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        Ok(rows
            .into_iter()
            .map(|row| AuthoredObject {
                public: Classes::of(&row.ics).is_public(),
                owner: row.principal,
                cal_id: row.cal_id,
                object_id: row.id,
            })
            .collect())
    }

    /// Makes an object of a sharee one of the owner
    async fn forget_author(
        conn: &mut SqliteConnection,
        object: &AuthoredObject,
    ) -> Result<(), Error> {
        sqlx::query!(
            r#"DELETE FROM calendar_object_authors WHERE (owner, cal_id, object_id) = (?, ?, ?)"#,
            object.owner,
            object.cal_id,
            object.object_id
        )
        .execute(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        Ok(())
    }

    async fn get_visibility_impl(
        conn: &mut SqliteConnection,
        owner: &str,
        cal_id: &str,
    ) -> Result<Policy, Error> {
        let row = sqlx::query!(
            r#"SELECT private AS "private: u8", confidential AS "confidential: u8"
                FROM calendar_visibility WHERE (principal, cal_id) = (?, ?)"#,
            owner,
            cal_id
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(crate::Error::from)?;
        Ok(row
            .and_then(|row| Policy::new(row.private, row.confidential))
            .unwrap_or_default())
    }

    /// That `sharee` still has write access to the calendar, checked in the transaction of the
    /// write: [`Error::NotFound`] if the share is gone, [`Error::Forbidden`] if it only reads
    async fn check_calendar_write(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        cal_id: &str,
        sharee: &str,
    ) -> Result<(), Error> {
        let access = sqlx::query_scalar!(
            r#"SELECT access FROM calendar_shares WHERE (owner, cal_id, sharee) = (?, ?, ?)"#,
            owner,
            cal_id,
            sharee
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        match access.parse()? {
            Access::Write => Ok(()),
            Access::Read => Err(Error::Forbidden),
        }
    }

    /// See [`Self::check_calendar_write`]
    async fn check_addressbook_write(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        addressbook_id: &str,
        sharee: &str,
    ) -> Result<(), Error> {
        let access = sqlx::query_scalar!(
            r#"SELECT access FROM addressbook_shares WHERE (owner, addressbook_id, sharee) = (?, ?, ?)"#,
            owner,
            addressbook_id,
            sharee
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        match access.parse()? {
            Access::Write => Ok(()),
            Access::Read => Err(Error::Forbidden),
        }
    }

    /// The push topic of a live calendar that takes objects
    async fn writable_calendar(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        cal_id: &str,
    ) -> Result<String, Error> {
        let calendar = sqlx::query!(
            r#"SELECT push_topic, subscription_url IS NOT NULL AS "subscription!: bool"
                FROM calendars WHERE (principal, id) = (?, ?) AND deleted_at IS NULL"#,
            owner,
            cal_id
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)?;
        if calendar.subscription {
            return Err(Error::ReadOnly);
        }
        Ok(calendar.push_topic)
    }

    /// The push topic of a live addressbook
    async fn live_addressbook(
        tx: &mut Transaction<'_, Sqlite>,
        owner: &str,
        addressbook_id: &str,
    ) -> Result<String, Error> {
        sqlx::query_scalar!(
            r#"SELECT push_topic FROM addressbooks WHERE (principal, id) = (?, ?) AND deleted_at IS NULL"#,
            owner,
            addressbook_id
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(crate::Error::from)?
        .ok_or(Error::NotFound)
    }
}
