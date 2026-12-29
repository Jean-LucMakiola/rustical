use std::{str::FromStr, sync::Arc};

use askama::Template;
use axum::{
    Extension, Form,
    body::Body,
    extract::Path,
    response::{IntoResponse, Redirect, Response},
};
use axum_extra::TypedHeader;
use headers::{ContentType, HeaderMapExt, Host};
use http::{HeaderValue, StatusCode, header};
use rustical_dav::rfc_3986_percent_encode;
use rustical_store::auth::{AuthenticationProvider, Principal};
use serde::Deserialize;

#[derive(Template)]
#[template(path = "apple_configuration/template.xml")]
pub struct AppleConfig {
    token_name: String,
    hostname: String,
    user: String,
    memberships: Vec<String>,
    token: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PostAppTokenForm {
    name: String,
    #[serde(default)]
    apple: bool,
}

pub async fn route_post_app_token<AP: AuthenticationProvider>(
    user: Principal,
    Extension(auth_provider): Extension<Arc<AP>>,
    Path(user_id): Path<String>,
    TypedHeader(host): TypedHeader<Host>,
    Form(PostAppTokenForm { apple, name }): Form<PostAppTokenForm>,
) -> Result<Response, rustical_store::Error> {
    if name.is_empty() {
        return Ok((StatusCode::BAD_REQUEST, "empty app name").into_response());
    }
    assert_eq!(user_id, user.id);
    let (_id, token) = auth_provider
        .create_app_token(&user.id, name.clone())
        .await?;
    let token = token.into_inner();
    if apple {
        let profile = AppleConfig {
            token_name: name,
            hostname: host.to_string(),
            user: user.id.clone(),
            memberships: user
                .memberships_without_self()
                .into_iter()
                .map(String::from)
                .collect(),
            token,
        }
        .render()
        .unwrap();
        let mut res = Response::builder().status(StatusCode::OK);
        let hdrs = res.headers_mut().unwrap();
        hdrs.typed_insert(
            ContentType::from_str("application/x-apple-aspen-config; charset=utf-8").unwrap(),
        );
        let filename = format!("rustical-{user_id}.mobileconfig");
        let filename = rfc_3986_percent_encode(&filename);
        hdrs.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!(
                "attachement; filename*=UTF-8''{filename} filename={filename}",
            ))
            .unwrap(),
        );
        Ok(res.body(Body::new(profile)).unwrap())
    } else {
        Ok((StatusCode::OK, token).into_response())
    }
}

pub async fn route_delete_app_token<AP: AuthenticationProvider>(
    user: Principal,
    Extension(auth_provider): Extension<Arc<AP>>,
    Path((user_id, token_id)): Path<(String, String)>,
) -> Result<Redirect, rustical_store::Error> {
    assert_eq!(user_id, user.id);
    auth_provider.remove_app_token(&user.id, &token_id).await?;
    Ok(Redirect::to("/frontend/user"))
}
