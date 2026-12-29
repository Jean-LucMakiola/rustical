use crate::Error;
use crate::addressbook::AddressbookResourceService;
use axum::Extension;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum_extra::TypedHeader;
use axum_extra::headers::Host;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use rustical_dav::privileges::UserPrivilege;
use rustical_dav::resource::Resource;
use rustical_dav_push::register::PushRegister;
use rustical_dav_push::{
    AllowedPushServers, DEFAULT_SUBSCRIPTION_LIFETIME, DavPushStore, Subscription,
    format_http_date, parse_requested_expiration, subscription_expiration,
};
use rustical_store::AddressbookStore;
use rustical_store::access::{self, Need};
use rustical_store::auth::Principal;
use rustical_xml::XmlDocument;
use tracing::instrument;

#[instrument(skip(resource_service, allowed_push_servers, body))]
pub async fn route_post<AS: AddressbookStore, DP: DavPushStore>(
    Path((principal, addr_id)): Path<(String, String)>,
    user: Principal,
    host: Option<TypedHeader<Host>>,
    State(resource_service): State<AddressbookResourceService<AS, DP>>,
    Extension(allowed_push_servers): Extension<AllowedPushServers>,
    body: String,
) -> Result<Response, Error> {
    access::check_home(&user, &principal)?;
    let addressbook_resource = resource_service
        .resource(&principal, &addr_id, false)
        .await?;
    addressbook_resource.resolved.check(Need::Read)?;
    if !addressbook_resource
        .get_user_privileges(&user)?
        .has(&UserPrivilege::Read)
    {
        return Err(rustical_store::Error::Forbidden.into());
    }

    let request = PushRegister::parse_str(&body)?;
    allowed_push_servers
        .check_registration(&request.subscription.web_push_subscription.push_resource)?;
    let sub_id = uuid::Uuid::new_v4().to_string();

    let now = chrono::Utc::now();
    let mut expires =
        subscription_expiration(parse_requested_expiration(request.expires.as_deref()), now);
    if !addressbook_resource.resolved.is_own() {
        // After a share ends a former sharee gets content-free pings at most this long
        expires = expires.min(now + DEFAULT_SUBSCRIPTION_LIFETIME);
    }

    let subscription = Subscription {
        id: sub_id.clone(),
        push_resource: request
            .subscription
            .web_push_subscription
            .push_resource
            .clone(),
        topic: addressbook_resource.addressbook.push_topic,
        expiration: expires,
        public_key: request
            .subscription
            .web_push_subscription
            .subscription_public_key
            .key,
        public_key_type: request
            .subscription
            .web_push_subscription
            .subscription_public_key
            .ty,
        auth_secret: request.subscription.web_push_subscription.auth_secret,
    };
    resource_service
        .dav_push_store
        .upsert_subscription(subscription)
        .await?;

    // Send an absolute URL since DAVx5 does not resolve a relative Location against the request URL
    let location = match host {
        Some(TypedHeader(host)) => format!("https://{host}/push_subscription/{sub_id}"),
        None => format!("/push_subscription/{sub_id}"),
    };
    Ok((
        StatusCode::CREATED,
        HeaderMap::from_iter([
            (header::LOCATION, HeaderValue::from_str(&location).unwrap()),
            (
                header::EXPIRES,
                HeaderValue::from_str(&format_http_date(&expires)).unwrap(),
            ),
        ]),
    )
        .into_response())
}
