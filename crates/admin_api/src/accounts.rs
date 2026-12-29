use crate::{
    AdminState,
    error::{ApiError, ErrorCode, Result},
    extract::{Json, Path, Query, check_name, check_new_id},
};
use axum::extract::State;
use http::StatusCode;
use rustical_store::{
    Error,
    auth::{Principal, PrincipalType, PrincipalUpdate},
};
use serde::{Deserialize, Deserializer, Serialize};
use tracing::info;

#[derive(Serialize)]
pub struct Account {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    displayname: Option<String>,
    enabled: bool,
}

impl From<Principal> for Account {
    fn from(principal: Principal) -> Self {
        Self {
            id: principal.id,
            displayname: principal.displayname,
            enabled: !principal.disabled,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAccount {
    displayname: Option<String>,
    enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountUpdate {
    #[serde(default, deserialize_with = "not_null")]
    displayname: Option<String>,
    #[serde(default, deserialize_with = "not_null")]
    enabled: Option<bool>,
}

/// `null` is an error: ignoring it would look like a name that was removed
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteOptions {
    #[serde(default)]
    delete_collections: bool,
}

impl AdminState {
    pub async fn account(&self, id: &str) -> Result<Principal> {
        self.principals
            .get_principal(id)
            .await?
            .ok_or_else(ApiError::no_account)
    }
}

pub async fn get(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Result<axum::Json<Account>> {
    Ok(axum::Json(state.account(&id).await?.into()))
}

/// Never changes an account that exists: a repeated call must not enable one again
pub async fn create(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(new): Json<NewAccount>,
) -> Result<(StatusCode, axum::Json<Account>)> {
    if let Some(displayname) = &new.displayname {
        check_name("The display name", displayname)?;
    }
    // One that exists may have an id we would not create
    if state.principals.get_principal(&id).await?.is_none() {
        check_new_id("The id", &id)?;
    }
    let principal = Principal {
        id: id.clone(),
        displayname: new.displayname,
        principal_type: PrincipalType::Individual,
        password: None,
        memberships: vec![],
        disabled: new.enabled == Some(false),
    };
    loop {
        match state
            .principals
            .insert_principal(principal.clone(), false)
            .await
        {
            Ok(()) => {
                info!(account = ?id, enabled = !principal.disabled, "admin API: account created");
                return Ok((StatusCode::CREATED, axum::Json(principal.into())));
            }
            Err(Error::AlreadyExists) => {}
            Err(error) => return Err(error.into()),
        }
        // Otherwise it was deleted just now, so try again
        if let Some(existing) = state.principals.get_principal(&id).await? {
            if new
                .enabled
                .is_some_and(|enabled| enabled == existing.disabled)
            {
                return Err(ApiError::new(
                    ErrorCode::AccountExists,
                    if existing.disabled {
                        "The account exists and is disabled"
                    } else {
                        "The account exists and is enabled"
                    },
                ));
            }
            return Ok((StatusCode::OK, axum::Json(existing.into())));
        }
    }
}

pub async fn update(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Json(AccountUpdate {
        displayname,
        enabled,
    }): Json<AccountUpdate>,
) -> Result<axum::Json<Account>> {
    if let Some(displayname) = &displayname {
        check_name("The display name", displayname)?;
    } else if enabled.is_none() {
        return Err(ApiError::invalid("There is nothing to change"));
    }
    let update = PrincipalUpdate {
        displayname: displayname.clone(),
        disabled: enabled.map(|enabled| !enabled),
        ..Default::default()
    };
    match state.principals.update_principal(&id, update).await {
        Ok(()) => {}
        Err(Error::NotFound) => return Err(ApiError::no_account()),
        Err(error) => return Err(error.into()),
    }
    if displayname.is_some() {
        info!(account = ?id, "admin API: account renamed");
    }
    if let Some(enabled) = enabled {
        info!(
            account = ?id,
            "admin API: account {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }
    let account = Account::from(state.account(&id).await?);
    Ok(axum::Json(Account {
        // Somebody else may have changed them since
        displayname: displayname.or(account.displayname),
        enabled: enabled.unwrap_or(account.enabled),
        id,
    }))
}

pub async fn delete(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Query(DeleteOptions { delete_collections }): Query<DeleteOptions>,
) -> Result<StatusCode> {
    let result = if delete_collections {
        state.principals.remove_principal_and_collections(&id).await
    } else {
        state.principals.remove_principal(&id).await
    };
    match result {
        Ok(()) => {}
        Err(Error::NotFound) => return Err(ApiError::no_account()),
        Err(error) => return Err(error.into()),
    }
    info!(account = ?id, delete_collections, "admin API: account deleted");
    Ok(StatusCode::NO_CONTENT)
}
