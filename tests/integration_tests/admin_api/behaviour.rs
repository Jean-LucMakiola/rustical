//! What the operations do beyond the shape of their answers.
use super::Admin;
use crate::integration_tests::{
    access::{USER, event, seed_user, send},
    get_app,
};
use http::StatusCode;
use rustical_store::{AddressbookWriteStore, CalendarReadStore, CalendarWriteStore};
use rustical_store_sqlite::{PrincipalMove, move_principals, tests::test_store_context};
use serde_json::{Value, json};

const ANN: &str = "/v1/accounts/ann";
const OWNER: &str = "/v1/accounts/user";

#[tokio::test]
async fn test_create_never_changes_an_account() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    admin
        .ok("PUT", ANN, Some(json!({"displayname": "Ann"})))
        .await;
    admin
        .ok("PATCH", ANN, Some(json!({"enabled": false})))
        .await;
    let ann = json!({"id": "ann", "displayname": "Ann", "enabled": false});
    for body in [
        json!({}),
        json!({"displayname": "Other"}),
        json!({"enabled": false}),
    ] {
        let answer = admin.call("PUT", ANN, Some(body)).await;
        assert_eq!((answer.status, answer.body), (StatusCode::OK, ann.clone()));
    }
    let answer = admin.call("PUT", ANN, Some(json!({"enabled": true}))).await;
    assert_eq!(answer.error(), (409, "account_exists"));
    assert_eq!(admin.ok("GET", ANN, None).await, ann);
}

#[tokio::test]
async fn test_names() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let long = "é".repeat(127);
    for (id, encoded) in [
        ("ann@example.com", "ann@example.com"),
        ("a b", "a%20b"),
        ("ä?#%", "%C3%A4%3F%23%25"),
        (&long, &"%C3%A9".repeat(127)),
        ("..a", "..a"),
    ] {
        let account = format!("/v1/accounts/{encoded}");
        let answer = admin
            .call("PUT", &account, Some(json!({"displayname": id})))
            .await;
        assert_eq!(answer.status, StatusCode::CREATED, "{id}");
        assert_eq!(
            answer.body,
            json!({"id": id, "displayname": id, "enabled": true})
        );
        assert_eq!(admin.ok("GET", &account, None).await, answer.body);
        let collection = format!("{account}/collections/addressbook/{encoded}");
        assert_eq!(
            admin.ok("PUT", &collection, Some(json!({}))).await["id"],
            id
        );
        admin.ok("GET", &format!("{collection}/shares"), None).await;
    }

    let too_long = "a".repeat(256);
    let invalid = |answer: super::Answer, what: &str| {
        assert_eq!(answer.error(), (400, "invalid_request"), "{what}");
    };
    for id in [
        "%20",
        "%20a",
        "a%20",
        "a%0Ab",
        "a%00",
        "a%2Fb",
        "%2E",
        "..",
        "a%C2%85",
        "%EF%BF%BF",
        &too_long,
    ] {
        invalid(
            admin
                .call("PUT", &format!("/v1/accounts/{id}"), Some(json!({})))
                .await,
            id,
        );
        for (kind, body) in [
            ("calendar", json!({"components": ["VEVENT"]})),
            ("addressbook", json!({})),
        ] {
            let uri = format!("{OWNER}/collections/{kind}/{id}");
            invalid(admin.call("PUT", &uri, Some(body)).await, id);
        }
    }
    for id in ["a:b", "a$b"] {
        invalid(
            admin
                .call("PUT", &format!("/v1/accounts/{id}"), Some(json!({})))
                .await,
            id,
        );
    }
    for name in ["", " ", "a\nb", "\u{0}", "\u{fffe}", &too_long] {
        let body = || Some(json!({"displayname": name}));
        invalid(admin.call("PUT", "/v1/accounts/new", body()).await, name);
        invalid(admin.call("PATCH", OWNER, body()).await, name);
        invalid(
            admin
                .call(
                    "PUT",
                    &format!("{OWNER}/collections/addressbook/new"),
                    body(),
                )
                .await,
            name,
        );
        invalid(
            admin
                .call(
                    "PATCH",
                    &format!("{OWNER}/collections/addressbook/new"),
                    body(),
                )
                .await,
            name,
        );
        invalid(
            admin
                .call(
                    "POST",
                    &format!("{OWNER}/app-tokens"),
                    Some(json!({"name": name})),
                )
                .await,
            name,
        );
    }
    for (kind, body) in [
        ("calendar", json!({})),
        ("calendar", json!({"components": []})),
        ("calendar", json!({"components": ["VALARM"]})),
        ("addressbook", json!({"components": ["VEVENT"]})),
        ("contacts", json!({})),
    ] {
        invalid(
            admin
                .call(
                    "PUT",
                    &format!("{OWNER}/collections/{kind}/new"),
                    Some(body),
                )
                .await,
            kind,
        );
    }
    let uri = format!("{OWNER}/collections/calendar/_birthdays_book");
    invalid(
        admin
            .call("PUT", &uri, Some(json!({"components": ["VEVENT"]})))
            .await,
        "birthdays",
    );
    for query in [
        "delete_collections=yes",
        "delete_collection=true",
        "delete_collections=true&delete_collections=false",
    ] {
        invalid(
            admin
                .call("DELETE", &format!("{OWNER}?{query}"), None)
                .await,
            query,
        );
    }
    assert_eq!(
        admin.ok("GET", &format!("{OWNER}/collections"), None).await,
        json!({"collections": []})
    );
    assert_eq!(
        admin.call("GET", "/v1/accounts/new", None).await.error(),
        (404, "account_not_found")
    );
}

