//! Disabled principals: every way to act as one is closed at once, and open again afterwards.
use super::access::{MKCALENDAR, MKCOL_ADDRESSBOOK, add_principal};
use argon2::{Argon2, password_hash::PasswordHasher};
use axum::{
    Extension, Form, Json, Router,
    body::Body,
    extract::Request,
    routing::{get, post},
};
use headers::{Authorization, HeaderMapExt};
use http::{HeaderMap, Method, StatusCode, header};
use openidconnect::{
    Audience, ClientId, ClientSecret, EmptyAdditionalClaims, IssuerUrl, JsonWebKeyId, Nonce,
    PrivateSigningKey, Scope, StandardClaims, SubjectIdentifier,
    core::{
        CoreIdToken, CoreIdTokenClaims, CoreJsonWebKeySet, CoreJwsSigningAlgorithm,
        CoreRsaPrivateSigningKey,
    },
};
use password_hash::phc::SaltString;
use rsa::pkcs1::EncodeRsaPrivateKey;
use rstest::rstest;
use rustical::{app::make_app, config::NextcloudLoginConfig};
use rustical_dav_push::AllowedPushServers;
use rustical_frontend::FrontendConfig;
use rustical_oidc::OidcConfig;
use rustical_store::{
    Access, Error, Secret, ShareStore,
    auth::{AuthenticationProvider, Principal, PrincipalType},
};
use rustical_store_sqlite::{
    PrincipalMove, move_principals,
    tests::{TestStoreContext, test_store_context},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const PROPFIND: &str = r#"<propfind xmlns="DAV:"><prop><displayname/></prop></propfind>"#;

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    fn cookie(&self) -> Option<String> {
        let cookie = self.headers.get(header::SET_COOKIE)?.to_str().unwrap();
        Some(cookie.split(';').next().unwrap().to_owned())
    }
}

#[derive(Default, Clone, Copy)]
struct As<'a> {
    basic: Option<(&'a str, &'a str)>,
    session: Option<&'a str>,
}

const fn basic<'a>(user: &'a str, token: &'a str) -> As<'a> {
    As {
        basic: Some((user, token)),
        session: None,
    }
}

const fn session(cookie: &str) -> As<'_> {
    As {
        basic: None,
        session: Some(cookie),
    }
}

