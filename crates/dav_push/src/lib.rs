#![warn(clippy::all, clippy::pedantic, clippy::nursery)]
#![allow(clippy::missing_errors_doc)]
mod allowed_push_servers;
mod extension;
mod precondition;
mod prop;
pub mod register;
pub use allowed_push_servers::AllowedPushServers;
use chrono::Utc;
pub use extension::*;
pub use precondition::PushPrecondition;
pub use prop::*;
use reqwest::Url;
use rustical_store::{CollectionOperation, CollectionOperationInfo};
use rustical_xml::{XmlRootTag, XmlSerialize, XmlSerializeRoot};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::mpsc::Receiver;
use tracing::{error, info, warn};
use web_push::{
    Claims, ContentEncoding, VapidSignatureBuilder, WebPushError, WebPushMessage,
    WebPushMessageBuilder,
    request_builder::{build_request, parse_response},
};

/// Push servers have no reason to send more than a short error message
const MAX_RESPONSE_SIZE: usize = 64 * 1024;

mod endpoints;
pub use endpoints::subscription_service;

pub(crate) mod vapid;
pub use vapid::{VapidError, VapidKeypair, VapidPublicKey, VapidPublicKeyB64};

mod store;
pub use store::*;

mod subscription;
pub use subscription::*;

#[derive(XmlSerialize, Debug)]
pub struct ContentUpdate {
    #[xml(ns = "rustical_dav::namespace::NS_DAV")]
    sync_token: String,
}

#[derive(XmlSerialize, XmlRootTag, Debug)]
#[xml(root = "push-message", ns = "rustical_dav::namespace::NS_DAVPUSH")]
#[xml(ns_prefix(
    rustical_dav::namespace::NS_DAVPUSH = "",
    rustical_dav::namespace::NS_DAV = "D",
))]
struct PushMessage {
    #[xml(ns = "rustical_dav::namespace::NS_DAVPUSH")]
    topic: String,
    #[xml(ns = "rustical_dav::namespace::NS_DAVPUSH")]
    content_update: Option<ContentUpdate>,
}

