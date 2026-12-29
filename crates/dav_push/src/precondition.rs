use axum::{
    body::Body,
    response::{IntoResponse, Response},
};
use http::{HeaderValue, StatusCode, header};
use rustical_dav::xml::ErrorElement;
use rustical_xml::{XmlSerialize, XmlSerializeRoot};

/// Preconditions for registering a subscription, see "Subscription Registration" in
/// <https://github.com/bitfireAT/webdav-push/blob/main/content.mkd>
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, XmlSerialize)]
pub enum PushPrecondition {
    /// The request doesn't contain a valid subscription
    #[error("invalid-subscription")]
    #[xml(ns = "rustical_dav::namespace::NS_DAVPUSH")]
    InvalidSubscription,
    /// The user is not allowed to register this subscription for the resource
    #[error("push-not-available")]
    #[xml(ns = "rustical_dav::namespace::NS_DAVPUSH")]
    PushNotAvailable,
}

impl IntoResponse for PushPrecondition {
    fn into_response(self) -> Response {
        ErrorElement(&self).serialize_to_string().map_or_else(
            |_| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            |body| {
                (
                    StatusCode::FORBIDDEN,
                    [(header::CONTENT_TYPE, HeaderValue::from_static("text/xml"))],
                    Body::from(body),
                )
                    .into_response()
            },
        )
    }
}