/// An account from elsewhere may have an id that would be refused here
#[tokio::test]
async fn test_odd_accounts_can_be_managed() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    sqlx::query("INSERT INTO principals (id, principal_type) VALUES ('odd/id ', 'INDIVIDUAL')")
        .execute(&context.db)
        .await
        .unwrap();
    let odd = "/v1/accounts/odd%2Fid%20";
    assert_eq!(
        admin.call("PUT", odd, Some(json!({}))).await.status,
        StatusCode::OK
    );
    admin
        .ok("PATCH", odd, Some(json!({"enabled": false})))
        .await;
    assert_eq!(admin.ok("GET", odd, None).await["enabled"], false);
    admin.ok("DELETE", odd, None).await;
}

#[tokio::test]
async fn test_app_tokens() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let public = get_app(context.clone());
    admin.ok("PUT", ANN, Some(json!({}))).await;
    let tokens = &format!("{ANN}/app-tokens");
    let answer = admin
        .call("POST", tokens, Some(json!({"name": "Phone"})))
        .await;
    assert_eq!(answer.status, StatusCode::CREATED);
    assert_eq!(answer.headers["cache-control"], "no-store");
    let (id, secret) = (
        answer.body["id"].as_str().unwrap(),
        answer.body["secret"].as_str().unwrap(),
    );
    let works = async |user: &str| {
        let uri = format!("/caldav/principal/{user}");
        send(&public, "PROPFIND", &uri, Some((user, secret)), &[], "")
            .await
            .0
    };
    assert_eq!(works("ann").await, StatusCode::MULTI_STATUS);
    assert_eq!(works("user").await, StatusCode::UNAUTHORIZED);

    let list = admin.ok("GET", tokens, None).await;
    assert_eq!(list["app_tokens"][0]["id"], id);
    assert_eq!(list["app_tokens"][0]["name"], "Phone");
    assert!(list["app_tokens"][0]["created_at"].is_string());
    assert!(!list.to_string().contains(secret));

    // Only by the account it belongs to
    let answer = admin
        .call("DELETE", &format!("{OWNER}/app-tokens/{id}"), None)
        .await;
    assert_eq!(answer.error(), (404, "app_token_not_found"));
    assert_eq!(works("ann").await, StatusCode::MULTI_STATUS);
    admin.ok("DELETE", &format!("{tokens}/{id}"), None).await;
    assert_eq!(works("ann").await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        admin.ok("GET", tokens, None).await,
        json!({"app_tokens": []})
    );
}

