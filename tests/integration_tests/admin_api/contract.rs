//! `openapi.json` describes exactly what the admin API does.
use super::{Admin, spec::Spec};
use crate::integration_tests::access::add_principal;
use http::StatusCode;
use rustical_admin_api::ErrorCode;
use rustical_store::{Calendar, CalendarWriteStore, auth::PrincipalType};
use rustical_store_sqlite::tests::test_store_context;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[tokio::test]
async fn test_routes_and_methods() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let spec = Spec::load();
    let operations = spec.operations();

    let described: BTreeSet<_> = operations.iter().map(|(path, _, _)| *path).collect();
    assert_eq!(described, rustical_admin_api::paths().into_iter().collect());

    let ids: BTreeSet<_> = operations
        .iter()
        .map(|(_, _, operation)| operation["operationId"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), operations.len());

    for path in described {
        let uri = path.replace("{kind}", "calendar").replace(['{', '}'], "");
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
            let described = operations
                .iter()
                .any(|(other, name, _)| *other == path && name.eq_ignore_ascii_case(method));
            let answer = admin.call(method, &uri, None).await;
            assert_eq!(
                answer.status != StatusCode::METHOD_NOT_ALLOWED,
                described,
                "{method} {path}"
            );
        }
    }
    let answer = admin.call("GET", "/v1/accounts", None).await;
    assert_eq!(answer.error(), (404, "no_such_route"));
}

#[test]
fn test_error_codes() {
    let spec = Spec::load();
    let code = |code: &ErrorCode| serde_json::to_value(code).unwrap();
    let described = spec.0["components"]["schemas"]["ErrorCode"]["enum"]
        .as_array()
        .unwrap();
    assert_eq!(
        described
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>(),
        ErrorCode::ALL.iter().map(|c| code(c).to_string()).collect()
    );
    for (operation, status, described) in spec.documented_answers() {
        let Some(described) = described else { continue };
        let actual = ErrorCode::ALL
            .iter()
            .find(|c| code(c) == described)
            .unwrap();
        assert_eq!(actual.status().as_u16(), status, "{operation} {described}");
    }
}

const ANN: &str = "/v1/accounts/ann";
const BEN: &str = "/v1/accounts/ben";

