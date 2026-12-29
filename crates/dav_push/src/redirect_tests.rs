use crate::{DavPushService, Subscription, SubscriptionStore, VapidKeypair, vapid};
use async_trait::async_trait;
use axum::response::IntoResponse;
use chrono::{DateTime, TimeDelta, Utc};
use http::{StatusCode, header};
use rustical_store::Error;
use std::io::Write;
use std::sync::{Arc, Mutex};

/// Holds the IDs of subscriptions that all have the same push resource
struct TestStore {
    push_resource: String,
    ids: Mutex<Vec<String>>,
}

#[async_trait]
impl SubscriptionStore for TestStore {
    async fn get_subscriptions(&self, topic: &str) -> Result<Vec<Subscription>, Error> {
        let ids = self.ids.lock().unwrap().clone();
        Ok(ids
            .into_iter()
            .map(|id| Subscription {
                id,
                topic: topic.to_owned(),
                expiration: Utc::now() + TimeDelta::days(1),
                push_resource: self.push_resource.clone(),
                public_key: "BNfY5sCh5FqswvkO3KNHeR3vjzOSV0sSmvwS0mePb86ve6CBaoiyQYuX7PIJ0rvDLvOIa2HDWFxnDCyMB7HrqlE".to_owned(),
                public_key_type: "p256dh".to_owned(),
                auth_secret: "VG60BKYQf6ZFIEIfLB5CdQ".to_owned(),
            })
            .collect())
    }
    async fn get_subscription(&self, _id: &str) -> Result<Subscription, Error> {
        unimplemented!()
    }
    async fn upsert_subscription(&self, _sub: Subscription) -> Result<bool, Error> {
        unimplemented!()
    }
    async fn delete_subscription(&self, id: &str) -> Result<(), Error> {
        self.ids.lock().unwrap().retain(|other| other != id);
        Ok(())
    }
    async fn delete_expired_subscriptions(&self, _before: DateTime<Utc>) -> Result<u64, Error> {
        unimplemented!()
    }
}

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Starts a server that counts its requests and answers with the status, location and body
async fn server(
    status: StatusCode,
    redirect: Option<(String, String)>,
) -> (String, Arc<Mutex<usize>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(0));
    let counter = requests.clone();
    let app = axum::Router::new().fallback(move || async move {
        *counter.lock().unwrap() += 1;
        redirect.map_or_else(
            || status.into_response(),
            |(location, body)| (status, [(header::LOCATION, location)], body).into_response(),
        )
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    (origin, requests)
}

/// Sends one push message, returns the remaining subscriptions and the log
pub(super) async fn send(
    origin: &str,
    allowed_push_servers: Option<Vec<String>>,
) -> (Vec<String>, String) {
    let store = Arc::new(TestStore {
        push_resource: format!("{origin}/secret"),
        ids: Mutex::new(vec!["sub".to_owned()]),
    });
    let service = DavPushService::new(
        allowed_push_servers,
        store.clone(),
        VapidKeypair::from_pem(vapid::tests::PRIVATE_KEY_PEM).unwrap(),
    )
    .unwrap();

    let log = LogBuffer::default();
    let writer = log.clone();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    service
        .send_update("topic".to_owned(), "token".to_owned())
        .await
        .unwrap();
    drop(guard);

    let ids = store.ids.lock().unwrap().clone();
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    (ids, log)
}

#[tokio::test]
async fn test_redirect_is_not_followed() {
    for status in [
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::FOUND,
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::PERMANENT_REDIRECT,
    ] {
        for has_allowlist in [true, false] {
            let (target, target_requests) = server(StatusCode::CREATED, None).await;
            let location = format!("{target}/secret");
            // Many web servers repeat the location in the body
            let body = format!("Moved <a href=\"{location}\">here</a>");
            let (origin, requests) = server(status, Some((location, body))).await;

            let (ids, log) = send(&origin, has_allowlist.then(|| vec![origin.clone()])).await;

            assert_eq!(*requests.lock().unwrap(), 1, "{status}");
            assert_eq!(*target_requests.lock().unwrap(), 0, "{status}");
            assert_eq!(ids, ["sub"], "{status}");
            assert!(log.contains("ERROR"), "{log}");
            assert!(
                log.contains(&format!(
                    "push server 127.0.0.1, keeping the subscription: Web Push error: push server answered with status {}, redirects are not followed",
                    status.as_u16()
                )),
                "{log}"
            );
            assert!(!log.contains("secret"), "{log}");
        }
    }
}

/// web-push takes the status code and message from the body if it is JSON with these fields
#[tokio::test]
async fn test_redirect_with_json_body() {
    let (target, target_requests) = server(StatusCode::CREATED, None).await;
    let location = format!("{target}/secret");
    let body = format!(r#"{{"code":403,"errno":1,"error":"moved","message":"{location}"}}"#);
    let (origin, _) = server(StatusCode::TEMPORARY_REDIRECT, Some((location, body))).await;

    let (ids, log) = send(&origin, None).await;

    assert_eq!(*target_requests.lock().unwrap(), 0);
    assert_eq!(ids, ["sub"]);
    assert!(log.contains("status 307, redirects"), "{log}");
    assert!(!log.contains("secret"), "{log}");
}

#[tokio::test]
async fn test_delivery_without_redirect() {
    let (origin, requests) = server(StatusCode::CREATED, None).await;
    let (ids, log) = send(&origin, Some(vec![origin.clone()])).await;
    assert_eq!(*requests.lock().unwrap(), 1);
    assert_eq!(ids, ["sub"]);
    assert_eq!(log, "");
}