#[tokio::test]
async fn test_collections() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let public = get_app(context.clone());
    seed_user(&public).await;
    admin.ok("PUT", ANN, Some(json!({}))).await;
    let uri = |kind: &str, id: &str| format!("{OWNER}/collections/{kind}/{id}");

    // Calendar and addressbook with the same id, a task list
    let tasks = Some(json!({"components": ["VTODO", "VTODO"], "displayname": "Tasks"}));
    admin
        .ok("PUT", &uri("calendar", "book"), tasks.clone())
        .await;
    assert_eq!(
        admin
            .call("PUT", &uri("calendar", "book"), tasks)
            .await
            .status,
        StatusCode::OK
    );
    admin
        .ok(
            "PATCH",
            &uri("addressbook", "book"),
            Some(json!({"displayname": "New"})),
        )
        .await;
    // The order of the components does not matter
    let body = Some(json!({"components": ["VTODO", "VEVENT"]}));
    admin.ok("PUT", &uri("calendar", "mixed"), body).await;
    let body = Some(json!({"components": ["VEVENT", "VTODO"]}));
    admin.ok("PUT", &uri("calendar", "mixed"), body).await;

    let list = admin.ok("GET", &format!("{OWNER}/collections"), None).await;
    let list = list["collections"].as_array().unwrap();
    let find = |kind: &str, id: &str| {
        list.iter()
            .find(|c| c["kind"] == kind && c["id"] == id)
            .unwrap()
    };
    assert_eq!(list.len(), 4, "{list:?}");
    assert_eq!(
        *find("calendar", "book"),
        json!({"kind": "calendar", "id": "book", "displayname": "Tasks", "components": ["VTODO"], "shareable": true})
    );
    assert_eq!(
        *find("addressbook", "book"),
        json!({"kind": "addressbook", "id": "book", "displayname": "New", "components": [], "shareable": true})
    );

    // Renaming leaves everything else, also the content
    let before = context
        .cal_store
        .get_calendar("user", "cal", false)
        .await
        .unwrap();
    admin
        .ok(
            "PATCH",
            &uri("calendar", "cal"),
            Some(json!({"displayname": "New"})),
        )
        .await;
    let mut after = context
        .cal_store
        .get_calendar("user", "cal", false)
        .await
        .unwrap();
    assert_eq!(after.meta.displayname.as_deref(), Some("New"));
    after.meta.displayname.clone_from(&before.meta.displayname);
    after.synctoken = before.synctoken;
    assert_eq!(format!("{after:?}"), format!("{before:?}"));
    assert_eq!(
        context
            .cal_store
            .get_objects("user", "cal")
            .await
            .unwrap()
            .len(),
        1
    );

    // In the trash bin: the id is taken, everything else does not find it
    context
        .cal_store
        .delete_calendar("user", "cal", true)
        .await
        .unwrap();
    context
        .addr_store
        .delete_addressbook("user", "book", true)
        .await
        .unwrap();
    for (kind, id, body) in [
        (
            "calendar",
            "cal",
            json!({"components": ["VEVENT", "VTODO", "VJOURNAL"]}),
        ),
        ("addressbook", "book", json!({})),
    ] {
        let answer = admin.call("PUT", &uri(kind, id), Some(body)).await;
        assert_eq!(answer.error(), (409, "collection_exists"));
        let answer = admin
            .call("PATCH", &uri(kind, id), Some(json!({"displayname": "New"})))
            .await;
        assert_eq!(answer.error(), (404, "collection_not_found"));
        let answer = admin
            .call("GET", &format!("{}/shares", uri(kind, id)), None)
            .await;
        assert_eq!(answer.error(), (404, "collection_not_found"));
    }
    let list = admin.ok("GET", &format!("{OWNER}/collections"), None).await;
    assert_eq!(list["collections"].as_array().unwrap().len(), 2, "{list}");

    // Taken by a collection that is shared with the account
    let share = format!("{}/shares/ann", uri("calendar", "mixed"));
    let name = admin
        .ok("PUT", &share, Some(json!({"access": "read"})))
        .await;
    let name = name["collection"].as_str().unwrap();
    let answer = admin
        .call(
            "PUT",
            &format!("{ANN}/collections/calendar/{name}"),
            Some(json!({"components": ["VEVENT"]})),
        )
        .await;
    assert_eq!(answer.error(), (409, "collection_exists"));
    assert_eq!(
        admin.ok("GET", &format!("{ANN}/collections"), None).await,
        json!({"collections": []})
    );
}

