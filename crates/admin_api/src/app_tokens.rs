use crate::{
    AdminState,
    error::{ApiError, ErrorCode, Result},
    extract::{Json, Path, check_name},
};
use axum::extract::State;
use chrono::{DateTime, Utc};
use http::{HeaderValue, StatusCode, header};
use rustical_store::Error;
use serde::{Deserialize, Serialize};
use tracing::info;

#[derive(Serialize)]
pub struct AppToken {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_used: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct AppTokenList {
    app_tokens: Vec<AppToken>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAppToken {
    name: String,
}

#[derive(Serialize)]
pub struct CreatedAppToken {
    id: String,
    name: String,
    secret: String,
}

pub async fn list(
    State(state): State<AdminState>,
    Path(account): Path<String>,
) -> Result<axum::Json<AppTokenList>> {
    state.account(&account).await?;
    let app_tokens = state
        .principals
        .get_app_tokens(&account)
        .await?
        .into_iter()
        .map(|token| AppToken {
            id: token.id,
            name: token.name,
            created_at: token.created_at,
            last_used: token.last_used,
        })
        .collect();
    Ok(axum::Json(AppTokenList { app_tokens }))
}

pub async fn create(
    State(state): State<AdminState>,
    Path(account): Path<String>,
    Json(NewAppToken { name }): Json<NewAppToken>,
) -> Result<(
    StatusCode,
    [(header::HeaderName, HeaderValue); 1],
    axum::Json<CreatedAppToken>,
)> {
    check_name("The name", &name)?;
    if state.account(&account).await?.disabled {
        return Err(ApiError::new(
            ErrorCode::AccountDisabled,
            "The account is disabled, so an app token would not work",
        ));
    }
    let (id, secret) = match state
        .principals
        .create_app_token(&account, name.clone())
        .await
    {
        Ok(created) => created,
        // Deleted since the check above
        Err(Error::NotFound) => return Err(ApiError::no_account()),
        Err(error) => return Err(error.into()),
    };
    info!(?account, app_token = id, "admin API: app token created");
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        axum::Json(CreatedAppToken {
            id,
            name,
            secret: secret.into_inner(),
        }),
    ))
}

pub async fn revoke(
    State(state): State<AdminState>,
    Path((account, id)): Path<(String, String)>,
) -> Result<StatusCode> {
    state.account(&account).await?;
    // The store does not say whether there was one, and a wrong id must not look revoked
    let tokens = state.principals.get_app_tokens(&account).await?;
    if !tokens.iter().any(|token| token.id == id) {
        return Err(ApiError::new(
            ErrorCode::AppTokenNotFound,
            "The account has no such app token",
        ));
    }
    state.principals.remove_app_token(&account, &id).await?;
    info!(?account, app_token = id, "admin API: app token revoked");
    Ok(StatusCode::NO_CONTENT)
}
