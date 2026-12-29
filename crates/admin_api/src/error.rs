use axum::{
    Json,
    extract::rejection::{JsonRejection, PathRejection, QueryRejection},
    response::{IntoResponse, Response},
};
use http::StatusCode;
use rustical_store::{Error, ShareRejection};
use serde::Serialize;
use std::borrow::Cow;

macro_rules! error_codes {
    ($($code:ident = $status:ident,)*) => {
        /// What went wrong, stable for programs. The message next to it is for people.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum ErrorCode { $($code,)* }

        impl ErrorCode {
            pub const ALL: &[Self] = &[$(Self::$code,)*];

            #[must_use]
            pub const fn status(self) -> StatusCode {
                match self { $(Self::$code => StatusCode::$status,)* }
            }
        }
    };
}

error_codes! {
    InvalidRequest = BAD_REQUEST,
    Unauthorized = UNAUTHORIZED,
    NoSuchRoute = NOT_FOUND,
    AccountNotFound = NOT_FOUND,
    AppTokenNotFound = NOT_FOUND,
    CollectionNotFound = NOT_FOUND,
    ShareeNotFound = NOT_FOUND,
    ShareNotFound = NOT_FOUND,
    MethodNotAllowed = METHOD_NOT_ALLOWED,
    AccountExists = CONFLICT,
    AccountDisabled = CONFLICT,
    AccountOwnsCollections = CONFLICT,
    CollectionExists = CONFLICT,
    NotShareable = CONFLICT,
    BodyTooLarge = PAYLOAD_TOO_LARGE,
    UnsupportedMediaType = UNSUPPORTED_MEDIA_TYPE,
    Internal = INTERNAL_SERVER_ERROR,
}

/// The body of every answer that is not a success
#[derive(Debug, Serialize)]
pub struct ApiError {
    code: ErrorCode,
    message: Cow<'static, str>,
}

pub type Result<T> = std::result::Result<T, ApiError>;

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }

    pub fn no_account() -> Self {
        Self::new(ErrorCode::AccountNotFound, "There is no such account")
    }

    /// The details are only for the log
    pub fn internal(error: &impl std::fmt::Display) -> Self {
        tracing::error!("admin API: {error}");
        Self::new(ErrorCode::Internal, "Something went wrong, see the log")
    }
}

/// `NotFound` and `AlreadyExists` mean something else everywhere: handlers translate them before
impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        let code = match &error {
            Error::InvalidPrincipalId => ErrorCode::InvalidRequest,
            Error::PrincipalIdIsAlias => ErrorCode::AccountExists,
            Error::PrincipalOwnsCollections => ErrorCode::AccountOwnsCollections,
            Error::ShareRejected(rejection) => match rejection {
                // The store also speaks of e-mail addresses, which are not used here
                ShareRejection::UnknownSharee => {
                    let message = "There is no account with this id to share with";
                    return Self::new(ErrorCode::ShareeNotFound, message);
                }
                ShareRejection::AmbiguousSharee => return Self::internal(&error),
                ShareRejection::Owner
                | ShareRejection::OwnerMember
                | ShareRejection::NotShareable => ErrorCode::NotShareable,
            },
            _ => return Self::internal(&error),
        };
        Self::new(code, error.to_string())
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        let code = match rejection.status() {
            StatusCode::PAYLOAD_TOO_LARGE => ErrorCode::BodyTooLarge,
            StatusCode::UNSUPPORTED_MEDIA_TYPE => ErrorCode::UnsupportedMediaType,
            _ => ErrorCode::InvalidRequest,
        };
        Self::new(code, rejection.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(rejection: PathRejection) -> Self {
        Self::invalid(rejection.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(rejection: QueryRejection) -> Self {
        Self::invalid(rejection.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.code.status(), Json(self)).into_response()
    }
}

pub async fn no_such_route() -> ApiError {
    ApiError::new(ErrorCode::NoSuchRoute, "There is no such path")
}

pub async fn method_not_allowed() -> ApiError {
    ApiError::new(
        ErrorCode::MethodNotAllowed,
        "This path does not have this method",
    )
}