/// Without the choice nothing at all is deleted, with it everything
#[tokio::test]
async fn test_update_account() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    admin.ok("PUT", ANN, Some(json!({}))).await;
    // Each of the two leaves the other one as it is, also for a disabled account
    for (body, displayname, enabled) in [
        (json!({"displayname": "Ann"}), "Ann", true),
        (json!({"enabled": false}), "Ann", false),
        (json!({"displayname": "Ann Ö. 🌱"}), "Ann Ö. 🌱", false),
        (json!({"enabled": true}), "Ann Ö. 🌱", true),
        (
            json!({"displayname": "Anna", "enabled": false}),
            "Anna",
            false,
        ),
    ] {
        let ann = json!({"id": "ann", "displayname": displayname, "enabled": enabled});
        assert_eq!(admin.ok("PATCH", ANN, Some(body)).await, ann);
        assert_eq!(admin.ok("GET", ANN, None).await, ann);
    }
    for body in [
        json!({}),
        json!({"displayname": null}),
        json!({"displayname": null, "enabled": true}),
        json!({"displayname": "Other", "enabled": null}),
        json!({"displayname": "", "enabled": true}),
        json!({"displayname": "Other", "password": "x"}),
    ] {
        let answer = admin.call("PATCH", ANN, Some(body.clone())).await;
        assert_eq!(answer.error(), (400, "invalid_request"), "{body}");
    }
    assert_eq!(
        admin.ok("GET", ANN, None).await,
        json!({"id": "ann", "displayname": "Anna", "enabled": false})
    );
    let name = Some(json!({"displayname": "Nobody"}));
    let answer = admin.call("PATCH", "/v1/accounts/nobody", name).await;
    assert_eq!(answer.error(), (404, "account_not_found"));
}

/// A new name must not enable an account that is disabled at the same moment, nor must the name
/// get lost
#[tokio::test(flavor = "multi_thread")]
async fn test_rename_while_disabled() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    admin.ok("PUT", ANN, Some(json!({}))).await;
    for n in 0..200 {
        let (displayname, enabled) = (format!("Ann {n}"), n % 2 == 1);
        let rename = admin.ok("PATCH", ANN, Some(json!({"displayname": displayname})));
        let disable = admin.ok("PATCH", ANN, Some(json!({"enabled": enabled})));
        tokio::join!(rename, disable);
        assert_eq!(
            admin.ok("GET", ANN, None).await,
            json!({"id": "ann", "displayname": displayname, "enabled": enabled})
        );
    }
}

/// The app of the owner may change something else at the same moment
#[tokio::test(flavor = "multi_thread")]
async fn test_rename_changes_nothing_else() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    for (kind, body, set, get) in [
        (
            "calendar",
            json!({"components": ["VEVENT"]}),
            "UPDATE calendars SET color = ?",
            "SELECT color FROM calendars",
        ),
        (
            "addressbook",
            json!({}),
            "UPDATE addressbooks SET description = ?",
            "SELECT description FROM addressbooks",
        ),
    ] {
        let uri = format!("{OWNER}/collections/{kind}/new");
        admin.ok("PUT", &uri, Some(body)).await;
        let change = async {
            for n in 0..50 {
                sqlx::query(set)
                    .bind(n.to_string())
                    .execute(&context.db)
                    .await
                    .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                let left: String = sqlx::query_scalar(get)
                    .fetch_one(&context.db)
                    .await
                    .unwrap();
                assert_eq!(left, n.to_string(), "{kind}");
            }
        };
        let rename = async {
            loop {
                let name = Some(json!({"displayname": "Name"}));
                admin.ok("PATCH", &uri, name).await;
            }
        };
        tokio::select! {
            () = change => {}
            () = rename => {}
        }
    }
}

