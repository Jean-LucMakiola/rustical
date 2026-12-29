//! An internal HTTP interface to manage accounts, their app tokens, collections and shares.
//!
//! For a service that runs next to `RustiCal` and decides who may use it. It has a listener of its
//! own and is never part of the public router. `openapi.json` in this crate describes it; the
//! integration tests compare both.
//!
//! No endpoint reads or writes calendar objects or contacts.
#![warn(clippy::all, clippy::pedantic, clippy::nursery)]
#![allow(clippy::missing_errors_doc)]
use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{MethodRouter, delete, get, patch, put},
};
use rustical_store::{
    AddressbookStore, CalendarStore, PrefixedCalendarStore, ShareStore,
    auth::AuthenticationProvider,
};
use std::sync::Arc;

mod accounts;
mod app_tokens;
mod collections;
mod error;
mod extract;
mod guard;
mod secret;
mod shares;

pub use error::ErrorCode;
pub use secret::AdminSecret;

/// No request needs more than a few names
const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Clone)]
struct AdminState {
    principals: Arc<dyn AuthenticationProvider>,
    calendars: Arc<dyn CalendarStore>,
    addressbooks: Arc<dyn AddressbookStore>,
    shares: Arc<dyn ShareStore>,
    /// Calendar ids with this prefix belong to the birthday calendars of addressbooks
    birthdays_prefix: &'static str,
}

/// Every path of the interface. The integration tests compare them with `openapi.json`.
fn routes() -> Vec<(&'static str, MethodRouter<AdminState>)> {
    vec![
        (
            "/v1/accounts/{account}",
            get(accounts::get)
                .put(accounts::create)
                .patch(accounts::update)
                .delete(accounts::delete),
        ),
        (
            "/v1/accounts/{account}/app-tokens",
            get(app_tokens::list).post(app_tokens::create),
        ),
        (
            "/v1/accounts/{account}/app-tokens/{token}",
            delete(app_tokens::revoke),
        ),
        ("/v1/accounts/{account}/collections", get(collections::list)),
        (
            "/v1/accounts/{account}/collections/{kind}/{collection}",
            put(collections::create).patch(collections::update),
        ),
        (
            "/v1/accounts/{account}/collections/{kind}/{collection}/shares",
            get(shares::list),
        ),
        (
            "/v1/accounts/{account}/collections/{kind}/{collection}/shares/{sharee}",
            put(shares::share)
                .merge(patch(shares::update))
                .delete(shares::end),
        ),
    ]
}

#[must_use]
pub fn paths() -> Vec<&'static str> {
    routes().into_iter().map(|(path, _)| path).collect()
}

/// The interface as a service. Without the secret it answers nothing but `401`.
///
/// `calendars` is the store of the calendars themselves, without the birthday calendars.
pub fn admin_router<AS: AddressbookStore + PrefixedCalendarStore>(
    secret: AdminSecret,
    principals: Arc<impl AuthenticationProvider>,
    calendars: Arc<impl CalendarStore>,
    addressbooks: Arc<AS>,
    shares: Arc<impl ShareStore>,
) -> Router {
    let state = AdminState {
        principals,
        calendars,
        addressbooks,
        shares,
        birthdays_prefix: AS::PREFIX,
    };
    routes()
        .into_iter()
        .fold(Router::new(), |router, (path, methods)| {
            router.route(path, methods)
        })
        .fallback(error::no_such_route)
        .method_not_allowed_fallback(error::method_not_allowed)
        .with_state(state)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::new(secret),
            guard::guard,
        ))
}