#[derive(Debug, thiserror::Error)]
pub enum DavPushError {
    #[error(transparent)]
    StoreError(#[from] rustical_store::Error),
    #[error("Could not serialize push message: {0}")]
    XmlError(#[from] std::io::Error),
    #[error("Web Push error: {}", describe_web_push_error(.0))]
    WebPushError(#[from] web_push::WebPushError),
    #[error("Web Push error: {0}")]
    TransportError(String),
}

impl DavPushError {
    /// 404 and 410 mean the subscription is gone for good (RFC 8030, section 7.3)
    #[must_use]
    pub const fn is_subscription_gone(&self) -> bool {
        matches!(
            self,
            Self::WebPushError(
                web_push::WebPushError::EndpointNotFound(_)
                    | web_push::WebPushError::EndpointNotValid(_)
            )
        )
    }
}

#[derive(Debug)]
pub struct DavPushService<DP: SubscriptionStore> {
    allowed_push_servers: AllowedPushServers,
    /// IDs of the skipped subscriptions that are already in the log
    logged_skips: Mutex<HashSet<String>>,
    dav_push_store: Arc<DP>,
    client: reqwest::Client,
    vapid_key: VapidKeypair,
}

impl<DP: SubscriptionStore> DavPushService<DP> {
    pub fn new(
        allowed_push_servers: impl Into<AllowedPushServers>,
        dav_push_store: Arc<DP>,
        vapid_key: VapidKeypair,
    ) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(10))
            // A redirect could lead anywhere, also to servers that are not in allowed_push_servers
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            allowed_push_servers: allowed_push_servers.into(),
            logged_skips: Mutex::default(),
            dav_push_store,
            client,
            vapid_key,
        })
    }

    /// This is the entrypoint of the service
    pub async fn notifier_loop(&self, mut recv: Receiver<CollectionOperation>) {
        loop {
            // Make sure we don't flood the subscribers
            tokio::time::sleep(Duration::from_secs(10)).await;
            let mut operations = Vec::new();
            recv.recv_many(&mut operations, 100).await;

            // Right now we just have to show the latest content update by topic
            // This might become more complicated in the future depending on what kind of updates
            // we add

            let changes: Vec<(String, String)> = operations
                .into_iter()
                .filter_map(|operation| {
                    if let CollectionOperationInfo::Content { sync_token } = operation.data {
                        Some((operation.topic, sync_token))
                    } else {
                        None
                    }
                })
                // Deduplicate by topic, keep latest change
                .collect::<HashMap<_, _>>()
                .into_iter()
                .collect();

            for (topic, synctoken) in changes {
                if let Err(err) = self.send_update(topic, synctoken).await {
                    error!("{err}");
                }
            }
        }
    }

    async fn send_update(&self, topic: String, sync_token: String) -> Result<(), DavPushError> {
        let subscriptions = self.dav_push_store.get_subscriptions(&topic).await?;
        if subscriptions.is_empty() {
            return Ok(());
        }

        let push_message = PushMessage {
            topic,
            content_update: Some(ContentUpdate { sync_token }),
        };

        let payload = push_message.serialize_to_string()?;

        for subscription in subscriptions {
            if subscription.is_expired(&Utc::now()) {
                info!(
                    "Deleting subscription {} on topic {} because it is expired",
                    subscription.id, subscription.topic
                );
                self.try_delete_subscription(&subscription.id).await;
                continue;
            }

            let Ok(url) = Url::parse(&subscription.push_resource) else {
                warn!(
                    "Deleting subscription {} on topic {} because of invalid URL",
                    subscription.id, subscription.topic
                );
                self.try_delete_subscription(&subscription.id).await;
                continue;
            };

            // Registration already checks this, but the subscription might be older than the setting
            if !self.allowed_push_servers.allows(&url) {
                self.log_skip(&subscription, &url);
                continue;
            }

            let sub_id = subscription.id.clone();
            let sub_topic = subscription.topic.clone();
            match self
                .send_payload_to_subscriber(subscription, &payload)
                .await
            {
                Ok(()) => {}
                Err(err) if err.is_subscription_gone() => {
                    info!(
                        "Deleting subscription {sub_id} on topic {sub_topic} because push server {} says it no longer exists: {err}",
                        url.host_str().unwrap_or_default()
                    );
                    self.try_delete_subscription(&sub_id).await;
                }
                Err(err) => {
                    error!(
                        "Could not send a WebDAV Push notification to push server {}, keeping the subscription: {err}",
                        url.host_str().unwrap_or_default()
                    );
                }
            }
        }

        Ok(())
    }
    async fn send_payload_to_subscriber(
        &self,
        subscription: Subscription,
        payload: &str,
    ) -> Result<(), DavPushError> {
        let message = build_message(self.vapid_key.clone(), subscription, payload)?;
        let (status, size) = self
            .send_message(message)
            .await
            .map_err(|err| DavPushError::TransportError(describe_transport_error(&err)))?;
        if size > MAX_RESPONSE_SIZE {
            return Err(WebPushError::ResponseTooLarge.into());
        }
        // Leave out the response body: It often contains the full push URL, which lets anyone send
        // messages to the client. web-push would also prefer a status code in the body to the real one.
        Ok(parse_response(status, Vec::new())?)
    }

    /// Returns the status and the size of the response body, stops reading above `MAX_RESPONSE_SIZE`.
    ///
    /// `web_push::ReqwestWebPushClient` would put the response body into its errors.
    async fn send_message(
        &self,
        message: WebPushMessage,
    ) -> Result<(http::StatusCode, usize), reqwest::Error> {
        let (parts, body) = build_request::<reqwest::Body>(message).into_parts();
        let mut response = self
            .client
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers)
            .body(body)
            .send()
            .await?;
        let mut size = 0;
        while size <= MAX_RESPONSE_SIZE
            && let Some(chunk) = response.chunk().await?
        {
            size += chunk.len();
        }
        Ok((response.status(), size))
    }

    /// Logs once per subscription that its push server is not allowed.
    /// Only mentions the origin since the full URL lets anyone send messages to the client.
    fn log_skip(&self, subscription: &Subscription, url: &Url) {
        let is_new = self
            .logged_skips
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(subscription.id.clone());
        if is_new {
            warn!(
                "Not sending to subscription {} on topic {} because its push server {} is not in allowed_push_servers",
                subscription.id,
                subscription.topic,
                url.origin().unicode_serialization()
            );
        }
    }

    // Try to delete a subscription ignoring any errors
    async fn try_delete_subscription(&self, sub_id: &str) {
        if let Err(err) = self.dav_push_store.delete_subscription(sub_id).await {
            error!("Error deleting subsciption: {err}");
        }
    }
}

