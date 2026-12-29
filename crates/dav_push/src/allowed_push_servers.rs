use crate::PushPrecondition;
use reqwest::Url;
use std::sync::Arc;

/// The push servers that `RustiCal` may contact, given as URL origins.
/// Without a list every push server is allowed.
#[derive(Debug, Clone, Default)]
pub struct AllowedPushServers(Option<Arc<[String]>>);

impl From<Option<Vec<String>>> for AllowedPushServers {
    fn from(origins: Option<Vec<String>>) -> Self {
        Self(origins.map(Into::into))
    }
}

impl AllowedPushServers {
    /// Whether push messages may be sent to this URL.
    /// Compares the whole origin, so scheme, host and port have to match.
    #[must_use]
    pub fn allows(&self, push_resource: &Url) -> bool {
        self.0
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&push_resource.origin().unicode_serialization()))
    }

    /// Checks the push resource of a client that wants to register a subscription
    pub fn check_registration(&self, push_resource: &str) -> Result<(), PushPrecondition> {
        let url = Url::parse(push_resource).map_err(|_| PushPrecondition::InvalidSubscription)?;
        // Sending only supports HTTP and parses the push resource as a `http::Uri`, which is
        // stricter than `Url`: that one for example ignores surrounding whitespace
        if !matches!(url.scheme(), "http" | "https") || push_resource.parse::<http::Uri>().is_err()
        {
            return Err(PushPrecondition::InvalidSubscription);
        }
        if self.allows(&url) {
            Ok(())
        } else {
            Err(PushPrecondition::PushNotAvailable)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AllowedPushServers;
    use crate::{
        DavPushService, PushPrecondition, Subscription, SubscriptionStore, VapidKeypair, vapid,
    };
    use async_trait::async_trait;
    use chrono::{DateTime, TimeDelta, Utc};
    use rustical_store::Error;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    fn allow(origins: &[&str]) -> AllowedPushServers {
        Some(origins.iter().map(ToString::to_string).collect::<Vec<_>>()).into()
    }

    #[test]
    fn test_check_registration() {
        let allowed = allow(&["https://push.example.com", "http://localhost:8080"]);
        for push_resource in [
            "https://push.example.com/secret",
            "https://push.example.com:443/secret",
            "https://PUSH.example.com/secret",
            "http://localhost:8080/secret",
        ] {
            assert_eq!(
                allowed.check_registration(push_resource),
                Ok(()),
                "{push_resource}"
            );
        }
        for push_resource in [
            "https://other.example.com/secret",
            "https://push.example.com:8443/secret",
            "http://push.example.com/secret",
            "http://localhost/secret",
            "https://push.example.com.evil.example/secret",
            "https://push.example.com@evil.example/secret",
        ] {
            assert_eq!(
                allowed.check_registration(push_resource),
                Err(PushPrecondition::PushNotAvailable),
                "{push_resource}"
            );
        }
    }

    #[test]
    fn test_check_registration_without_list() {
        let any = AllowedPushServers::default();
        assert_eq!(any.check_registration("https://anywhere.example/"), Ok(()));
        // An empty list is still a list
        assert_eq!(
            allow(&[]).check_registration("https://anywhere.example/"),
            Err(PushPrecondition::PushNotAvailable)
        );
    }

    #[test]
    fn test_check_registration_invalid_url() {
        for allowed in [
            AllowedPushServers::default(),
            allow(&["https://push.example.com"]),
        ] {
            for push_resource in [
                "",
                "not a url",
                "/secret",
                "https://",
                // Valid for `Url` and with an allowed origin, but nothing could be sent there
                "\n    https://push.example.com/secret\n",
                "https://push.example.com\\secret",
                "blob:https://push.example.com/secret",
                "mailto:user@push.example.com",
            ] {
                assert_eq!(
                    allowed.check_registration(push_resource),
                    Err(PushPrecondition::InvalidSubscription),
                    "{push_resource:?}"
                );
            }
        }
    }

    /// Holds one subscription for every push resource and panics on every change
    struct FixedStore(Vec<String>);

    #[async_trait]
    impl SubscriptionStore for FixedStore {
        async fn get_subscriptions(&self, topic: &str) -> Result<Vec<Subscription>, Error> {
            Ok(self
                .0
                .iter()
                .enumerate()
                .map(|(i, push_resource)| Subscription {
                    id: format!("sub-{i}"),
                    topic: topic.to_owned(),
                    expiration: Utc::now() + TimeDelta::days(1),
                    push_resource: push_resource.clone(),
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
        async fn delete_subscription(&self, _id: &str) -> Result<(), Error> {
            unimplemented!()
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

    /// Starts a push server that counts the requests it gets
    async fn push_server() -> (String, Arc<Mutex<usize>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(0));
        let counter = requests.clone();
        let app = axum::Router::new().fallback(move || async move {
            *counter.lock().unwrap() += 1;
            http::StatusCode::CREATED
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        (origin, requests)
    }

    #[tokio::test]
    async fn test_send_skips_and_logs_disallowed_push_server() {
        let (allowed_origin, allowed_requests) = push_server().await;
        let (other_origin, other_requests) = push_server().await;

        let store = FixedStore(vec![
            format!("{other_origin}/secret"),
            format!("{allowed_origin}/secret"),
        ]);
        let service = DavPushService::new(
            allow(&[&allowed_origin]),
            Arc::new(store),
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
        for sync_token in ["1", "2"] {
            service
                .send_update("topic".to_owned(), sync_token.to_owned())
                .await
                .unwrap();
        }
        drop(guard);

        assert_eq!(*allowed_requests.lock().unwrap(), 2);
        assert_eq!(*other_requests.lock().unwrap(), 0);

        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert_eq!(log.matches(&other_origin).count(), 1, "{log}");
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("sub-0"), "{log}");
        assert!(!log.contains("secret"), "{log}");
    }
}
