//! Principals that were moved to another id: devices that were set up before notice nothing, and
//! the old id leads nobody else to them.
use super::{
    access::{
        CALENDAR_QUERY, MKCALENDAR, MKCOL_ADDRESSBOOK, PROPPATCH_DISPLAYNAME, PUSH_REGISTER,
        add_principal, event, sync_collection, vcard,
    },
    get_app,
};
use axum::{Router, body::Body, extract::Request};
use headers::{Authorization, HeaderMapExt};
use http::{HeaderMap, StatusCode};
use rstest::rstest;
use rustical_store::{
    Access, ShareStore,
    auth::{AuthenticationProvider, PrincipalType},
};
use rustical_store_sqlite::{
    PrincipalMove, move_principals,
    tests::{TestStoreContext, test_store_context},
};
use tower::ServiceExt;

const ID: &str = "298374928374";
type Auth<'a> = (&'a str, &'a str);
const ANNA: Auth = ("anna.b@example.org", "annapass");
const ANNA_NEW: Auth = (ID, "annapass");
const BEN: Auth = ("ben", "benpass");
/// `ANNA` in addresses
const HOME: &str = "anna.b%40example.org";

const PROPFIND: &str = r#"<propfind xmlns="DAV:"><allprop/></propfind>"#;
/// What clients ask for to find their way
const DISCOVERY: &str = r#"<propfind xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"
    xmlns:A="urn:ietf:params:xml:ns:carddav" xmlns:S="http://calendarserver.org/ns/"
    xmlns:P="https://bitfire.at/webdav-push"><prop>
    <current-user-principal/><principal-URL/><owner/><displayname/><resourcetype/>
    <current-user-privilege-set/><group-member-set/><group-membership/><alternate-URI-set/>
    <sync-token/><getetag/><S:getctag/><P:topic/>
    <C:calendar-home-set/><C:calendar-user-address-set/><A:addressbook-home-set/>
    <A:principal-address/></prop></propfind>"#;

#[derive(Debug, PartialEq)]
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

async fn call(app: &Router, method: &str, uri: &str, auth: Auth<'_>, body: &str) -> Answer {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Host", "dav.example.org")
        .header("Depth", "1")
        // The web page refuses forms of other sites
        .header("Sec-Fetch-Site", "same-origin")
        .body(Body::from(body.to_owned()))
        .unwrap();
    request
        .headers_mut()
        .typed_insert(Authorization::basic(auth.0, auth.1));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Answer {
        status,
        headers,
        body: String::from_utf8(body.to_vec()).unwrap(),
    }
}

async fn ok(app: &Router, method: &str, uri: &str, auth: Auth<'_>, body: &str) -> Answer {
    let answer = call(app, method, uri, auth, body).await;
    assert!(answer.status.is_success(), "{method} {uri}: {answer:?}");
    answer
}

async fn move_anna(context: &TestStoreContext) {
    let moves = [PrincipalMove {
        from: ANNA.0.to_owned(),
        to: ID.to_owned(),
    }];
    move_principals(&context.db, &moves, false).await.unwrap();
}

