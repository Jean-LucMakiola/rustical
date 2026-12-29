use crate::{
    AdminState,
    error::{ApiError, ErrorCode, Result},
    extract::{Json, Path, check_name, check_new_id},
};
use axum::extract::State;
use http::StatusCode;
use rustical_ical::CalendarObjectType;
use rustical_store::{Addressbook, Calendar, CalendarMetadata, Error};
use serde::{Deserialize, Serialize};
use tracing::info;

/// A calendar and an addressbook of one account may have the same id
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Calendar,
    Addressbook,
}

#[derive(Serialize)]
pub struct Collection {
    kind: Kind,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    displayname: Option<String>,
    components: Vec<CalendarObjectType>,
    shareable: bool,
    #[serde(skip)]
    trashed: bool,
}

impl From<Calendar> for Collection {
    fn from(calendar: Calendar) -> Self {
        Self {
            kind: Kind::Calendar,
            id: calendar.id,
            displayname: calendar.meta.displayname,
            components: calendar.components,
            shareable: calendar.subscription_url.is_none(),
            trashed: calendar.deleted_at.is_some(),
        }
    }
}

impl From<Addressbook> for Collection {
    fn from(addressbook: Addressbook) -> Self {
        Self {
            kind: Kind::Addressbook,
            id: addressbook.id,
            displayname: addressbook.displayname,
            components: vec![],
            shareable: true,
            trashed: addressbook.deleted_at.is_some(),
        }
    }
}

