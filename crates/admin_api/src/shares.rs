use crate::{
    AdminState,
    collections::Kind,
    error::{ApiError, ErrorCode, Result},
    extract::{Json, Path},
};
use axum::extract::State;
use chrono::{DateTime, Utc};
use http::StatusCode;
use rustical_store::{Access, AddressbookShare, CalendarShare, Error};
use serde::{Deserialize, Serialize};
use tracing::info;

/// How the sharee calls and colours the collection is not part of it: that is their own
#[derive(Serialize)]
pub struct Share {
    sharee: String,
    access: Access,
    /// The id of the collection in the home of the sharee
    collection: String,
    created_at: DateTime<Utc>,
}

impl From<CalendarShare> for Share {
    fn from(share: CalendarShare) -> Self {
        Self {
            sharee: share.sharee,
            access: share.access,
            collection: share.name,
            created_at: share.created_at.and_utc(),
        }
    }
}

impl From<AddressbookShare> for Share {
    fn from(share: AddressbookShare) -> Self {
        Self {
            sharee: share.sharee,
            access: share.access,
            collection: share.name,
            created_at: share.created_at.and_utc(),
        }
    }
}

#[derive(Serialize)]
pub struct ShareList {
    shares: Vec<Share>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AccessLevel {
    Read,
    Write,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareAccess {
    access: AccessLevel,
}

impl From<ShareAccess> for Access {
    fn from(ShareAccess { access }: ShareAccess) -> Self {
        match access {
            AccessLevel::Read => Self::Read,
            AccessLevel::Write => Self::Write,
        }
    }
}

fn no_share() -> ApiError {
    ApiError::new(
        ErrorCode::ShareNotFound,
        "The collection is not shared with this account",
    )
}

impl AdminState {
    async fn shares_of(&self, account: &str, kind: Kind, id: &str) -> Result<Vec<Share>> {
        Ok(match kind {
            Kind::Calendar => self
                .shares
                .list_calendar_shares(account, id)
                .await?
                .into_iter()
                .map(Share::from)
                .collect(),
            Kind::Addressbook => self
                .shares
                .list_addressbook_shares(account, id)
                .await?
                .into_iter()
                .map(Share::from)
                .collect(),
        })
    }
}

pub async fn list(
    State(state): State<AdminState>,
    Path((account, kind, id)): Path<(String, Kind, String)>,
) -> Result<axum::Json<ShareList>> {
    state.check_collection(&account, kind, &id).await?;
    let shares = state.shares_of(&account, kind, &id).await?;
    Ok(axum::Json(ShareList { shares }))
}

pub async fn share(
    State(state): State<AdminState>,
    Path((account, kind, id, sharee)): Path<(String, Kind, String, String)>,
    Json(access): Json<ShareAccess>,
) -> Result<axum::Json<Share>> {
    state.check_collection(&account, kind, &id).await?;
    // The store also takes an e-mail address and ignores spaces. Here it has to be the id
    if sharee != sharee.trim() || state.principals.get_principal(&sharee).await?.is_none() {
        return Err(ApiError::new(
            ErrorCode::ShareeNotFound,
            "There is no account to share with that has this id",
        ));
    }
    let access = Access::from(access);
    let result = match kind {
        Kind::Calendar => state
            .shares
            .share_calendar(&account, &id, &sharee, access, None)
            .await
            .map(Share::from),
        Kind::Addressbook => state
            .shares
            .share_addressbook(&account, &id, &sharee, access, None)
            .await
            .map(Share::from),
    };
    let share = match result {
        Ok(share) => share,
        // Gone since the check above
        Err(Error::NotFound) => {
            state.check_collection(&account, kind, &id).await?;
            return Err(ApiError::internal(&Error::NotFound));
        }
        Err(error) => return Err(error.into()),
    };
    info!(
        ?account, ?kind, collection = ?id, ?sharee, access = access.as_str(),
        "admin API: collection shared"
    );
    Ok(axum::Json(share))
}

/// Never shares again what the sharee has just removed
pub async fn update(
    State(state): State<AdminState>,
    Path((account, kind, id, sharee)): Path<(String, Kind, String, String)>,
    Json(access): Json<ShareAccess>,
) -> Result<axum::Json<Share>> {
    state.check_collection(&account, kind, &id).await?;
    let access = Access::from(access);
    match match kind {
        Kind::Calendar => {
            state
                .shares
                .set_calendar_share_access(&account, &id, &sharee, access)
                .await
        }
        Kind::Addressbook => {
            state
                .shares
                .set_addressbook_share_access(&account, &id, &sharee, access)
                .await
        }
    } {
        Ok(()) => {}
        Err(Error::NotFound) => return Err(no_share()),
        Err(error) => return Err(error.into()),
    }
    info!(
        ?account, ?kind, collection = ?id, ?sharee, access = access.as_str(),
        "admin API: share changed"
    );
    state
        .shares_of(&account, kind, &id)
        .await?
        .into_iter()
        .find(|share| share.sharee == sharee)
        .map(axum::Json)
        .ok_or_else(no_share)
}

pub async fn end(
    State(state): State<AdminState>,
    Path((account, kind, id, sharee)): Path<(String, Kind, String, String)>,
) -> Result<StatusCode> {
    state.check_collection(&account, kind, &id).await?;
    match match kind {
        Kind::Calendar => state.shares.unshare_calendar(&account, &id, &sharee).await,
        Kind::Addressbook => {
            state
                .shares
                .unshare_addressbook(&account, &id, &sharee)
                .await
        }
    } {
        Ok(()) => {}
        Err(Error::NotFound) => return Err(no_share()),
        Err(error) => return Err(error.into()),
    }
    info!(?account, ?kind, collection = ?id, ?sharee, "admin API: share ended");
    Ok(StatusCode::NO_CONTENT)
}
