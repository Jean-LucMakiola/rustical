//! Who gets in, and what ends up in the log.
use super::{Admin, random_secret, router};
use crate::integration_tests::get_app;
use axum::{body::Body, extract::Request};
use http::{StatusCode, header};
use rustical_store_sqlite::tests::test_store_context;
use serde_json::json;
use std::{
    cell::RefCell,
    io::Write,
    sync::Once,
    task::{Context, Poll, Waker},
};
use tower::ServiceExt;
use tracing_subscriber::{
    Layer, filter::dynamic_filter_fn, layer::SubscriberExt, util::SubscriberInitExt,
};

/// `user` exists in every test store
const USER: &str = "/v1/accounts/user";

#[tokio::test]
async fn test_nothing_without_the_secret() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let secret = &admin.secret;
    let wrong = [
        vec![],
        vec![String::new()],
        vec!["Bearer".to_owned()],
        vec!["Bearer ".to_owned()],
        vec![secret.clone()],
        vec![format!("Bearer {}", random_secret())],
        vec![format!("Bearer {}", &secret[1..])],
        vec![format!("Bearer {secret}x")],
        vec![format!("Bearer {}", secret.to_uppercase())],
        vec![format!("Basic {secret}")],
        // More than one: a proxy and the server could each look at another
        vec![
            format!("Bearer {secret}"),
            format!("Bearer {}", random_secret()),
        ],
        vec![format!("Bearer {secret}"), format!("Bearer {secret}")],
    ];
    for values in wrong {
        for (method, uri) in [
            ("GET", USER),
            ("PATCH", USER),
            ("DELETE", USER),
            ("POST", USER),
            ("GET", "/v1/unknown"),
            ("GET", "/"),
        ] {
            let mut request = admin.request(method, uri, Some(r#"{"enabled": false}"#));
            request.headers_mut().remove(header::AUTHORIZATION);
            for value in &values {
                request
                    .headers_mut()
                    .append(header::AUTHORIZATION, value.parse().unwrap());
            }
            let answer = admin.send(request).await;
            assert_eq!(answer.error(), (401, "unauthorized"), "{values:?}");
            assert_eq!(answer.headers[header::WWW_AUTHENTICATE], "Bearer");
            assert_eq!(answer.headers[header::CONNECTION], "close");
        }
    }
    assert_eq!(admin.ok("GET", USER, None).await["enabled"], true);

    let mut request = admin.request("GET", USER, None);
    let value = format!("bearer {secret}").parse().unwrap();
    request.headers_mut().insert(header::AUTHORIZATION, value);
    assert_eq!(admin.send(request).await.status, StatusCode::OK);
}

/// Neither with the secret nor as a signed-in user
#[tokio::test]
async fn test_not_on_the_public_port() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let public = get_app(context.clone());
    for path in rustical_admin_api::paths() {
        let uri = path
            .replace("{account}", "user")
            .replace("{kind}", "calendar")
            .replace(['{', '}'], "");
        for method in ["GET", "PUT", "PATCH", "POST", "DELETE"] {
            for authorization in [
                format!("Bearer {}", admin.secret),
                "Basic dXNlcjpwYXNz".to_owned(),
            ] {
                let mut request = admin.request(method, &uri, Some("{}"));
                let value = authorization.parse().unwrap();
                request.headers_mut().insert(header::AUTHORIZATION, value);
                let status = public.clone().oneshot(request).await.unwrap().status();
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            }
        }
    }
    admin.ok("GET", USER, None).await;
}