/// Anna has a calendar with a private event, an address book with a birthday, and shares both with
/// Ben. Ben shares a calendar with her. Both are in a group with a calendar
async fn setup() -> (TestStoreContext, Router) {
    let context = test_store_context().await;
    for (id, token) in [ANNA, BEN] {
        add_principal(&context, id, PrincipalType::Individual, Some(token)).await;
    }
    add_principal(&context, "group.team", PrincipalType::Group, None).await;
    for (id, _) in [ANNA, BEN] {
        context
            .principal_store
            .add_membership(id, "group.team")
            .await
            .unwrap();
    }
    let app = get_app(context.clone());
    let anna = |path: &str| format!("/caldav/principal/{HOME}/{path}");
    let private = event("private", "Doctor").replace("SUMMARY", "CLASS:PRIVATE\r\nSUMMARY");
    let card =
        vcard("card", "Carl").replace("END:VCARD", "N:Carl;;;;\r\nBDAY:19900101\r\nEND:VCARD");
    for (method, uri, auth, body) in [
        ("MKCALENDAR", anna("cal"), ANNA, MKCALENDAR),
        ("PUT", anna("cal/lunch.ics"), ANNA, &event("lunch", "Lunch")),
        ("PUT", anna("cal/private.ics"), ANNA, &private),
        ("PUT", anna("cal/gone.ics"), ANNA, &event("gone", "Gone")),
        ("DELETE", anna("cal/gone.ics"), ANNA, ""),
        (
            "MKCALENDAR",
            "/caldav/principal/ben/ben cal".replace(' ', "%20"),
            BEN,
            MKCALENDAR,
        ),
        (
            "MKCALENDAR",
            "/caldav/principal/group.team/team".to_owned(),
            ANNA,
            MKCALENDAR,
        ),
        (
            "MKCOL",
            format!("/carddav/principal/{HOME}/book"),
            ANNA,
            MKCOL_ADDRESSBOOK,
        ),
        (
            "PUT",
            format!("/carddav/principal/{HOME}/book/card.vcf"),
            ANNA,
            &card,
        ),
    ] {
        ok(&app, method, &uri, auth, body).await;
    }
    let shares = &context.share_store;
    shares
        .share_calendar(ANNA.0, "cal", "ben", Access::Write, Some(ANNA.0))
        .await
        .unwrap();
    shares
        .share_calendar("ben", "ben cal", ANNA.0, Access::Write, None)
        .await
        .unwrap();
    shares
        .share_addressbook(ANNA.0, "book", "ben", Access::Write, None)
        .await
        .unwrap();
    // One created by the sharee in the other's calendar, in both directions
    for (uri, auth) in [
        (anna("ben%20cal_shared_by_ben/a.ics"), ANNA),
        (
            format!("/caldav/principal/ben/cal_shared_by_{HOME}/b.ics"),
            BEN,
        ),
    ] {
        ok(&app, "PUT", &uri, auth, &event("shared", "Shared")).await;
    }
    (context, app)
}

fn multiget(kind: &str, data: &str, hrefs: &[String]) -> String {
    let namespace = if kind == "calendar" {
        "caldav"
    } else {
        "carddav"
    };
    let hrefs: String = hrefs.iter().map(|h| format!("<href>{h}</href>")).collect();
    format!(
        r#"<C:{kind}-multiget xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:{namespace}">
        <prop><getetag/><C:{data}/></prop>{hrefs}</C:{kind}-multiget>"#
    )
}

/// What clients ask all day, as somebody whose home has this name in addresses
fn reads(home: &str) -> Vec<(&'static str, String, String)> {
    let mut requests = vec![];
    for (root, collections) in [
        (
            "/caldav",
            &["cal", "ben%20cal_shared_by_ben", "_birthdays_book"][..],
        ),
        ("/caldav-compat", &["cal"]),
        ("/carddav", &["book"]),
    ] {
        let home = format!("{root}/principal/{home}");
        let mut uris = vec![root.to_owned(), home.clone()];
        uris.extend(collections.iter().map(|name| format!("{home}/{name}")));
        for uri in &uris {
            for body in [PROPFIND, DISCOVERY] {
                requests.push(("PROPFIND", uri.clone(), body.to_owned()));
            }
        }
        for uri in &uris[2..] {
            for token in ["", "github.com/lennart-k/rustical/ns/1"] {
                requests.push(("REPORT", uri.clone(), sync_collection(token)));
            }
            requests.push(("GET", uri.clone(), String::new()));
            if root != "/carddav" {
                requests.push(("REPORT", uri.clone(), CALENDAR_QUERY.to_owned()));
            }
        }
    }
    let cal = format!("/caldav/principal/{home}/cal");
    let book = format!("/carddav/principal/{home}/book");
    let hrefs = [format!("{cal}/lunch.ics"), format!("{cal}/missing.ics")];
    let body = multiget("calendar", "calendar-data", &hrefs);
    requests.push(("REPORT", cal.clone(), body));
    let body = multiget("addressbook", "address-data", &[format!("{book}/card.vcf")]);
    requests.push(("REPORT", book.clone(), body));
    requests.push(("GET", format!("{cal}/private.ics"), String::new()));
    requests.push(("GET", format!("{book}/card.vcf"), String::new()));
    requests
}