#[tokio::test]
async fn test_delete() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let public = get_app(context.clone());
    seed_user(&public).await;
    admin.ok("PUT", ANN, Some(json!({}))).await;
    for collection in ["calendar/cal", "addressbook/book"] {
        let uri = format!("{OWNER}/collections/{collection}/shares/ann");
        admin
            .ok("PUT", &uri, Some(json!({"access": "write"})))
            .await;
    }
    let state = async || {
        let mut state = vec![];
        for uri in [
            "",
            "/app-tokens",
            "/collections",
            "/collections/calendar/cal/shares",
            "/collections/addressbook/book/shares",
        ] {
            state.push(admin.ok("GET", &format!("{OWNER}{uri}"), None).await);
        }
        state
    };
    let before = state().await;
    for query in ["", "?", "?delete_collections=false"] {
        let answer = admin.call("DELETE", &format!("{OWNER}{query}"), None).await;
        assert_eq!(answer.error(), (409, "account_owns_collections"));
    }
    // Only in the trash bin is owned too
    context
        .addr_store
        .delete_addressbook("user", "book", true)
        .await
        .unwrap();
    context
        .cal_store
        .delete_calendar("user", "cal", true)
        .await
        .unwrap();
    let answer = admin.call("DELETE", OWNER, None).await;
    assert_eq!(answer.error(), (409, "account_owns_collections"));
    context
        .addr_store
        .restore_addressbook("user", "book")
        .await
        .unwrap();
    context
        .cal_store
        .restore_calendar("user", "cal")
        .await
        .unwrap();
    assert_eq!(state().await, before);

    admin
        .ok("DELETE", &format!("{OWNER}?delete_collections=true"), None)
        .await;
    assert_eq!(
        admin.call("DELETE", OWNER, None).await.error(),
        (404, "account_not_found")
    );
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM calendar_shares) + (SELECT COUNT(*) FROM addressbook_shares)
         + (SELECT COUNT(*) FROM calendarobjects) + (SELECT COUNT(*) FROM addressobjects)",
    )
    .fetch_one(&context.db)
    .await
    .unwrap();
    assert_eq!(left, 0);
    // The same id again starts empty
    admin.ok("PUT", OWNER, Some(json!({}))).await;
    assert_eq!(
        admin.ok("GET", &format!("{OWNER}/collections"), None).await,
        json!({"collections": []})
    );
    assert_eq!(
        admin.ok("GET", &format!("{OWNER}/app-tokens"), None).await,
        json!({"app_tokens": []})
    );
    let status = send(
        &public,
        "PROPFIND",
        "/caldav/principal/user",
        Some(USER),
        &[],
        "",
    )
    .await
    .0;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn test_shares() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    seed_user(&get_app(context.clone())).await;
    admin.ok("PUT", ANN, Some(json!({}))).await;
    sqlx::query(
        "INSERT INTO principal_emails (email, principal) VALUES ('ann@example.com', 'ann')",
    )
    .execute(&context.db)
    .await
    .unwrap();
    // Not the same as `ann`
    sqlx::query("INSERT INTO principals (id, principal_type) VALUES (' ann', 'INDIVIDUAL')")
        .execute(&context.db)
        .await
        .unwrap();
    for collection in ["calendar/cal", "addressbook/book"] {
        let shares = &format!("{OWNER}/collections/{collection}/shares");
        let ann = &format!("{shares}/ann");
        let access = |access: &str| Some(json!({"access": access}));
        let answer = admin.call("PATCH", ann, access("write")).await;
        assert_eq!(answer.error(), (404, "share_not_found"));
        // Only the id, nothing that resolves to it
        for sharee in ["ann@example.com", "ann%20", "Ann"] {
            let answer = admin
                .call("PUT", &format!("{shares}/{sharee}"), access("read"))
                .await;
            assert_eq!(answer.error(), (404, "sharee_not_found"), "{sharee}");
        }
        assert_eq!(admin.ok("GET", shares, None).await, json!({"shares": []}));
        let other = &format!("{shares}/%20ann");
        assert_eq!(
            admin.ok("PUT", other, access("read")).await["sharee"],
            " ann"
        );
        admin.ok("DELETE", other, None).await;

        let first = admin.ok("PUT", ann, access("read")).await;
        assert_eq!(
            (&first["sharee"], &first["access"]),
            (&json!("ann"), &json!("read"))
        );
        assert_eq!(admin.ok("PUT", ann, access("read")).await, first);
        for (method, level) in [("PUT", "write"), ("PATCH", "read"), ("PATCH", "write")] {
            let mut expected = first.clone();
            expected["access"] = json!(level);
            assert_eq!(admin.ok(method, ann, access(level)).await, expected);
            assert_eq!(
                admin.ok("GET", shares, None).await,
                json!({"shares": [expected]})
            );
        }
        for level in ["", "owner", "Read", "none"] {
            let answer = admin.call("PUT", ann, access(level)).await;
            assert_eq!(answer.error(), (400, "invalid_request"));
        }
        admin.ok("DELETE", ann, None).await;
        assert_eq!(admin.ok("GET", shares, None).await, json!({"shares": []}));
    }
}

