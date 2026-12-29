//! The push URL works like a secret, so neither the URL nor anything a push server answers may end up
//! in the log. The push URL in these tests always ends with "secret".
use crate::redirect_tests::send;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Starts a server that sends these bytes to every client and then closes the connection
async fn raw_server(response: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.read(&mut [0; 16 * 1024]).await;
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
            // Closing with unread data would reset the connection
            let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
        }
    });
    origin
}

fn response(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} secret reason\r\nX-Url: /secret\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Sends a push message, checks the log and returns the remaining subscriptions
async fn assert_log(origin: &str, reason: &str) -> Vec<String> {
    let (ids, log) = send(origin, None).await;
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains("127.0.0.1"), "{log}");
    assert!(log.contains(reason), "{log}");
    assert!(!log.contains("secret"), "{log}");
    ids
}

#[tokio::test]
async fn test_error_status() {
    for status in [
        300, 304, 400, 401, 403, 404, 405, 410, 413, 418, 429, 500, 502, 503, 504,
    ] {
        for body in [
            String::new(),
            "<p>No such page: <a href=\"/secret\">secret</a></p>".to_owned(),
            r#"{"error":"secret"}"#.to_owned(),
            // web-push reads exactly these fields
            r#"{"code":299,"errno":298,"error":"secret","message":"/secret"}"#.to_owned(),
        ] {
            // A 304 has no body
            let body = if status == 304 { "" } else { &body };
            let origin = raw_server(response(status, body)).await;
            let reason = if status == 413 {
                "payload_too_large".to_owned()
            } else {
                format!("push server answered with status {status}")
            };
            let ids = assert_log(&origin, &reason).await;
            // Whether these two mean that the subscription is gone doesn't matter here
            if ![404, 410].contains(&status) {
                assert_eq!(ids, ["sub"], "{status}");
            }
        }
    }
}

#[tokio::test]
async fn test_success_is_not_logged() {
    let origin = raw_server(response(201, "/secret")).await;
    let (ids, log) = send(&origin, None).await;
    assert_eq!(ids, ["sub"]);
    assert_eq!(log, "");
}

#[tokio::test]
async fn test_response_too_large() {
    for status in [201, 404, 500] {
        let origin = raw_server(response(status, &"secret".repeat(20_000))).await;
        assert_eq!(assert_log(&origin, "response_too_large").await, ["sub"]);
    }
}

#[tokio::test]
async fn test_connection_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let reason = "could not connect to push server (connection refused)";
    assert_eq!(assert_log(&origin, reason).await, ["sub"]);
}

#[tokio::test]
async fn test_broken_response() {
    for response in [
        String::new(),
        "secret".to_owned(),
        "HTTP/1.1 secret\r\n\r\n".to_owned(),
        // Ends before the announced length
        "HTTP/1.1 404 Not Found\r\nContent-Length: 100\r\n\r\nsecret".to_owned(),
    ] {
        let origin = raw_server(response).await;
        let reason = "connection to push server failed";
        assert_eq!(assert_log(&origin, reason).await, ["sub"]);
    }
}

#[tokio::test]
async fn test_unsupported_scheme() {
    let reason = "Web Push error: invalid request";
    assert_eq!(assert_log("ftp://127.0.0.1", reason).await, ["sub"]);
}