async fn send_all(
    app: &Router,
    requests: &[(&'static str, String, String)],
    auth: Auth<'_>,
) -> Vec<(String, Answer)> {
    let mut answers = vec![];
    for (method, uri, body) in requests {
        let mut answer = call(app, method, uri, auth, body).await;
        // Only the name of the file when a person downloads the whole calendar
        answer.headers.remove("Content-Disposition");
        if uri.contains("_birthdays_") {
            // These are made for every request, and contain its time
            answer.headers.remove("ETag");
            let lines = answer.body.lines();
            answer.body = lines
                .filter(|line| !line.contains("DTSTAMP") && !line.contains("<getetag>"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        answers.push((format!("{method} {uri} {body}"), answer));
    }
    answers
}

/// A device that was set up before gets the same answers, byte for byte: addresses, `ETag`s, sync
/// tokens. Otherwise it could take its calendars for new ones and delete the old
#[rstest]
#[tokio::test]
async fn test_devices_get_the_same_answers() {
    let (context, app) = setup().await;
    let requests = reads(HOME);
    let before = send_all(&app, &requests, ANNA).await;
    for (request, answer) in &before {
        assert!(answer.status.is_success(), "{request}: {answer:?}");
        // One that is not found is part of it
        let missing = answer.body.matches("404 Not Found").count();
        assert!(!answer.body.is_empty() && missing < 50, "{request}");
    }
    let ben_requests = [
        "/caldav/principal/ben".to_owned(),
        format!("/caldav/principal/ben/cal_shared_by_{HOME}"),
        format!("/carddav/principal/ben/book_shared_by_{HOME}"),
    ]
    .map(|uri| ("PROPFIND", uri, DISCOVERY.to_owned()));
    let ben_before = send_all(&app, &ben_requests, BEN).await;

    move_anna(&context).await;
    for (before, after) in before.iter().zip(send_all(&app, &requests, ANNA).await) {
        similar_asserts::assert_eq!(*before, after);
    }

    // With the new id the same, with the new id in the addresses
    let new_requests = reads(ID);
    let new = send_all(&app, &new_requests, ANNA_NEW).await;
    for ((_, before), (request, after)) in before.iter().zip(&new) {
        assert_eq!(before.status, after.status, "{request}");
        for part in ["calendar-home-set", "addressbook-home-set", "principal-URL"] {
            let count = |answer: &Answer| answer.body.matches(part).count();
            assert_eq!(count(before), count(after), "{request}");
        }
        assert!(
            !after.body.contains(&format!("/principal/{HOME}")),
            "{request}: {}",
            after.body
        );
    }

    // Others find what is shared with them where it was. Its owner has the new id
    for ((request, before), (_, after)) in ben_before
        .iter()
        .zip(send_all(&app, &ben_requests, BEN).await)
    {
        let expected = before
            .body
            .replace(&format!("/principal/{HOME}/"), &format!("/principal/{ID}/"));
        similar_asserts::assert_eq!(expected, after.body, "{}", request);
    }
}

/// The address decides about the names in the answer, the login does if there is none in it
#[rstest]
#[case(ANNA, HOME, HOME)]
#[case(ANNA_NEW, HOME, HOME)]
#[case(ANNA, ID, ID)]
#[case(ANNA_NEW, ID, ID)]
#[tokio::test]
async fn test_names_are_never_mixed(
    #[case] auth: Auth<'static>,
    #[case] home: &str,
    #[case] expected: &str,
) {
    let (context, app) = setup().await;
    move_anna(&context).await;
    let other = if expected == ID { HOME } else { ID };
    for (method, uri, body) in reads(home) {
        // Without a name in it: `/caldav`
        if uri.contains(home) {
            let answer = ok(&app, method, &uri, auth, &body).await;
            assert!(
                !answer.body.contains(&format!("/principal/{other}")),
                "{uri}"
            );
        }
    }
    let in_root = if auth == ANNA { HOME } else { ID };
    let answer = ok(&app, "PROPFIND", "/caldav", auth, DISCOVERY).await;
    let principal = format!("<href>/caldav/principal/{in_root}/</href>");
    assert!(answer.body.contains(&principal), "{}", answer.body);
}

/// Writing with the old id is the same as with the new one
#[rstest]
#[tokio::test]
async fn test_devices_go_on_writing() {
    let (context, app) = setup().await;
    let old = format!("/caldav/principal/{HOME}");
    let new = format!("/caldav/principal/{ID}");
    let old_book = format!("/carddav/principal/{HOME}/book");
    let lunch = ok(&app, "GET", &format!("{old}/cal/lunch.ics"), ANNA, "").await;
    let etag = lunch.headers["ETag"].to_str().unwrap().to_owned();
    move_anna(&context).await;

    for (method, uri, body) in [
        ("PUT", format!("{old}/cal/new.ics"), event("new", "New")),
        ("PUT", format!("{old_book}/new.vcf"), vcard("new", "New")),
        (
            "PROPPATCH",
            format!("{old}/cal"),
            PROPPATCH_DISPLAYNAME.to_owned(),
        ),
        ("MKCALENDAR", format!("{old}/made"), MKCALENDAR.to_owned()),
        (
            "PUT",
            format!("{old}/ben%20cal_shared_by_ben/new.ics"),
            event("new", "New"),
        ),
        ("DELETE", format!("{old}/cal/private.ics"), String::new()),
    ] {
        ok(&app, method, &uri, ANNA, &body).await;
    }
    let answer = ok(&app, "POST", &format!("{old}/cal"), ANNA, PUSH_REGISTER).await;
    assert_eq!(answer.status, StatusCode::CREATED);

    // A change of what the device had before the move
    let request = Request::builder()
        .method("PUT")
        .uri(format!("{old}/cal/lunch.ics"))
        .header("If-Match", etag)
        .body(Body::from(event("lunch", "Dinner")));
    let mut request = request.unwrap();
    request
        .headers_mut()
        .typed_insert(Authorization::basic(ANNA.0, ANNA.1));
    let status = app.clone().oneshot(request).await.unwrap().status();
    assert!(status.is_success(), "{status}");

    for (uri, summary) in [("cal/new.ics", "New"), ("cal/lunch.ics", "Dinner")] {
        let answer = ok(&app, "GET", &format!("{new}/{uri}"), ANNA_NEW, "").await;
        assert!(answer.body.contains(summary), "{}", answer.body);
    }
    let answer = call(&app, "GET", &format!("{new}/cal/private.ics"), ANNA_NEW, "").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    ok(&app, "PROPFIND", &format!("{new}/made"), ANNA_NEW, PROPFIND).await;
    // What it wrote for others
    let uri = "/caldav/principal/ben/ben%20cal/new.ics";
    ok(&app, "GET", uri, BEN, "").await;
}

/// What one deleted the other adds again after one of them was moved, with the earlier and the new
/// id, under the same name and a new one. Private items stay out of reach
#[rstest]
#[tokio::test]
async fn test_adding_again_what_was_deleted_before_the_move(
    #[values(true, false)] anna_deletes: bool,
    #[values(ANNA, ANNA_NEW)] anna: Auth<'static>,
    #[values("same", "new")] name: &str,
) {
    let (context, app) = setup().await;
    let ben_new: Auth = ("298374928375", "benpass");
    let paths = |anna: &str, ben: &str| {
        [
            [
                format!("/caldav/principal/{anna}/cal"),
                format!("/caldav/principal/{ben}/cal_shared_by_{HOME}"),
            ],
            [
                format!("/caldav/principal/{anna}/ben%20cal_shared_by_ben"),
                format!("/caldav/principal/{ben}/ben%20cal"),
            ],
            [
                format!("/carddav/principal/{anna}/book"),
                format!("/carddav/principal/{ben}/book_shared_by_{HOME}"),
            ],
        ]
    };
    let item = |path: &str, uid: &str| {
        if path.starts_with("/carddav") {
            vcard(uid, "Again")
        } else {
            event(uid, "Again")
        }
    };
    let file = |path: &str, name: &str| {
        let extension = if path.starts_with("/carddav") {
            "vcf"
        } else {
            "ics"
        };
        format!("{path}/{name}.{extension}")
    };
    let private = event("ben-private", "Doctor").replace("SUMMARY", "CLASS:PRIVATE\r\nSUMMARY");
    for [anna_path, ben_path] in paths(HOME, "ben") {
        let body = item(&anna_path, "same");
        ok(&app, "PUT", &file(&anna_path, "same"), ANNA, &body).await;
        let (path, auth) = if anna_deletes {
            (anna_path, ANNA)
        } else {
            (ben_path, BEN)
        };
        ok(&app, "DELETE", &file(&path, "same"), auth, "").await;
    }
    for (path, auth, uid) in [
        (&paths(HOME, "ben")[0][0], ANNA, "private"),
        (&paths(HOME, "ben")[1][1], BEN, "ben-private"),
    ] {
        let uri = format!("{path}/{uid}.ics");
        let body = private.replace("ben-private", uid);
        ok(&app, "PUT", &uri, auth, &body).await;
        ok(&app, "DELETE", &uri, auth, "").await;
    }

    let moves = [(ANNA.0, ID), (BEN.0, ben_new.0)].map(|(from, to)| PrincipalMove {
        from: from.to_owned(),
        to: to.to_owned(),
    });
    move_principals(&context.db, &moves, false).await.unwrap();
    let home = if anna == ANNA { HOME } else { ID };
    let paths = paths(home, ben_new.0);
    for [anna_path, ben_path] in &paths {
        // Who did not delete it adds it again, and both see it
        let ((path, auth), (other, other_auth)) = if anna_deletes {
            ((ben_path, ben_new), (anna_path, anna))
        } else {
            ((anna_path, anna), (ben_path, ben_new))
        };
        let body = item(path, "same");
        ok(&app, "PUT", &file(path, name), auth, &body).await;
        let answer = ok(&app, "GET", &file(other, name), other_auth, "").await;
        assert!(answer.body.contains("Again"), "{}", answer.body);
    }
    for (path, auth, uid) in [
        (&paths[0][1], ben_new, "private"),
        (&paths[1][0], anna, "ben-private"),
    ] {
        for name in [uid, "other"] {
            let uri = format!("{path}/{name}.ics");
            let answer = call(&app, "PUT", &uri, auth, &event(uid, "Mine")).await;
            assert_eq!(answer.status, StatusCode::CONFLICT, "{answer:?}");
        }
    }
}

/// Somebody else who has the old id as a username now has only their own account
#[rstest]
#[tokio::test]
async fn test_the_old_id_leads_nobody_else_there() {
    let (context, app) = setup().await;
    move_anna(&context).await;
    add_principal(
        &context,
        "555",
        PrincipalType::Individual,
        Some("strangerpass"),
    )
    .await;
    let requests = reads(HOME);
    // The username of the stranger is the same, the token is not
    let stranger = (ANNA.0, "strangerpass");
    for (request, answer) in send_all(&app, &requests, stranger).await {
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{request}");
    }
    for auth in [("555", "strangerpass"), BEN] {
        for (request, answer) in send_all(&app, &requests, auth).await {
            if request.contains("/principal/") && !answer.status.is_success() {
                assert_eq!(answer.status, StatusCode::FORBIDDEN, "{request}");
            } else {
                // The root, and for Ben who the owner is
                assert!(!answer.body.contains("Lunch"), "{request}");
                assert!(!answer.body.contains("Doctor"), "{request}");
            }
        }
    }
    let uri = format!("/caldav/principal/{HOME}/cal/lunch.ics");
    for (method, body) in [("PUT", event("lunch", "Mine")), ("DELETE", String::new())] {
        let answer = call(&app, method, &uri, ("555", "strangerpass"), &body).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
    }

    // Somebody whose e-mail address it is does not get what is meant for Anna
    let shares = &context.share_store;
    let share = "/frontend/user/ben/calendar/ben%20cal/shares";
    let form = "sharee=anna.b%40example.org&access=write";
    let list = async || shares.list_calendar_shares("ben", "ben cal").await.unwrap();
    assert_eq!(list().await.len(), 1);
    shares
        .set_principal_email("555", Some(ANNA.0))
        .await
        .unwrap();
    for step in ["preview", "add"] {
        let answer = call(&app, "POST", &format!("{share}/{step}"), BEN, form).await;
        assert!(
            answer.body.contains("belong to different users"),
            "{step}: {answer:?}"
        );
    }
    assert_eq!(list().await.len(), 1);
    // Her own address is not a problem
    shares.set_principal_email(ID, Some(ANNA.0)).await.unwrap();
    let answer = call(&app, "POST", &format!("{share}/preview"), BEN, form).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert!(!answer.body.contains("belong to different users"));

    // Only for devices, not on the web page
    let page = format!("/frontend/user/{ID}");
    ok(&app, "GET", &page, ANNA_NEW, "").await;
    let answer = call(&app, "GET", &page, ANNA, "").await;
    assert!(!answer.status.is_success(), "{answer:?}");

    // Anna's own token, and what stops it
    let home = format!("/caldav/principal/{HOME}");
    ok(&app, "PROPFIND", &home, ANNA, PROPFIND).await;
    let principals = &context.principal_store;
    principals.set_principal_disabled(ID, true).await.unwrap();
    let answer = call(&app, "PROPFIND", &home, ANNA, PROPFIND).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    principals.set_principal_disabled(ID, false).await.unwrap();
    principals
        .remove_principal_and_collections(ID)
        .await
        .unwrap();
    // Free again, for an account that has nothing to do with the old one
    add_principal(&context, ANNA.0, PrincipalType::Individual, None).await;
    let answer = call(&app, "PROPFIND", &home, ANNA, PROPFIND).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

/// `person$group`, with an old id on either side
#[rstest]
#[tokio::test]
async fn test_acting_for_a_group() {
    let (context, app) = setup().await;
    let moves = [(ANNA.0, ID), ("group.team", "77")].map(|(from, to)| PrincipalMove {
        from: from.to_owned(),
        to: to.to_owned(),
    });
    move_principals(&context.db, &moves, false).await.unwrap();
    for (person, group, expected) in [
        (ANNA.0, "group.team", "group.team"),
        (ID, "group.team", "group.team"),
        (ID, "77", "77"),
    ] {
        let user = format!("{person}${group}");
        let auth = (user.as_str(), ANNA.1);
        let answer = ok(&app, "PROPFIND", "/caldav-compat", auth, DISCOVERY).await;
        let principal = format!("<href>/caldav-compat/principal/{expected}/</href>");
        assert!(answer.body.contains(&principal), "{}", answer.body);
        let home = format!("/caldav-compat/principal/{group}/team");
        ok(&app, "PROPFIND", &home, auth, DISCOVERY).await;
    }
    // Ben may use the group, but not Anna's account
    for user in [format!("ben${}", ANNA.0), format!("ben${ID}")] {
        let answer = call(&app, "PROPFIND", "/caldav", (&user, BEN.1), DISCOVERY).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    }
}