/// Also not in errors
#[tokio::test]
async fn test_no_content() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    let public = get_app(context.clone());
    seed_user(&public).await;
    let uri = "/caldav/principal/user/cal/canary.ics";
    let body = event("canary", "CANARY");
    assert!(
        send(&public, "PUT", uri, Some(USER), &[], &body)
            .await
            .0
            .is_success()
    );
    admin.ok("PUT", ANN, Some(json!({}))).await;
    let mut answers: Vec<Value> = vec![];
    let cal = format!("{OWNER}/collections/calendar/cal");
    for uri in [
        OWNER,
        &format!("{OWNER}/collections"),
        &cal,
        &format!("{cal}/shares"),
        &format!("{cal}/canary.ics"),
    ] {
        for method in ["GET", "PUT", "POST"] {
            answers.push(
                admin
                    .call(method, uri, (method != "GET").then(|| json!({})))
                    .await
                    .body,
            );
        }
    }
    answers.push(
        admin
            .ok("PATCH", &cal, Some(json!({"displayname": "New"})))
            .await,
    );
    answers.push(
        admin
            .ok(
                "PUT",
                &format!("{cal}/shares/ann"),
                Some(json!({"access": "read"})),
            )
            .await,
    );
    assert!(
        answers
            .iter()
            .all(|answer| !answer.to_string().to_lowercase().contains("canary"))
    );
}

/// Whatever happens at the same moment, nobody else gets the share. With both accounts the store
/// would call the name ambiguous, without `x@example.com` it would mean `eve`
#[tokio::test(flavor = "multi_thread")]
async fn test_share_while_the_sharee_is_deleted() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    seed_user(&get_app(context.clone())).await;
    admin.ok("PUT", "/v1/accounts/eve", Some(json!({}))).await;
    sqlx::query("INSERT INTO principal_emails (email, principal) VALUES ('x@example.com', 'eve')")
        .execute(&context.db)
        .await
        .unwrap();
    let sharee = "/v1/accounts/x@example.com";
    for collection in ["calendar/cal", "addressbook/book"] {
        let shares = format!("{OWNER}/collections/{collection}/shares");
        let share = format!("{shares}/x@example.com");
        for _ in 0..20 {
            admin.ok("PUT", sharee, Some(json!({}))).await;
            let put = || admin.call("PUT", &share, Some(json!({"access": "write"})));
            let (deleted, first, second, third) =
                tokio::join!(admin.call("DELETE", sharee, None), put(), put(), put());
            assert_eq!(deleted.status, StatusCode::NO_CONTENT);
            for answer in [first, second, third] {
                if answer.status == StatusCode::OK {
                    assert_eq!(answer.body["sharee"], "x@example.com");
                } else {
                    assert_eq!(answer.error(), (404, "sharee_not_found"));
                }
            }
            assert_eq!(admin.ok("GET", &shares, None).await, json!({"shares": []}));
        }
    }
}