fn build_message(
    vapid_key: VapidKeypair,
    subscription: Subscription,
    payload: &str,
) -> Result<WebPushMessage, DavPushError> {
    let subscription_info: web_push::SubscriptionInfo = subscription.into();
    let signature =
        VapidSignatureBuilder::from_ec(vapid_key.0, &subscription_info).build(Claims::new())?;

    Ok(WebPushMessageBuilder::new(&subscription_info)
        .payload(ContentEncoding::Aes128Gcm, payload.as_bytes())
        .vapid_signature(signature)
        .build()?)
}

/// Leaves out the text that web-push takes from the response of the push server
fn describe_web_push_error(err: &WebPushError) -> String {
    let (WebPushError::Unauthorized(info)
    | WebPushError::BadRequest(info)
    | WebPushError::ServerError { info, .. }
    | WebPushError::NotImplemented(info)
    | WebPushError::EndpointNotValid(info)
    | WebPushError::EndpointNotFound(info)
    | WebPushError::Other(info)) = err
    else {
        return err.short_description().to_owned();
    };
    let note = if (300..400).contains(&info.code) {
        ", redirects are not followed"
    } else {
        ""
    };
    format!("push server answered with status {}{note}", info.code)
}

/// Only uses fixed texts: The error can contain the full URL and its sources can contain text from
/// the push server (e.g. the debug data of an HTTP/2 GOAWAY frame).
fn describe_transport_error(err: &reqwest::Error) -> String {
    let problem = if err.is_builder() {
        "invalid request"
    } else if err.is_connect() {
        "could not connect to push server"
    } else {
        "connection to push server failed"
    };
    if err.is_timeout() {
        return format!("{problem} (timed out)");
    }
    let sources = std::iter::successors(std::error::Error::source(err), |err| err.source());
    sources
        .filter_map(|err| err.downcast_ref::<std::io::Error>())
        .last()
        .map_or_else(
            || problem.to_owned(),
            |err| format!("{problem} ({})", err.kind()),
        )
}

#[cfg(test)]
mod log_tests;
#[cfg(test)]
mod redirect_tests;

#[cfg(test)]
mod tests {
    use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
    use insta::assert_debug_snapshot;

    use crate::{DavPushError, Subscription, VapidKeypair, build_message, vapid};

    fn push_service_error(status: http::StatusCode) -> DavPushError {
        web_push::request_builder::parse_response(status, vec![])
            .unwrap_err()
            .into()
    }

    #[test]
    fn test_subscription_gone() {
        use http::StatusCode;
        assert!(push_service_error(StatusCode::NOT_FOUND).is_subscription_gone());
        assert!(push_service_error(StatusCode::GONE).is_subscription_gone());
        assert!(!push_service_error(StatusCode::UNAUTHORIZED).is_subscription_gone());
        assert!(!push_service_error(StatusCode::SERVICE_UNAVAILABLE).is_subscription_gone());
    }

    /// Store with one subscription that records deletions
    struct OneSubscriptionStore {
        push_resource: String,
        deleted: std::sync::Mutex<Vec<String>>,
    }

    const SUB_ID: &str = "adaf9631-4497-47a9-8550-cd5fee203448";