/// Every answer that is described occurs, with every property and enum value. That no other
/// occurs is checked with each request of all tests.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_every_answer() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let cal = &format!("{ANN}/collections/calendar/cal");
    let book = &format!("{ANN}/collections/addressbook/book");
    let expect = async |method: &str, uri: &str, body: Option<Value>, error: (u16, &str)| {
        let answer = admin.call(method, uri, body).await;
        assert_eq!(answer.error(), error, "{method} {uri}");
    };

    // Accounts
    let ann = json!({"id": "ann", "displayname": "Ann", "enabled": true});
    let new = json!({"displayname": "Ann", "enabled": true});
    assert_eq!(admin.call("PUT", ANN, Some(new.clone())).await.status, 201);
    assert_eq!(admin.call("PUT", ANN, Some(new)).await.status, 200);
    assert_eq!(admin.ok("GET", ANN, None).await, ann);
    expect(
        "PUT",
        ANN,
        Some(json!({"enabled": false})),
        (409, "account_exists"),
    )
    .await;
    admin.ok("PUT", BEN, Some(json!({}))).await;
    assert_eq!(
        admin
            .ok("PATCH", BEN, Some(json!({"enabled": false})))
            .await,
        json!({"id": "ben", "enabled": false})
    );

    // App tokens
    let tokens = &format!("{ANN}/app-tokens");
    let token = admin
        .ok("POST", tokens, Some(json!({"name": "Phone"})))
        .await;
    let token = format!("{tokens}/{}", token["id"].as_str().unwrap());
    sqlx::query("UPDATE app_tokens SET last_used = CURRENT_TIMESTAMP")
        .execute(&context.db)
        .await
        .unwrap();
    admin.ok("GET", tokens, None).await;
    admin.ok("DELETE", &token, None).await;
    expect("DELETE", &token, None, (404, "app_token_not_found")).await;
    expect(
        "POST",
        &format!("{BEN}/app-tokens"),
        Some(json!({"name": "Phone"})),
        (409, "account_disabled"),
    )
    .await;

    // Collections
    let new = json!({"displayname": "Cal", "components": ["VEVENT", "VTODO", "VJOURNAL"]});
    assert_eq!(admin.call("PUT", cal, Some(new.clone())).await.status, 201);
    assert_eq!(admin.call("PUT", cal, Some(new)).await.status, 200);
    expect(
        "PUT",
        cal,
        Some(json!({"components": ["VTODO"]})),
        (409, "collection_exists"),
    )
    .await;
    admin.ok("PUT", book, Some(json!({}))).await;
    admin
        .ok("PATCH", book, Some(json!({"displayname": "Book"})))
        .await;
    admin.ok("GET", &format!("{ANN}/collections"), None).await;
    expect("DELETE", ANN, None, (409, "account_owns_collections")).await;

    // Shares
    for collection in [cal, book] {
        for access in ["read", "write"] {
            let access = json!({"access": access});
            admin
                .ok("PUT", &format!("{collection}/shares/ben"), Some(access))
                .await;
        }
        admin
            .ok(
                "PATCH",
                &format!("{collection}/shares/ben"),
                Some(json!({"access": "read"})),
            )
            .await;
        admin.ok("GET", &format!("{collection}/shares"), None).await;
    }
    admin.ok("DELETE", &format!("{cal}/shares/ben"), None).await;
    let read = || Some(json!({"access": "read"}));
    for method in ["PATCH", "DELETE"] {
        let body = (method == "PATCH").then(read).flatten();
        expect(
            method,
            &format!("{cal}/shares/ben"),
            body,
            (404, "share_not_found"),
        )
        .await;
    }
    expect(
        "PUT",
        &format!("{cal}/shares/nobody"),
        read(),
        (404, "sharee_not_found"),
    )
    .await;
    expect(
        "PUT",
        &format!("{cal}/shares/ann"),
        read(),
        (409, "not_shareable"),
    )
    .await;
    add_principal(&context, "ben@example.com", PrincipalType::Individual, None).await;
    sqlx::query(
        "INSERT INTO principal_emails (email, principal) VALUES ('ben@example.com', 'ben')",
    )
    .execute(&context.db)
    .await
    .unwrap();
    expect(
        "PUT",
        &format!("{cal}/shares/ben@example.com"),
        read(),
        (409, "sharee_ambiguous"),
    )
    .await;
    context
        .cal_store
        .insert_calendar(Calendar {
            principal: "ann".to_owned(),
            id: "subscription".to_owned(),
            subscription_url: Some("https://example.com/holidays.ics".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    expect(
        "PUT",
        &format!("{ANN}/collections/calendar/subscription/shares/ben"),
        read(),
        (409, "not_shareable"),
    )
    .await;

    // What every operation can answer
    let bodies = [
        ("createAccount", json!({})),
        ("updateAccount", json!({"enabled": true})),
        ("createAppToken", json!({"name": "Phone"})),
        ("createCollection", json!({"components": ["VEVENT"]})),
        ("updateCollection", json!({"displayname": "Name"})),
        ("putShare", json!({"access": "read"})),
        ("updateShare", json!({"access": "read"})),
    ];
    let spec = Spec::load();
    let operations = spec
        .operations()
        .into_iter()
        .map(|(path, method, operation)| {
            let id = operation["operationId"].as_str().unwrap();
            let body = bodies
                .iter()
                .find(|(other, _)| *other == id)
                .map(|(_, body)| body.clone());
            assert_eq!(body.is_some(), operation.contains_key("requestBody"));
            (path, method.to_uppercase(), id, body)
        });
    let operations: Vec<_> = operations.collect();
    let fill = |path: &str, account: &str, collection: &str| {
        path.replace("{account}", account)
            .replace("{kind}", "calendar")
            .replace("{collection}", collection)
            .replace("{sharee}", "ben")
            .replace("{token}", "token")
    };
    for (path, method, id, body) in &operations {
        expect(
            method,
            &fill(path, "%ff", "cal"),
            body.clone(),
            (400, "invalid_request"),
        )
        .await;
        if *id != "createAccount" {
            expect(
                method,
                &fill(path, "nobody", "cal"),
                body.clone(),
                (404, "account_not_found"),
            )
            .await;
        }
        if path.contains("{collection}") && *id != "createCollection" {
            expect(
                method,
                &fill(path, "ann", "none"),
                body.clone(),
                (404, "collection_not_found"),
            )
            .await;
        }
        let path = fill(path, "ann", "cal");
        let mut request = admin.request(method, &path, None);
        request.headers_mut().clear();
        assert_eq!(admin.send(request).await.error(), (401, "unauthorized"));
        if let Some(body) = body {
            let mut unknown = body.clone();
            unknown["unknown"] = json!(1);
            expect(method, &path, Some(unknown), (400, "invalid_request")).await;
            expect(method, &path, Some(json!([])), (400, "invalid_request")).await;
            let large = format!("{body}{}", " ".repeat(16 * 1024));
            let answer = admin.send(admin.request(method, &path, Some(&large))).await;
            assert_eq!(answer.error(), (413, "body_too_large"));
            let mut request = admin.request(method, &path, Some(&body.to_string()));
            request.headers_mut().remove("content-type");
            assert_eq!(
                admin.send(request).await.error(),
                (415, "unsupported_media_type")
            );
        }
    }
    admin
        .ok("DELETE", &format!("{ANN}?delete_collections=true"), None)
        .await;
    context.db.close().await;
    for (path, method, _, body) in &operations {
        let answer = admin
            .call(method, &fill(path, "ann", "cal"), body.clone())
            .await;
        assert_eq!(answer.error(), (500, "internal"));
        assert_eq!(answer.body["message"], "Something went wrong, see the log");
    }

    let seen = admin.seen.lock().unwrap();
    let missing: Vec<_> = spec
        .documented_answers()
        .difference(&seen.answers)
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "described, but never answered: {missing:?}"
    );

    let (mut requests, mut responses) = (BTreeSet::new(), BTreeSet::new());
    for (_, _, operation) in spec.operations() {
        if let Some(body) = operation.get("requestBody") {
            spec.properties(
                &body["content"]["application/json"]["schema"],
                &mut requests,
            );
        }
        for response in operation["responses"].as_object().unwrap().values() {
            if response.get("x-error-codes").is_none() && response.get("content").is_some() {
                spec.properties(
                    &response["content"]["application/json"]["schema"],
                    &mut responses,
                );
            }
        }
    }
    let missing: Vec<_> = requests.difference(&seen.requests).collect();
    assert!(missing.is_empty(), "described, but never sent: {missing:?}");
    let missing: Vec<_> = responses.difference(&seen.responses).collect();
    assert!(
        missing.is_empty(),
        "described, but never answered: {missing:?}"
    );
}