async fn call(app: &Router, method: &str, uri: &str, auth: As<'_>, body: &str) -> Answer {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "dav.example.org")
        .header("Sec-Fetch-Site", "same-origin");
    if method == "POST" {
        request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    if let Some(cookie) = auth.session {
        request = request.header(header::COOKIE, cookie);
    }
    let mut request = request.body(Body::from(body.to_owned())).unwrap();
    if let Some((user, token)) = auth.basic {
        request
            .headers_mut()
            .typed_insert(Authorization::basic(user, token));
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Answer {
        status,
        headers,
        body: String::from_utf8(body.to_vec()).unwrap(),
    }
}

fn app(context: &TestStoreContext, oidc: Option<OidcConfig>) -> Router {
    let context = context.clone();
    make_app(
        Arc::new(context.addr_store),
        Arc::new(context.cal_store),
        Arc::new(context.dav_push_store),
        AllowedPushServers::default(),
        Arc::new(context.principal_store),
        Arc::new(context.share_store),
        FrontendConfig {
            enabled: true,
            allow_password_login: true,
        },
        oidc,
        rustical_caldav::CalDavConfig::default(),
        &NextcloudLoginConfig { enabled: true },
        true,
        true,
        20,
    )
}

/// `anna` (password and app token `annapass`), member of `group.team` (app token `teampass`)
async fn setup() -> TestStoreContext {
    let context = test_store_context().await;
    let principals = &context.principal_store;
    let password = Argon2::default()
        .hash_password_with_salt(b"annapass", SaltString::generate().as_bytes())
        .unwrap()
        .to_string();
    principals
        .insert_principal(
            Principal {
                id: "anna".to_owned(),
                displayname: None,
                principal_type: PrincipalType::Individual,
                password: Some(Secret(password)),
                memberships: vec![],
                disabled: false,
            },
            false,
        )
        .await
        .unwrap();
    principals
        .add_app_token("anna", "phone".to_owned(), "annapass".to_owned())
        .await
        .unwrap();
    add_principal(
        &context,
        "group.team",
        PrincipalType::Group,
        Some("teampass"),
    )
    .await;
    principals
        .add_membership("anna", "group.team")
        .await
        .unwrap();
    context
}

async fn login(app: &Router) -> Answer {
    call(
        app,
        "POST",
        "/frontend/login",
        As::default(),
        "username=anna&password=annapass",
    )
    .await
}

#[rstest]
#[tokio::test]
async fn test_nothing_works_while_disabled_and_everything_after() {
    let context = setup().await;
    let app = app(&context, None);
    let answer = login(&app).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let cookie = answer.cookie().unwrap();
    for (method, uri, body) in [
        ("MKCALENDAR", "/caldav/principal/anna/cal", MKCALENDAR),
        ("MKCOL", "/carddav/principal/anna/book", MKCOL_ADDRESSBOOK),
    ] {
        let answer = call(&app, method, uri, basic("anna", "annapass"), body).await;
        assert_eq!(answer.status, StatusCode::CREATED);
    }

    let who = [
        basic("anna", "annapass"),
        basic("anna$group.team", "annapass"),
        session(&cookie),
        // Either would do if only one of them was checked
        As {
            basic: Some(("anna", "annapass")),
            session: Some(&cookie),
        },
    ];
    let requests = [
        ("PROPFIND", "/caldav", PROPFIND),
        ("PROPFIND", "/caldav/principal/{home}", PROPFIND),
        ("PROPFIND", "/caldav-compat/principal/{home}", PROPFIND),
        ("PROPFIND", "/carddav/principal/{home}", PROPFIND),
        ("GET", "/frontend/user/{home}", ""),
        ("GET", "/frontend/user/{home}/calendar", ""),
        ("GET", "/frontend/user/{home}/addressbook", ""),
        ("GET", "/frontend/user/{home}/sharing", ""),
        ("POST", "/frontend/user/{home}/app_token", "name=new"),
        ("MKCALENDAR", "/caldav/principal/{home}/new", MKCALENDAR),
    ];
    let send_all = async || {
        let mut result = vec![];
        for auth in who {
            let home = match auth.basic {
                Some(("anna$group.team", _)) => "group.team",
                _ => "anna",
            };
            for (method, uri, body) in requests {
                let uri = uri.replace("{home}", home);
                let answer = call(&app, method, &uri, auth, body).await;
                result.push((
                    format!("{method} {uri} {:?} {:?}", auth.basic, auth.session),
                    answer.status,
                ));
            }
        }
        result
    };

    context
        .principal_store
        .set_principal_disabled("anna", true)
        .await
        .unwrap();
    assert_eq!(login(&app).await.status, StatusCode::UNAUTHORIZED);
    for (request, status) in send_all().await {
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{request}");
    }
    let tokens = context
        .principal_store
        .get_app_tokens("anna")
        .await
        .unwrap();
    assert_eq!(tokens.len(), 1);

    // Nothing was deleted: the same session and the same token
    context
        .principal_store
        .set_principal_disabled("anna", false)
        .await
        .unwrap();
    assert_eq!(login(&app).await.status, StatusCode::SEE_OTHER);
    for (request, status) in send_all().await {
        assert!(
            status.is_success() || status == StatusCode::METHOD_NOT_ALLOWED,
            "{request}: {status}"
        );
    }

    // Nobody signs in as a disabled group, but its members keep using what it owns
    context
        .principal_store
        .set_principal_disabled("group.team", true)
        .await
        .unwrap();
    let home = "/caldav/principal/group.team";
    for auth in [
        basic("group.team", "teampass"),
        basic("anna$group.team", "annapass"),
    ] {
        let answer = call(&app, "PROPFIND", home, auth, PROPFIND).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    }
    let answer = call(&app, "PROPFIND", home, basic("anna", "annapass"), PROPFIND).await;
    assert_eq!(answer.status, StatusCode::MULTI_STATUS);
}

/// Shares stay: others keep what a disabled owner shares, a disabled sharee finds it again
#[rstest]
#[tokio::test]
async fn test_shares_of_and_with_a_disabled_principal() {
    let context = setup().await;
    let app = app(&context, None);
    let principals = &context.principal_store;
    let user = basic("user", "pass");
    let anna = basic("anna", "annapass");
    for (owner, auth) in [("user", user), ("anna", anna)] {
        let uri = format!("/caldav/principal/{owner}/cal");
        let answer = call(&app, "MKCALENDAR", &uri, auth, MKCALENDAR).await;
        assert_eq!(answer.status, StatusCode::CREATED);
    }
    principals
        .set_principal_disabled("anna", true)
        .await
        .unwrap();
    // Sharing works in both directions, also while one side is disabled
    for (owner, sharee) in [("anna", "user"), ("user", "anna")] {
        context
            .share_store
            .share_calendar(owner, "cal", sharee, Access::Write, None)
            .await
            .unwrap();
    }

    let from_anna = "/caldav/principal/user/cal_shared_by_anna";
    let from_user = "/caldav/principal/anna/cal_shared_by_user";
    let event = super::access::event("lunch", "Lunch");
    let object = format!("{from_anna}/lunch.ics");
    assert_eq!(
        call(&app, "PUT", &object, user, &event).await.status,
        StatusCode::CREATED
    );
    let answer = call(&app, "GET", &object, user, "").await;
    assert!(answer.body.contains("Lunch"), "{}", answer.body);
    assert_eq!(
        call(&app, "PROPFIND", from_user, anna, PROPFIND)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    principals
        .set_principal_disabled("anna", false)
        .await
        .unwrap();
    for uri in [from_user, "/caldav/principal/anna/cal/lunch.ics"] {
        assert!(
            call(&app, "PROPFIND", uri, anna, PROPFIND)
                .await
                .status
                .is_success(),
            "{uri}"
        );
    }
}

/// A login approved in the browser is collected by the app later: not if disabled in between
#[rstest]
#[case::disabled(true)]
#[case::removed(false)]
#[tokio::test]
async fn test_nextcloud_login_approved_before(#[case] disable: bool) {
    let context = setup().await;
    let app = app(&context, None);
    let answer = call(&app, "POST", "/index.php/login/v2", As::default(), "").await;
    let flow: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
    let path =
        |url: &serde_json::Value| url.as_str().unwrap().replace("https://dav.example.org", "");
    let poll_body = format!("token={}", flow["poll"]["token"].as_str().unwrap());
    let answer = call(
        &app,
        "POST",
        &path(&flow["login"]),
        basic("anna", "annapass"),
        "app_name=DAVx5",
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);

    let principals = &context.principal_store;
    if disable {
        principals
            .set_principal_disabled("anna", true)
            .await
            .unwrap();
    } else {
        principals.remove_principal("anna").await.unwrap();
    }
    for _ in 0..2 {
        let poll = path(&flow["poll"]["endpoint"]);
        let answer = call(&app, "POST", &poll, As::default(), &poll_body).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
        assert!(!answer.body.contains("appPassword"));
        // The approval is gone, also after enabling again
        if disable {
            principals
                .set_principal_disabled("anna", false)
                .await
                .unwrap();
        }
    }
    let tokens = principals.get_app_tokens("anna").await.unwrap();
    assert_eq!(tokens.len(), usize::from(disable));
}

#[rstest]
#[tokio::test]
async fn test_overwriting_a_principal_does_not_enable_it() {
    let context = setup().await;
    let principals = &context.principal_store;
    principals
        .set_principal_disabled("anna", true)
        .await
        .unwrap();
    let mut anna = principals.get_principal("anna").await.unwrap().unwrap();
    assert!(anna.disabled);
    anna.disabled = false;
    anna.displayname = Some("Anna".to_owned());
    principals.insert_principal(anna, true).await.unwrap();
    let anna = principals.get_principal("anna").await.unwrap().unwrap();
    assert_eq!(anna.displayname.as_deref(), Some("Anna"));
    assert!(anna.disabled);
    assert!(
        principals
            .get_enabled_principal("anna")
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        principals.set_principal_disabled("nobody", true).await,
        Err(Error::NotFound)
    ));
}

const CLIENT_ID: &str = "rustical";

struct Idp {
    issuer: String,
    key: CoreRsaPrivateSigningKey,
    nonce: Mutex<Option<String>>,
}

/// An identity provider where everybody is `anna`
async fn start_idp() -> Arc<Idp> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    // Small, but only this test trusts it
    let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 1024).unwrap();
    let pem = key.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap();
    let idp = Arc::new(Idp {
        issuer: format!("http://{}", listener.local_addr().unwrap()),
        key: CoreRsaPrivateSigningKey::from_pem(&pem, Some(JsonWebKeyId::new("key".to_owned())))
            .unwrap(),
        nonce: Mutex::default(),
    });
    let router = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(async |Extension(idp): Extension<Arc<Idp>>| {
                let issuer = &idp.issuer;
                Json(serde_json::json!({
                    "issuer": issuer,
                    "authorization_endpoint": format!("{issuer}/authorize"),
                    "token_endpoint": format!("{issuer}/token"),
                    "userinfo_endpoint": format!("{issuer}/userinfo"),
                    "jwks_uri": format!("{issuer}/jwks"),
                    "response_types_supported": ["code"],
                    "subject_types_supported": ["public"],
                    "id_token_signing_alg_values_supported": ["RS256"],
                }))
            }),
        )
        .route(
            "/jwks",
            get(async |Extension(idp): Extension<Arc<Idp>>| {
                Json(CoreJsonWebKeySet::new(vec![idp.key.as_verification_key()]))
            }),
        )
        .route(
            "/token",
            post(
                async |Extension(idp): Extension<Arc<Idp>>,
                       Form(form): Form<HashMap<String, String>>| {
                    assert_eq!(form["code"], "code");
                    let now = chrono::Utc::now();
                    let claims = CoreIdTokenClaims::new(
                        IssuerUrl::new(idp.issuer.clone()).unwrap(),
                        vec![Audience::new(CLIENT_ID.to_owned())],
                        now + chrono::Duration::minutes(5),
                        now,
                        StandardClaims::new(SubjectIdentifier::new("anna".to_owned())),
                        EmptyAdditionalClaims {},
                    )
                    .set_nonce(idp.nonce.lock().unwrap().clone().map(Nonce::new));
                    let id_token = CoreIdToken::new(
                        claims,
                        &idp.key,
                        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
                        None,
                        None,
                    )
                    .unwrap();
                    Json(serde_json::json!({
                        "access_token": "access",
                        "token_type": "Bearer",
                        "id_token": id_token.to_string(),
                    }))
                },
            ),
        )
        .route(
            "/userinfo",
            get(async || {
                Json(serde_json::json!({
                    "sub": "anna",
                    "preferred_username": "anna",
                    "email": "anna@example.org",
                    "email_verified": true,
                }))
            }),
        )
        .layer(Extension(idp.clone()));
    tokio::spawn(async move { axum::serve(listener, router).await });
    idp
}

