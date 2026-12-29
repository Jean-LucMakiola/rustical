//! The admin API. Every request of these tests goes through [`Admin`], which compares the answer
//! with `openapi.json`.
use axum::{Router, body::Body, extract::Request};
use http::{HeaderMap, StatusCode, header};
use rustical_admin_api::{AdminSecret, admin_router};
use rustical_store_sqlite::tests::TestStoreContext;
use serde_json::Value;
use spec::{Seen, Spec};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

mod behaviour;
mod contract;
mod family;
mod guard;
mod spec;

pub struct Admin {
    pub app: Router,
    pub secret: String,
    spec: Spec,
    seen: Mutex<Seen>,
}

#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Answer {
    /// The code of an error, with its status
    #[track_caller]
    pub fn error(&self) -> (u16, &str) {
        let code = self.body["code"].as_str();
        (self.status.as_u16(), code.unwrap_or("no error"))
    }
}

pub fn random_secret() -> String {
    format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4())
}

pub fn router(context: &TestStoreContext, secret: &str) -> Router {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    writeln!(file, "{secret}").unwrap();
    let secret = AdminSecret::from_file(file.path()).unwrap();
    admin_router(
        secret,
        Arc::new(context.principal_store.clone()),
        Arc::new(context.cal_store.clone()),
        Arc::new(context.addr_store.clone()),
        Arc::new(context.share_store.clone()),
    )
}

impl Admin {
    pub fn new(context: &TestStoreContext) -> Self {
        let secret = random_secret();
        Self {
            app: router(context, &secret),
            secret,
            spec: Spec::load(),
            seen: Mutex::default(),
        }
    }

    pub fn request(&self, method: &str, uri: &str, body: Option<&str>) -> Request {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.secret));
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        request
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_owned())))
            .unwrap()
    }

    /// Fails if `openapi.json` does not describe the answer, or the request if it succeeded
    pub async fn send(&self, request: Request) -> Answer {
        let (parts, body) = request.into_parts();
        let (method, path) = (parts.method.to_string(), parts.uri.path().to_owned());
        let sent = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let request = Request::from_parts(parts, Body::from(sent.clone()));

        let response = self.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            assert_eq!(parts.headers[header::CONTENT_TYPE], "application/json");
            serde_json::from_slice(&bytes).unwrap()
        };
        self.spec.check(
            &mut self.seen.lock().unwrap(),
            (&method, &path),
            &sent,
            parts.status.as_u16(),
            &body,
        );
        Answer {
            status: parts.status,
            headers: parts.headers,
            body,
        }
    }

    pub async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> Answer {
        let body = body.map(|body| body.to_string());
        self.send(self.request(method, uri, body.as_deref())).await
    }

    #[track_caller]
    pub fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> impl Future<Output = Value> {
        let caller = std::panic::Location::caller();
        let (method, uri) = (method.to_owned(), uri.to_owned());
        async move {
            let answer = self.call(&method, &uri, body).await;
            assert!(
                answer.status.is_success(),
                "{caller}: {method} {uri}: {answer:?}"
            );
            answer.body
        }
    }
}