#[derive(Serialize)]
pub struct CollectionList {
    collections: Vec<Collection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCollection {
    displayname: Option<String>,
    #[serde(default)]
    components: Vec<CalendarObjectType>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionUpdate {
    displayname: String,
}

fn no_collection() -> ApiError {
    ApiError::new(
        ErrorCode::CollectionNotFound,
        "The account owns no such collection",
    )
}

impl AdminState {
    async fn calendar(&self, account: &str, id: &str) -> Result<Option<Calendar>> {
        match self.calendars.get_calendar(account, id, true).await {
            Ok(calendar) => Ok(Some(calendar)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn addressbook(&self, account: &str, id: &str) -> Result<Option<Addressbook>> {
        match self.addressbooks.get_addressbook(account, id, true).await {
            Ok(addressbook) => Ok(Some(addressbook)),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Also one in the trash bin
    async fn find_collection(
        &self,
        account: &str,
        kind: Kind,
        id: &str,
    ) -> Result<Option<Collection>> {
        Ok(match kind {
            Kind::Calendar => self.calendar(account, id).await?.map(Into::into),
            Kind::Addressbook => self.addressbook(account, id).await?.map(Into::into),
        })
    }

    /// Fails unless the account exists and owns this collection outside of the trash bin
    pub async fn check_collection(&self, account: &str, kind: Kind, id: &str) -> Result<()> {
        self.account(account).await?;
        self.find_collection(account, kind, id)
            .await?
            .filter(|collection| !collection.trashed)
            .map(|_| ())
            .ok_or_else(no_collection)
    }
}

pub async fn list(
    State(state): State<AdminState>,
    Path(account): Path<String>,
) -> Result<axum::Json<CollectionList>> {
    state.account(&account).await?;
    let calendars = state.calendars.get_calendars(&account).await?;
    let addressbooks = state.addressbooks.get_addressbooks(&account).await?;
    Ok(axum::Json(CollectionList {
        collections: calendars
            .into_iter()
            .map(Collection::from)
            .chain(addressbooks.into_iter().map(Collection::from))
            .collect(),
    }))
}

/// The answer to a repeated call, if what exists is what was asked for
fn existing(
    collection: Collection,
    components: &[CalendarObjectType],
) -> Result<(StatusCode, axum::Json<Collection>)> {
    let message = if collection.trashed {
        "A collection with this id is in the trash bin"
    } else if !collection.shareable {
        "A calendar subscription has this id"
    } else if collection.components.len() != components.len()
        || !components
            .iter()
            .all(|component| collection.components.contains(component))
    {
        "A calendar with this id has other components"
    } else {
        return Ok((StatusCode::OK, axum::Json(collection)));
    };
    Err(ApiError::new(ErrorCode::CollectionExists, message))
}

/// Never changes a collection that exists: the user may have renamed it since
pub async fn create(
    State(state): State<AdminState>,
    Path((account, kind, id)): Path<(String, Kind, String)>,
    Json(new): Json<NewCollection>,
) -> Result<(StatusCode, axum::Json<Collection>)> {
    if let Some(displayname) = &new.displayname {
        check_name("The display name", displayname)?;
    }
    let mut components = vec![];
    for component in new.components {
        if !components.contains(&component) {
            components.push(component);
        }
    }
    if (kind == Kind::Calendar) == components.is_empty() {
        return Err(ApiError::invalid(
            "A calendar needs components, an addressbook has none",
        ));
    }
    state.account(&account).await?;
    if let Some(collection) = state.find_collection(&account, kind, &id).await? {
        return existing(collection, &components);
    }
    check_new_id("The id", &id)?;
    if kind == Kind::Calendar && id.starts_with(state.birthdays_prefix) {
        return Err(ApiError::invalid(
            "Ids with this prefix belong to birthday calendars",
        ));
    }

    let push_topic = uuid::Uuid::new_v4().to_string();
    let (collection, result) = match kind {
        Kind::Calendar => {
            let calendar = Calendar {
                meta: CalendarMetadata {
                    displayname: new.displayname,
                    ..Default::default()
                },
                principal: account.clone(),
                id: id.clone(),
                push_topic,
                components: components.clone(),
                ..Default::default()
            };
            (
                Collection::from(calendar.clone()),
                state.calendars.insert_calendar(calendar).await,
            )
        }
        Kind::Addressbook => {
            let addressbook = Addressbook {
                id: id.clone(),
                principal: account.clone(),
                displayname: new.displayname,
                description: None,
                deleted_at: None,
                synctoken: 0,
                push_topic,
            };
            (
                Collection::from(addressbook.clone()),
                state.addressbooks.insert_addressbook(addressbook).await,
            )
        }
    };
    match result {
        Ok(()) => {
            info!(?account, ?kind, collection = ?id, "admin API: collection created");
            Ok((StatusCode::CREATED, axum::Json(collection)))
        }
        Err(Error::AlreadyExists) => state
            .find_collection(&account, kind, &id)
            .await?
            .map_or_else(
                || {
                    Err(ApiError::new(
                        ErrorCode::CollectionExists,
                        "A collection shared with the account has this id",
                    ))
                },
                |collection| existing(collection, &components),
            ),
        Err(error) => Err(state.write_error(&account, error).await),
    }
}

pub async fn update(
    State(state): State<AdminState>,
    Path((account, kind, id)): Path<(String, Kind, String)>,
    Json(CollectionUpdate { displayname }): Json<CollectionUpdate>,
) -> Result<axum::Json<Collection>> {
    check_name("The display name", &displayname)?;
    state.check_collection(&account, kind, &id).await?;
    let (collection, result) = match kind {
        Kind::Calendar => {
            let mut calendar = state
                .calendar(&account, &id)
                .await?
                .ok_or_else(no_collection)?;
            calendar.meta.displayname = Some(displayname);
            (
                Collection::from(calendar.clone()),
                state
                    .calendars
                    .update_calendar(&account, &id, calendar)
                    .await,
            )
        }
        Kind::Addressbook => {
            let mut addressbook = state
                .addressbook(&account, &id)
                .await?
                .ok_or_else(no_collection)?;
            addressbook.displayname = Some(displayname);
            (
                Collection::from(addressbook.clone()),
                state
                    .addressbooks
                    .update_addressbook(&account, &id, addressbook)
                    .await,
            )
        }
    };
    match result {
        Ok(()) => {}
        Err(Error::NotFound) => return Err(no_collection()),
        Err(error) => return Err(error.into()),
    }
    info!(?account, ?kind, collection = ?id, "admin API: collection renamed");
    Ok(axum::Json(collection))
}