    #[async_trait::async_trait]
    impl crate::SubscriptionStore for OneSubscriptionStore {
        async fn get_subscriptions(
            &self,
            topic: &str,
        ) -> Result<Vec<Subscription>, rustical_store::Error> {
            Ok(vec![Subscription {
                id: SUB_ID.to_owned(),
                topic: topic.to_owned(),
                expiration: chrono::Utc::now() + chrono::TimeDelta::days(1),
                push_resource: self.push_resource.clone(),
                public_key: "BNfY5sCh5FqswvkO3KNHeR3vjzOSV0sSmvwS0mePb86ve6CBaoiyQYuX7PIJ0rvDLvOIa2HDWFxnDCyMB7HrqlE".to_owned(),
                public_key_type: "p256dh".to_owned(),
                auth_secret: "VG60BKYQf6ZFIEIfLB5CdQ".to_owned(),
            }])
        }
        async fn get_subscription(&self, _id: &str) -> Result<Subscription, rustical_store::Error> {
            unimplemented!()
        }
        async fn upsert_subscription(
            &self,
            _sub: Subscription,
        ) -> Result<bool, rustical_store::Error> {
            unimplemented!()
        }
        async fn delete_subscription(&self, id: &str) -> Result<(), rustical_store::Error> {
            self.deleted.lock().unwrap().push(id.to_owned());
            Ok(())
        }
        async fn delete_expired_subscriptions(
            &self,
            _before: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, rustical_store::Error> {
            unimplemented!()
        }
    }

    /// Sends one push to a local push service answering `status`, returns the deleted subscriptions
    async fn deleted_after_push(status: http::StatusCode) -> Vec<String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let push_service = axum::Router::new().fallback(move || async move { status });
        tokio::spawn(async move { axum::serve(listener, push_service).await });

        let store = std::sync::Arc::new(OneSubscriptionStore {
            push_resource: format!("http://{addr}/push"),
            deleted: std::sync::Mutex::default(),
        });
        let vapid_key = VapidKeypair::from_pem(vapid::tests::PRIVATE_KEY_PEM).unwrap();
        let service = crate::DavPushService::new(None, store.clone(), vapid_key).unwrap();
        service
            .send_update("topic".to_owned(), "token".to_owned())
            .await
            .unwrap();
        store.deleted.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn test_send_deletes_gone_subscription() {
        use http::StatusCode;
        let none: Vec<String> = Vec::new();
        assert_eq!(deleted_after_push(StatusCode::GONE).await, vec![SUB_ID]);
        assert_eq!(
            deleted_after_push(StatusCode::NOT_FOUND).await,
            vec![SUB_ID]
        );
        assert_eq!(deleted_after_push(StatusCode::CREATED).await, none);
        assert_eq!(
            deleted_after_push(StatusCode::SERVICE_UNAVAILABLE).await,
            none
        );
    }

    #[test]
    fn test_build_message_valid() {
        let vapid_key = VapidKeypair::from_pem(vapid::tests::PRIVATE_KEY_PEM).unwrap();
        let subscription = Subscription {
            topic: "d0be5c46-36a4-4019-a0f9-e47a3e386096".to_string(),
            id: "adaf9631-4497-47a9-8550-cd5fee203448".to_string(),
            expiration: NaiveDateTime::new(
                NaiveDate::from_ymd_opt(2021, 1, 1).unwrap(),
                NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
            ).and_utc(),
            auth_secret: "VG60BKYQf6ZFIEIfLB5CdQ".to_string(),
            push_resource: "https://ntfy.example.com/upL00-v4L3SGM2".to_string(),
            public_key: "BNfY5sCh5FqswvkO3KNHeR3vjzOSV0sSmvwS0mePb86ve6CBaoiyQYuX7PIJ0rvDLvOIa2HDWFxnDCyMB7HrqlE".to_string(),
            public_key_type: "p256dh".to_string(),
        };
        let payload = "asd";
        let message = build_message(vapid_key, subscription, payload).unwrap();
        assert_debug_snapshot!(message.endpoint, @"https://ntfy.example.com/upL00-v4L3SGM2");
        assert_debug_snapshot!(message.ttl, @"2419200");
        assert_debug_snapshot!(message.urgency, @"None");
        assert_debug_snapshot!(message.topic, @"None");
    }
}
