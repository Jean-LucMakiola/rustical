//! Addresses with an id that a principal had before it was moved to another one.
use super::AuthenticationProvider;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use http::Uri;
use rustical_dav::{resource::PrincipalAliases, rfc_3986_percent_encode};
use std::sync::Arc;

const COLLECTIONS: [&str; 3] = [
    "/caldav/principal/",
    "/caldav-compat/principal/",
    "/carddav/principal/",
];

/// Lets addresses with an alias lead to what they led to when it was the principal's id.
///
/// Around the router, because the address decides about the route. This only translates a name: who
/// may use the principal is decided later and by its real id. `OriginalUri` keeps the address as it
/// was sent, so that the addresses in the answer begin with it.
///
/// # Errors
/// If the aliases cannot be read. Going on would tell the device that its calendars are gone.
pub async fn resolve_aliases<AP: AuthenticationProvider>(
    State(auth_provider): State<Arc<AP>>,
    mut request: Request,
    next: Next,
) -> Result<Response, crate::Error> {
    if let Some((collection, name, rest)) = principal_in_path(request.uri().path()) {
        let mut aliases = PrincipalAliases::default();
        if let Some(id) = auth_provider.get_principal_of_alias(&name).await? {
            let query = request.uri().query();
            let query = query.map_or_default(|query| format!("?{query}"));
            let id_in_path = rfc_3986_percent_encode(&id);
            let path = format!("{collection}{id_in_path}{rest}{query}");
            if let Some(uri) = with_path(request.uri(), &path) {
                *request.uri_mut() = uri;
            }
            aliases.add(id, name);
        } else {
            // Also if the device signs in with an alias: the names in one answer have to match
            aliases.add(name.clone(), name);
        }
        request.extensions_mut().insert(aliases);
    }
    Ok(next.run(request).await)
}

/// What is before the name of the principal, the name, and what is after it
fn principal_in_path(path: &str) -> Option<(&'static str, String, &str)> {
    let (collection, rest) = COLLECTIONS
        .iter()
        .find_map(|collection| Some((*collection, path.strip_prefix(collection)?)))?;
    let (name, rest) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let name = percent_encoding::percent_decode_str(name)
        .decode_utf8()
        .ok()?;
    Some((collection, name.into_owned(), rest))
}

fn with_path(uri: &Uri, path_and_query: &str) -> Option<Uri> {
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}
