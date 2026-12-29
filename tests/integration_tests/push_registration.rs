use super::{ResponseExtractString, get_app_with_push_servers};
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use headers::{Authorization, HeaderMapExt};
use http::{StatusCode, header};
use rstest::rstest;
use rustical_dav_push::{AllowedPushServers, SubscriptionStore};
use rustical_store::{AddressbookReadStore, calendar_store::CalendarReadStore};
use rustical_store_sqlite::tests::{TestStoreContext, test_store_context};
use tower::ServiceExt;

const ALLOWED: &str = "https://push.example.com";
const PUSH_NOT_AVAILABLE: &str = "push-not-available";
const INVALID_SUBSCRIPTION: &str = "invalid-subscription";

#[derive(Clone, Copy)]
enum Collection {
    Calendar,
    Addressbook,
}

impl Collection {
    const fn url(self) -> &'static str {
        match self {
            Self::Calendar => "/caldav/principal/user/collection",
            Self::Addressbook => "/carddav/principal/user/collection",
        }
    }

    async fn create(self, app: &axum::Router) {
        let resourcetype = match self {
            Self::Calendar => r#"<C:calendar xmlns:C="urn:ietf:params:xml:ns:caldav"/>"#,
            Self::Addressbook => r#"<C:addressbook xmlns:C="urn:ietf:params:xml:ns:carddav"/>"#,
        };
        let response = send(
            app,
            "MKCOL",
            self.url(),
            format!(
                r#"<mkcol xmlns="DAV:"><set><prop>
                    <resourcetype><collection/>{resourcetype}</resourcetype>
                    <displayname>Collection</displayname>
                </prop></set></mkcol>"#
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    async fn register(self, app: &axum::Router, push_resource: &str) -> Response {
        send(
            app,
            "POST",
            self.url(),
            format!(
                r#"<?xml version="1.0" encoding="utf-8" ?>
<push-register xmlns="https://bitfire.at/webdav-push">
    <subscription>
        <web-push-subscription>
            <push-resource>{push_resource}</push-resource>
            <subscription-public-key type="p256dh">BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4</subscription-public-key>
            <auth-secret>BTBZMqHH6r4Tts7J_aSIgg</auth-secret>
        </web-push-subscription>
    </subscription>
</push-register>"#
            ),
        )
        .await
    }

    /// ID, push resource and expiration of all subscriptions of the collection
    async fn subscriptions(self, context: &TestStoreContext) -> Vec<(String, String, i64)> {
        let topic = match self {
            Self::Calendar => {
                context
                    .cal_store
                    .get_calendar("user", "collection", false)
                    .await
                    .unwrap()
                    .push_topic
            }
            Self::Addressbook => {
                context
                    .addr_store
                    .get_addressbook("user", "collection", false)
                    .await
                    .unwrap()
                    .push_topic
            }
        };
        context
            .dav_push_store
            .get_subscriptions(&topic)
            .await
            .unwrap()
            .into_iter()
            .map(|sub| (sub.id, sub.push_resource, sub.expiration.timestamp()))
            .collect()
    }
}

async fn send(app: &axum::Router, method: &str, url: &str, body: String) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(url)
        .body(Body::from(body))
        .unwrap();
    request
        .headers_mut()
        .typed_insert(Authorization::basic("user", "pass"));
    app.clone().oneshot(request).await.unwrap()
}

async fn assert_refused(response: Response, precondition: &str) {
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/xml");
    assert!(!response.headers().contains_key(header::LOCATION));
    assert_eq!(
        response.extract_string().await,
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<error xmlns="DAV:">
    <{precondition} xmlns="https://bitfire.at/webdav-push"/>
</error>"#
        )
    );
}

fn allow(allowed: Option<&str>) -> AllowedPushServers {
    allowed.map(|origin| vec![origin.to_owned()]).into()
}

#[rstest]
#[tokio::test]
async fn test_push_register_accepted(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
    #[values(Collection::Calendar, Collection::Addressbook)] collection: Collection,
    #[values(
        (Some(ALLOWED), "https://push.example.com/secret"),
        (Some(ALLOWED), "https://push.example.com:443/secret"),
        (None, "https://other.example.com/secret"),
    )]
    (allowed, push_resource): (Option<&str>, &str),
) {
    let context = context.await;
    let app = get_app_with_push_servers(context.clone(), allow(allowed));
    collection.create(&app).await;

    let response = collection.register(&app, push_resource).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert!(response.headers().contains_key(header::LOCATION));

    let subscriptions = collection.subscriptions(&context).await;
    assert_eq!(subscriptions.len(), 1);
    assert_eq!(subscriptions[0].1, push_resource);
}

#[rstest]
#[tokio::test]
async fn test_push_register_refused(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
    #[values(Collection::Calendar, Collection::Addressbook)] collection: Collection,
    #[values(
        (Some(ALLOWED), "https://other.example.com/secret", PUSH_NOT_AVAILABLE),
        (Some(ALLOWED), "https://push.example.com:8443/secret", PUSH_NOT_AVAILABLE),
        (Some(ALLOWED), "http://push.example.com/secret", PUSH_NOT_AVAILABLE),
        (Some(ALLOWED), "not a url", INVALID_SUBSCRIPTION),
        (None, "not a url", INVALID_SUBSCRIPTION),
        (Some(ALLOWED), "\n  https://push.example.com/secret\n", INVALID_SUBSCRIPTION),
        (Some(ALLOWED), "blob:https://push.example.com/secret", INVALID_SUBSCRIPTION),
    )]
    (allowed, push_resource, precondition): (Option<&str>, &str, &str),
) {
    let context = context.await;
    let app = get_app_with_push_servers(context.clone(), allow(allowed));
    collection.create(&app).await;

    let response = collection.register(&app, push_resource).await;
    assert_refused(response, precondition).await;
    assert!(collection.subscriptions(&context).await.is_empty());
}

#[rstest]
#[tokio::test]
async fn test_push_register_refused_keeps_existing(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
    #[values(Collection::Calendar, Collection::Addressbook)] collection: Collection,
) {
    let context = context.await;
    // Both subscriptions are from before the list was configured
    let app = get_app_with_push_servers(context.clone(), allow(None));
    collection.create(&app).await;
    for push_resource in [
        "https://push.example.com/secret",
        "https://other.example.com/secret",
    ] {
        let response = collection.register(&app, push_resource).await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let before = collection.subscriptions(&context).await;
    assert_eq!(before.len(), 2);

    let app = get_app_with_push_servers(context.clone(), allow(Some(ALLOWED)));
    for push_resource in [
        "https://other.example.com/secret",
        "https://other.example.com/new-secret",
    ] {
        let response = collection.register(&app, push_resource).await;
        assert_refused(response, PUSH_NOT_AVAILABLE).await;
    }
    assert_eq!(collection.subscriptions(&context).await, before);
}