async fn oidc_login(app: &Router, idp: &Idp) -> Answer {
    let answer = call(app, "POST", "/frontend/login/oidc", As::default(), "").await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    let cookie = answer.cookie().unwrap();
    let url: reqwest::Url = answer.headers[header::LOCATION]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    *idp.nonce.lock().unwrap() = Some(query["nonce"].clone());
    let callback = format!(
        "/frontend/login/oidc/callback?code=code&state={}",
        query["state"]
    );
    let mut answer = call(app, Method::GET.as_str(), &callback, session(&cookie), "").await;
    // The session of the login, whether or not it is sent again
    answer
        .headers
        .insert(header::SET_COOKIE, cookie.parse().unwrap());
    answer
}

#[rstest]
#[tokio::test]
async fn test_oidc_login() {
    let context = setup().await;
    let idp = start_idp().await;
    let app = app(
        &context,
        Some(OidcConfig {
            name: "Test".to_owned(),
            issuer: IssuerUrl::new(idp.issuer.clone()).unwrap(),
            client_id: ClientId::new(CLIENT_ID.to_owned()),
            client_secret: Some(ClientSecret::new(uuid::Uuid::new_v4().to_string())),
            scopes: vec![Scope::new("openid".to_owned())],
            allow_sign_up: true,
            require_group: None,
            claim_userid: Default::default(),
            additional_audiences: vec![],
            assign_memberships: HashMap::new(),
        }),
    );
    let page = "/frontend/user/anna";

    context
        .principal_store
        .set_principal_disabled("anna", true)
        .await
        .unwrap();
    let answer = oidc_login(&app, &idp).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert!(answer.body.contains("disabled"), "{}", answer.body);
    let refused = answer.cookie().unwrap();
    // Refused before anything is written
    assert_eq!(
        context.share_store.principal_email("anna").await.unwrap(),
        None
    );

    context
        .principal_store
        .set_principal_disabled("anna", false)
        .await
        .unwrap();
    // The refused login left no session that would work now
    let answer = call(&app, "GET", page, session(&refused), "").await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    let answer = oidc_login(&app, &idp).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    let cookie = answer.cookie().unwrap();
    let answer = call(&app, "GET", page, session(&cookie), "").await;
    assert_eq!(answer.status, StatusCode::OK);

    // The name for people, the id for devices
    let mut anna = context
        .principal_store
        .get_principal("anna")
        .await
        .unwrap()
        .unwrap();
    anna.displayname = Some("Anna B.".to_owned());
    context
        .principal_store
        .insert_principal(anna, true)
        .await
        .unwrap();
    let answer = call(&app, "GET", page, session(&cookie), "").await;
    assert!(answer.body.contains("Anna B.'s Profile") || answer.body.contains("Anna B.&#39;s"));
    assert!(answer.body.contains("devices: <code>anna</code>"));

    // Moved, but the claim is still the old id (or somebody else has this username now): neither
    // into the moved account nor into a new one. Sessions from before have ended too
    let moves = [PrincipalMove {
        from: "anna".to_owned(),
        to: "1".to_owned(),
    }];
    move_principals(&context.db, &moves, false).await.unwrap();
    for page in [page, "/frontend/user/1"] {
        let answer = call(&app, "GET", page, session(&cookie), "").await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    }
    let answer = oidc_login(&app, &idp).await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert!(answer.body.contains("earlier"), "{}", answer.body);
    let refused = answer.cookie().unwrap();
    let answer = call(&app, "GET", "/frontend/user/1", session(&refused), "").await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    let principals = context.principal_store.get_principals().await.unwrap();
    assert!(principals.iter().all(|principal| principal.id != "anna"));
}