/// A caller that hangs up cannot leave a change half done or unlogged
#[tokio::test]
async fn test_change_completes_without_the_caller() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let request = admin.request("PATCH", USER, Some(r#"{"enabled": false}"#));
    let mut response = Box::pin(admin.app.clone().oneshot(request));
    let poll = response
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(poll, Poll::Pending));
    drop(response);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while admin.ok("GET", USER, None).await["enabled"] == true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

thread_local! {
    /// What this thread has logged, if it wants to know
    static LOG: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

struct Log;

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        LOG.with_borrow_mut(|log| log.as_mut().map_or(Ok(buf.len()), |log| log.write(buf)))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// From now on, at all levels. One subscriber for all threads: which log points are in use is
/// remembered for the whole process, so subscribers of single threads miss some.
fn start_log() {
    static START: Once = Once::new();
    START.call_once(|| {
        let layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(|| Log)
            .with_filter(dynamic_filter_fn(|_, _| LOG.with_borrow(Option::is_some)));
        tracing_subscriber::registry().with(layer).init();
    });
    LOG.set(Some(vec![]));
}

fn take_log() -> String {
    String::from_utf8(LOG.replace(Some(vec![])).unwrap()).unwrap()
}

/// Every change is logged with what it did and to whom, and no name or secret at any level
#[tokio::test]
async fn test_audit_log() {
    start_log();
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let ann = "/v1/accounts/ann";
    let cal = "/v1/accounts/ann/collections/calendar/cal";
    let share = "/v1/accounts/ann/collections/calendar/cal/shares/user";
    let mut everything = String::new();
    let mut step = async |method: &str, uri: &str, body, expected: &str| {
        take_log();
        let answer = admin.ok(method, uri, body).await;
        let written = take_log();
        let changes: Vec<_> = written
            .lines()
            .filter(|line| line.contains("admin API: "))
            .collect();
        if expected.is_empty() {
            assert!(changes.is_empty(), "{changes:?}");
        } else {
            assert_eq!(changes.len(), 1, "{method} {uri}: {changes:?}");
            assert!(changes[0].contains(" INFO "), "{}", changes[0]);
            assert!(
                changes[0].ends_with(expected),
                "{} instead of {expected}",
                changes[0]
            );
        }
        everything.push_str(&written);
        answer
    };

    let name = |name: &str| Some(json!({"displayname": name}));
    step(
        "PUT",
        ann,
        name("CANARY-1"),
        r#"admin API: account created account="ann" enabled=true"#,
    )
    .await;
    step("PUT", ann, name("CANARY-2"), "").await;
    step(
        "PATCH",
        ann,
        Some(json!({"enabled": false})),
        r#"admin API: account disabled account="ann""#,
    )
    .await;
    step(
        "PATCH",
        ann,
        Some(json!({"enabled": true})),
        r#"admin API: account enabled account="ann""#,
    )
    .await;
    step(
        "PATCH",
        ann,
        name("CANARY-6"),
        r#"admin API: account renamed account="ann""#,
    )
    .await;
    let body = Some(json!({"displayname": "CANARY-3", "components": ["VEVENT"]}));
    let id = r#"account="ann" kind=Calendar collection="cal""#;
    step(
        "PUT",
        cal,
        body,
        &format!("admin API: collection created {id}"),
    )
    .await;
    step(
        "PATCH",
        cal,
        name("CANARY-4"),
        &format!("admin API: collection renamed {id}"),
    )
    .await;
    let id = format!(r#"{id} sharee="user""#);
    let access = |access: &str| Some(json!({"access": access}));
    step(
        "PUT",
        share,
        access("read"),
        &format!(r#"admin API: collection shared {id} access="read""#),
    )
    .await;
    step(
        "PATCH",
        share,
        access("write"),
        &format!(r#"admin API: share changed {id} access="write""#),
    )
    .await;
    step(
        "DELETE",
        share,
        None,
        &format!("admin API: share ended {id}"),
    )
    .await;
    for uri in [
        ann,
        "/v1/accounts/ann/collections",
        "/v1/accounts/ann/collections/calendar/cal/shares",
    ] {
        step("GET", uri, None, "").await;
    }
    step(
        "DELETE",
        "/v1/accounts/ann?delete_collections=true",
        None,
        r#"admin API: account deleted account="ann" delete_collections=true"#,
    )
    .await;

    // The id of an app token is only known afterwards
    take_log();
    let tokens = "/v1/accounts/user/app-tokens";
    let token = admin
        .ok("POST", tokens, Some(json!({"name": "CANARY-5"})))
        .await;
    let (id, secret) = (
        token["id"].as_str().unwrap(),
        token["secret"].as_str().unwrap(),
    );
    admin.ok("GET", tokens, None).await;
    admin.ok("DELETE", &format!("{tokens}/{id}"), None).await;
    let written = take_log();
    for change in ["created", "revoked"] {
        let expected = format!(r#"admin API: app token {change} account="user" app_token="{id}""#);
        assert!(
            written.lines().any(|line| line.ends_with(&expected)),
            "{written}"
        );
    }
    everything.push_str(&written);

    let mut request = admin.request("GET", ann, None);
    let wrong = random_secret();
    let value = format!("Bearer {wrong}").parse().unwrap();
    request.headers_mut().insert(header::AUTHORIZATION, value);
    admin.send(request).await;
    let written = take_log();
    assert!(written.contains("WARN"), "{written}");
    everything.push_str(&written);

    for canary in ["CANARY", secret, &wrong, &admin.secret] {
        assert!(!everything.contains(canary), "{everything}");
    }
}

/// A made-up account name cannot write lines of its own into the log
#[tokio::test]
async fn test_log_injection() {
    start_log();
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    admin
        .call("DELETE", "/v1/accounts/a%0Aadmin%20API:%20forged", None)
        .await;
    sqlx::query(
        "INSERT INTO principals (id, principal_type) VALUES ('a\nadmin API: forged', 'INDIVIDUAL')",
    )
    .execute(&context.db)
    .await
    .unwrap();
    admin
        .ok("DELETE", "/v1/accounts/a%0Aadmin%20API:%20forged", None)
        .await;
    let log = take_log();
    assert!(log.contains("account deleted"));
    assert!(
        !log.lines().any(|line| line.starts_with("admin API")),
        "{log}"
    );
}

#[tokio::test]
async fn test_secret_is_not_in_answers() {
    let context = test_store_context().await;
    let secret = random_secret();
    let request = Request::builder()
        .uri(format!("/v1/{secret}"))
        .body(Body::empty())
        .unwrap();
    let response = router(&context, &secret).oneshot(request).await.unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(!String::from_utf8(body.to_vec()).unwrap().contains(&secret));
}
