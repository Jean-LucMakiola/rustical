use crate::{
    AdminSecret,
    error::{ApiError, ErrorCode},
};
use axum::{
    body::HttpBody,
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};
use http::{HeaderValue, header};
use std::sync::Arc;
use tracing::{Instrument, Span, warn};

/// Around every request, also for paths that do not exist.
pub async fn guard(
    State(secret): State<Arc<AdminSecret>>,
    request: Request,
    next: Next,
) -> Response {
    let has_body = !request.body().is_end_stream();
    let mut response = if authorized(&secret, &request) {
        // A task of its own: if the caller gives up waiting, the change is still completed and
        // logged. A panic becomes an error.
        tokio::spawn(next.run(request).instrument(Span::current()))
            .await
            // Without the error: it quotes the panic, which may hold content
            .unwrap_or_else(|_| ApiError::internal(&"the request did not finish").into_response())
    } else {
        warn!("Refused a request to the admin API without the right secret");
        let mut response = ApiError::new(ErrorCode::Unauthorized, "The secret is missing or wrong")
            .into_response();
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        response
    };
    // As for the public port: the body may not have been read, so the connection cannot be reused
    if has_body && !response.status().is_success() {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

fn authorized(secret: &AdminSecret, request: &Request) -> bool {
    let mut values = request.headers().get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Some((scheme, candidate)) = value.as_bytes().split_at_checked("Bearer ".len()) else {
        return false;
    };
    scheme.eq_ignore_ascii_case(b"Bearer ") && secret.matches(candidate)
}
