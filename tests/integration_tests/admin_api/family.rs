//! What the admin API is for: a family is an account that nobody can sign in to, its calendars are
//! shared with each member singly.
use super::Admin;
use crate::integration_tests::{
    access::{event, send},
    get_app,
};
use http::StatusCode;
use rustical_store_sqlite::tests::test_store_context;
use serde_json::json;

#[tokio::test]
async fn test_family() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let public = get_app(context.clone());

    let mut secrets = vec![];
    for member in ["mum", "dad", "kid", "stranger"] {
        admin
            .ok(
                "PUT",
                &format!("/v1/accounts/{member}"),
                Some(json!({"enabled": true})),
            )
            .await;
        let body = Some(json!({"name": "Phone"}));
        let token = admin
            .ok("POST", &format!("/v1/accounts/{member}/app-tokens"), body)
            .await;
        secrets.push((member, token["secret"].as_str().unwrap().to_owned()));
    }
    let secret = |member: &str| {
        secrets
            .iter()
            .find(|(m, _)| *m == member)
            .unwrap()
            .1
            .as_str()
    };

    let family = "/v1/accounts/family-1";
    let calendar = &format!("{family}/collections/calendar/shared");
    // Twice, as after a crash of the caller in between
    for _ in 0..2 {
        let body = json!({"enabled": false, "displayname": "The Smiths"});
        admin.ok("PUT", family, Some(body)).await;
        let body = json!({"displayname": "Family", "components": ["VEVENT"]});
        admin.ok("PUT", calendar, Some(body)).await;
        for (member, access) in [("mum", "write"), ("dad", "write"), ("kid", "read")] {
            admin
                .ok(
                    "PUT",
                    &format!("{calendar}/shares/{member}"),
                    Some(json!({"access": access})),
                )
                .await;
        }
    }
    let answer = admin
        .call(
            "POST",
            &format!("{family}/app-tokens"),
            Some(json!({"name": "Phone"})),
        )
        .await;
    assert_eq!(answer.error(), (409, "account_disabled"));

    let shares = admin.ok("GET", &format!("{calendar}/shares"), None).await;
    let home = |member: &str| {
        let share = shares["shares"]
            .as_array()
            .unwrap()
            .iter()
            .find(|share| share["sharee"] == member);
        let id = share.map_or("shared_shared_by_family-1", |share| {
            share["collection"].as_str().unwrap()
        });
        format!("/caldav/principal/{member}/{id}")
    };
    let as_member = async |member: &str, method: &str, object: &str, body: &str| {
        let uri = format!("{}/{object}", home(member));
        send(
            &public,
            method,
            &uri,
            Some((member, secret(member))),
            &[],
            body,
        )
        .await
    };
    let dinner = event("dinner", "Dinner");
    let status = as_member("mum", "PUT", "dinner.ics", &dinner).await.0;
    assert!(status.is_success(), "{status}");
    for member in ["mum", "dad", "kid"] {
        let (status, body) = as_member(member, "GET", "dinner.ics", "").await;
        assert_eq!(status, StatusCode::OK, "{member}");
        assert!(body.contains("Dinner"));
    }
    assert!(
        as_member("dad", "PUT", "dinner.ics", &event("dinner", "Late dinner"))
            .await
            .0
            .is_success()
    );
    assert_eq!(
        as_member("kid", "PUT", "dinner.ics", &dinner).await.0,
        StatusCode::FORBIDDEN
    );
    assert_ne!(
        as_member("stranger", "GET", "dinner.ics", "").await.0,
        StatusCode::OK
    );
    for member in ["mum", "stranger"] {
        let uri = "/caldav/principal/family-1/shared/dinner.ics";
        let answer = send(&public, "GET", uri, Some((member, secret(member))), &[], "").await;
        assert!(
            !answer.0.is_success() && !answer.1.contains("inner"),
            "{member}: {answer:?}"
        );
    }

    // What one member deletes every other one who writes can add again, and it is theirs once
    let status = as_member("dad", "DELETE", "dinner.ics", "").await.0;
    assert!(status.is_success(), "{status}");
    assert_eq!(
        as_member("kid", "PUT", "dinner.ics", &dinner).await.0,
        StatusCode::FORBIDDEN
    );
    let status = as_member("mum", "PUT", "dinner.ics", &dinner).await.0;
    assert!(status.is_success(), "{status}");
    let (status, body) = as_member("dad", "PUT", "again.ics", &dinner).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body.contains("no-uid-conflict"), "{body}");

    // Blocked and back again: the calendar stays with the others meanwhile
    admin
        .ok("PATCH", "/v1/accounts/dad", Some(json!({"enabled": false})))
        .await;
    assert_eq!(
        as_member("dad", "GET", "dinner.ics", "").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        as_member("kid", "GET", "dinner.ics", "").await.0,
        StatusCode::OK
    );
    admin
        .ok("PATCH", "/v1/accounts/dad", Some(json!({"enabled": true})))
        .await;
    assert_eq!(
        as_member("dad", "GET", "dinner.ics", "").await.0,
        StatusCode::OK
    );

    // One leaves, then the family is dissolved
    admin
        .ok("DELETE", &format!("{calendar}/shares/kid"), None)
        .await;
    assert_ne!(
        as_member("kid", "GET", "dinner.ics", "").await.0,
        StatusCode::OK
    );
    assert_eq!(
        as_member("mum", "GET", "dinner.ics", "").await.0,
        StatusCode::OK
    );
    admin
        .ok("DELETE", &format!("{family}?delete_collections=true"), None)
        .await;
    for member in ["mum", "dad"] {
        assert_eq!(
            as_member(member, "GET", "dinner.ics", "").await.0,
            StatusCode::NOT_FOUND
        );
        admin
            .ok("GET", &format!("/v1/accounts/{member}"), None)
            .await;
    }
}
