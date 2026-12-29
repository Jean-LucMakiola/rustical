use crate::{pages::DefaultLayoutData, routes::sharing::name_of};
use askama::Template;
use askama_web::WebTemplate;
use axum::{
    Extension,
    extract::Path,
    response::{IntoResponse, Redirect, Response},
};
use axum_extra::TypedHeader;
use headers::Referer;
use http::StatusCode;
use rustical_store::{
    Calendar, CalendarStore, access,
    auth::{AuthenticationProvider, Principal},
};
use std::sync::Arc;

#[derive(Template, WebTemplate)]
#[template(path = "pages/calendar.html")]
struct CalendarPage {
    calendar: Calendar,
    owner_name: String,
    user: Principal,
}

impl DefaultLayoutData for CalendarPage {
    fn get_user(&self) -> Option<&Principal> {
        Some(&self.user)
    }
}

pub async fn route_calendar<AP: AuthenticationProvider, C: CalendarStore>(
    Path((owner, cal_id)): Path<(String, String)>,
    Extension(auth_provider): Extension<Arc<AP>>,
    Extension(store): Extension<Arc<C>>,
    user: Principal,
) -> Result<Response, rustical_store::Error> {
    if !access::may_use_home(&user, &owner) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    Ok(CalendarPage {
        calendar: store.get_calendar(&owner, &cal_id, true).await?,
        owner_name: name_of(auth_provider.as_ref(), &owner).await?,
        user,
    }
    .into_response())
}

pub async fn route_calendar_restore<CS: CalendarStore>(
    Path((owner, cal_id)): Path<(String, String)>,
    Extension(store): Extension<Arc<CS>>,
    user: Principal,
    referer: Option<TypedHeader<Referer>>,
) -> Result<Response, rustical_store::Error> {
    if !access::may_use_home(&user, &owner) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    store.restore_calendar(&owner, &cal_id).await?;
    Ok(referer.map_or_else(
        || (StatusCode::CREATED, "Restored").into_response(),
        |referer| Redirect::to(&referer.to_string()).into_response(),
    ))
}
