use crate::{
    AdminState,
    error::{ApiError, Result},
};
use axum::extract::{FromRequest, FromRequestParts, Request};
use http::request::Parts;
use serde::de::DeserializeOwned;

/// The extractors of axum with the errors of this interface
pub struct Json<T>(pub T);
pub struct Path<T>(pub T);
pub struct Query<T>(pub T);

impl<T: DeserializeOwned> FromRequest<AdminState> for Json<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &AdminState) -> Result<Self> {
        let axum::Json(value) = axum::Json::from_request(request, state).await?;
        Ok(Self(value))
    }
}

impl<T: DeserializeOwned + Send> FromRequestParts<AdminState> for Path<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self> {
        let axum::extract::Path(value) =
            axum::extract::Path::from_request_parts(parts, state).await?;
        Ok(Self(value))
    }
}

impl<T: DeserializeOwned> FromRequestParts<AdminState> for Query<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AdminState) -> Result<Self> {
        let axum::extract::Query(value) =
            axum::extract::Query::from_request_parts(parts, state).await?;
        Ok(Self(value))
    }
}

const MAX_NAME_BYTES: usize = 255;

/// A name for people: of an account, an app token or a collection. It ends up in XML, which has
/// no way to write control characters.
pub fn check_name(what: &str, name: &str) -> Result<()> {
    let problem = if name.trim().is_empty() {
        "is empty"
    } else if name.len() > MAX_NAME_BYTES {
        "is longer than 255 bytes"
    } else if name
        .chars()
        .any(|char| char.is_control() || matches!(char, '\u{fffe}' | '\u{ffff}'))
    {
        "contains control characters"
    } else {
        return Ok(());
    };
    Err(ApiError::invalid(format!("{what} {problem}")))
}

/// The id of a new account or collection: one segment of a path. Only for what is created here,
/// others may have made ids that would not pass.
pub fn check_new_id(what: &str, id: &str) -> Result<()> {
    check_name(what, id)?;
    if id.contains('/') || matches!(id, "." | "..") || id != id.trim() {
        return Err(ApiError::invalid(format!(
            "{what} contains '/', is '.' or '..', or has spaces around it"
        )));
    }
    Ok(())
}