/// Using an account while it is deleted and created again is never an error of the server
#[tokio::test(flavor = "multi_thread")]
async fn test_use_while_deleted_and_created_again() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    admin.ok("PUT", "/v1/accounts/ben", Some(json!({}))).await;
    let delete_and_create = async {
        for _ in 0..150 {
            admin
                .call("DELETE", &format!("{ANN}?delete_collections=true"), None)
                .await;
            admin.ok("PUT", ANN, Some(json!({}))).await;
        }
    };
    let repeat = async |method: &str, path: &str, body: Value, expected: &[&str]| {
        loop {
            let uri = format!("{ANN}/{path}");
            let answer = admin.call(method, &uri, Some(body.clone())).await;
            if !answer.status.is_success() {
                let (_, code) = answer.error();
                assert!(expected.contains(&code), "{method} {path}: {code}");
            }
        }
    };
    let calendar = json!({"components": ["VEVENT"]});
    let gone = ["account_not_found"];
    let nothing = ["account_not_found", "collection_not_found"];
    let shares = "collections/calendar/cal/shares/ben";
    tokio::select! {
        () = delete_and_create => {}
        () = repeat("POST", "app-tokens", json!({"name": "Phone"}), &gone) => {}
        () = repeat("PUT", "collections/calendar/cal", calendar.clone(), &gone) => {}
        () = repeat("PUT", "collections/calendar/cal", calendar, &gone) => {}
        () = repeat("PUT", "collections/addressbook/book", json!({}), &gone) => {}
        () = repeat("PUT", shares, json!({"access": "read"}), &nothing) => {}
    }
}

/// The answer to a change is about this change, not about one that came right after it
#[tokio::test(flavor = "multi_thread")]
async fn test_answers_of_simultaneous_changes() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    seed_user(&get_app(context.clone())).await;
    admin.ok("PUT", ANN, Some(json!({}))).await;
    let share = format!("{OWNER}/collections/calendar/cal/shares/ann");
    admin
        .ok("PUT", &share, Some(json!({"access": "read"})))
        .await;
    for (uri, property, values) in [
        (ANN, "enabled", [json!(true), json!(false)]),
        (ANN, "displayname", [json!("Ann"), json!("Anna")]),
        (&share, "access", [json!("read"), json!("write")]),
    ] {
        let patch = async |value: &Value| {
            for _ in 0..50 {
                let answer = admin.ok("PATCH", uri, Some(json!({property: value}))).await;
                assert_eq!(answer[property], *value);
            }
        };
        let [first, second] = &values;
        tokio::join!(patch(first), patch(second), patch(first), patch(second));
    }
}

/// The id an account had before it was moved is neither free nor another name for it
#[tokio::test]
async fn test_moved_account() {
    let context = test_store_context().await;
    let admin = Admin::new(&context);
    admin.ok("PUT", "/v1/accounts/anna", Some(json!({}))).await;
    let moves = [PrincipalMove {
        from: "anna".to_owned(),
        to: "1".to_owned(),
    }];
    move_principals(&context.db, &moves, false).await.unwrap();
    let answer = admin
        .call("PUT", "/v1/accounts/anna", Some(json!({})))
        .await;
    assert_eq!(answer.error(), (409, "account_exists"));
    let answer = admin.call("GET", "/v1/accounts/anna", None).await;
    assert_eq!(answer.error(), (404, "account_not_found"));
    admin.ok("PUT", "/v1/accounts/1", Some(json!({}))).await;
}
