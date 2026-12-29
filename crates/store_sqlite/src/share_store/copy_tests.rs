//! Reading and writing through a share (`rustical_store::shared` on the SQLite stores).
use crate::SqliteShareStore;
use crate::tests::{TestStoreContext, test_store_context};
use chrono::NaiveDate;
use rstest::rstest;
use rustical_ical::visibility::{FULL, HIDDEN, Policy};
use rustical_ical::{AddressObject, CalendarObject, CalendarObjectType};
use rustical_store::access::{Resolved, ResolvedKind};
use rustical_store::auth::{AuthenticationProvider, Principal, PrincipalType};
use rustical_store::calendar_store::CalendarQuery;
use rustical_store::shared::{ETag, IfMatch, IfNoneMatch};
use rustical_store::{
    Access, Addressbook, AddressbookReadStore, AddressbookWriteStore, Calendar, CalendarMetadata,
    CalendarReadStore, CalendarStore, CalendarWriteStore, CopyRule, Error, Preconditions,
    ShareStore, shared,
};

const OWNER: &str = "user";
const CAL: &str = "cal";
/// The sharee of `cal` and `book`, with write access
const SHAREE: &str = "bob";

fn ics(uid: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTAMP:20260101T000000Z\r\nDTSTART:20260105T100000Z\r\nDTEND:20260105T110000Z\r\n\
         {extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn object(uid: &str, extra: &str) -> CalendarObject {
    CalendarObject::from_ics(ics(uid, extra)).unwrap()
}

const ALARM: &str =
    "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Owner alarm\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n";
const SHAREE_ALARM: &str =
    "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Sharee alarm\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\n";

/// `cal` as the path of the sharee resolves it, with `access`
fn copy(access: Access) -> Resolved {
    Resolved::for_tests(
        OWNER.to_owned(),
        CAL.to_owned(),
        ResolvedKind::Copy {
            access,
            policy: Policy::new(1, 0).unwrap(),
        },
    )
    .in_home_for_tests(SHAREE.to_owned())
}

/// `book` as the path of the sharee resolves it, with `access`
fn book_copy(access: Access) -> Resolved {
    Resolved::for_tests(
        OWNER.to_owned(),
        "book".to_owned(),
        ResolvedKind::Copy {
            access,
            policy: Policy::default(),
        },
    )
    .in_home_for_tests(SHAREE.to_owned())
}

async fn setup() -> TestStoreContext {
    let context = test_store_context().await;
    context
        .cal_store
        .insert_calendar(Calendar {
            principal: OWNER.to_owned(),
            id: CAL.to_owned(),
            meta: CalendarMetadata::default(),
            timezone_id: None,
            deleted_at: None,
            synctoken: 0,
            subscription_url: None,
            push_topic: "topic".to_owned(),
            components: vec![CalendarObjectType::Event, CalendarObjectType::Todo],
        })
        .await
        .unwrap();
    context
        .addr_store
        .insert_addressbook(Addressbook {
            id: "book".to_owned(),
            principal: OWNER.to_owned(),
            displayname: None,
            description: None,
            deleted_at: None,
            synctoken: 0,
            push_topic: "book-topic".to_owned(),
        })
        .await
        .unwrap();
    // The tests read PRIVATE as busy (the calendar's setting; without one both are hidden)
    context
        .share_store
        .set_visibility(OWNER, CAL, Policy::new(1, 0).unwrap())
        .await
        .unwrap();
    context
        .principal_store
        .insert_principal(
            Principal {
                id: SHAREE.to_owned(),
                displayname: None,
                principal_type: PrincipalType::Individual,
                password: None,
                memberships: vec![],
                disabled: false,
            },
            false,
        )
        .await
        .unwrap();
    context
        .share_store
        .share_calendar(OWNER, CAL, SHAREE, Access::Write, None)
        .await
        .unwrap();
    context
        .share_store
        .share_addressbook(OWNER, "book", SHAREE, Access::Write, None)
        .await
        .unwrap();
    context
}

/// `cal` as `sharee` (with write access) sees it now
async fn resolved_for(context: &TestStoreContext, sharee: &str) -> Resolved {
    let policy = context
        .share_store
        .get_visibility(OWNER, CAL)
        .await
        .unwrap();
    Resolved::for_tests(
        OWNER.to_owned(),
        CAL.to_owned(),
        ResolvedKind::Copy {
            access: Access::Write,
            policy,
        },
    )
    .in_home_for_tests(sharee.to_owned())
}

/// Shares `cal` with one more principal, with write access
async fn share_with(context: &TestStoreContext, sharee: &str) {
    context
        .principal_store
        .insert_principal(
            Principal {
                id: sharee.to_owned(),
                displayname: None,
                principal_type: PrincipalType::Individual,
                password: None,
                memberships: vec![],
                disabled: false,
            },
            false,
        )
        .await
        .unwrap();
    context
        .share_store
        .share_calendar(OWNER, CAL, sharee, Access::Write, None)
        .await
        .unwrap();
}

async fn shown_objects(
    store: &impl CalendarStore,
    shares: &SqliteShareStore,
    resolved: &Resolved,
) -> Result<Vec<(String, CalendarObject)>, Error> {
    Ok(shared::objects(store, shares, resolved).await?.1)
}

async fn shown_object(
    store: &impl CalendarStore,
    shares: &SqliteShareStore,
    resolved: &Resolved,
    id: &str,
    show_deleted: bool,
) -> Result<CalendarObject, Error> {
    let (_, object) = shared::object(store, shares, resolved, id, show_deleted).await?;
    Ok(object)
}

async fn shown_query(
    store: &impl CalendarStore,
    shares: &SqliteShareStore,
    resolved: &Resolved,
    query: CalendarQuery,
) -> Result<Vec<(String, CalendarObject)>, Error> {
    Ok(shared::query(store, shares, resolved, query).await?.1)
}

async fn view(context: &TestStoreContext, sharee: &str, id: &str) -> Result<CalendarObject, Error> {
    let resolved = resolved_for(context, sharee).await;
    shown_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        id,
        false,
    )
    .await
}

async fn ics_of(context: &TestStoreContext, sharee: &str, id: &str) -> String {
    view(context, sharee, id)
        .await
        .unwrap()
        .get_ics()
        .to_owned()
}

async fn copy_put(
    context: &TestStoreContext,
    sharee: &str,
    id: &str,
    object: CalendarObject,
) -> Result<Option<String>, Error> {
    shared::put_object(
        &context.cal_store,
        &context.share_store,
        &resolved_for(context, sharee).await,
        id,
        object,
        true,
        Preconditions::default(),
    )
    .await
}

async fn copy_delete(context: &TestStoreContext, sharee: &str, id: &str) -> Result<(), Error> {
    shared::delete_object(
        &context.cal_store,
        &context.share_store,
        &resolved_for(context, sharee).await,
        id,
        true,
        Preconditions::default(),
    )
    .await
}

async fn owner_put(context: &TestStoreContext, id: &str, object: CalendarObject) {
    context
        .cal_store
        .put_object(OWNER, CAL, id, object, true)
        .await
        .unwrap();
}

async fn stored(context: &TestStoreContext, id: &str) -> String {
    context
        .cal_store
        .get_object(OWNER, CAL, id, true)
        .await
        .unwrap()
        .get_ics()
        .to_owned()
}

/// After everything the tests delete
const LATER: &str = "2999-01-01 00:00:00";

/// As if everything had been shared with `sharee` only since `time`
async fn shared_since(context: &TestStoreContext, sharee: &str, time: &str) {
    for sql in [
        "UPDATE calendar_shares SET created_at = ? WHERE sharee = ?",
        "UPDATE addressbook_shares SET created_at = ? WHERE sharee = ?",
    ] {
        sqlx::query(sql)
            .bind(time)
            .bind(sharee)
            .execute(&context.db)
            .await
            .unwrap();
    }
}

fn if_match(etag: &str) -> IfMatch {
    IfMatch::from(etag.parse::<ETag>().unwrap())
}

fn copy_rule(result: Result<impl std::fmt::Debug, Error>, rule: CopyRule) {
    match result {
        Err(Error::CopyRule(got)) => assert_eq!(got, rule),
        other => panic!("expected {rule:?}, got {other:?}"),
    }
}

#[rstest]
#[tokio::test]
async fn test_reads_show_views_only() {
    let context = setup().await;
    owner_put(
        &context,
        "public",
        object("public", &format!("SUMMARY:Lunch\r\n{ALARM}")),
    )
    .await;
    owner_put(
        &context,
        "private",
        object("private", "CLASS:PRIVATE\r\nSUMMARY:Doctor\r\n"),
    )
    .await;
    owner_put(
        &context,
        "confidential",
        object("confidential", "CLASS:CONFIDENTIAL\r\nSUMMARY:Secret\r\n"),
    )
    .await;
    let resolved = copy(Access::Read);

    let objects = shown_objects(&context.cal_store, &context.share_store, &resolved)
        .await
        .unwrap();
    let mut ids: Vec<_> = objects.iter().map(|(id, _)| id.as_str()).collect();
    ids.sort_unstable();
    // The setup's levels: CONFIDENTIAL hidden, PRIVATE only the time
    assert_eq!(ids, ["private", "public"]);
    for (_, object) in &objects {
        let ics = object.get_ics();
        assert!(!ics.contains("Doctor") && !ics.contains("Secret"), "{ics}");
        assert!(!ics.contains("VALARM"), "{ics}");
    }
    assert!(matches!(
        shown_object(
            &context.cal_store,
            &context.share_store,
            &resolved,
            "confidential",
            false
        )
        .await,
        Err(Error::NotFound)
    ));
    // A query returns views: filters run on what the sharee sees
    let found = shown_query(
        &context.cal_store,
        &context.share_store,
        &resolved,
        CalendarQuery::default(),
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|(_, o)| !o.get_ics().contains("Doctor")));

    // The owner's own view is unchanged
    let own = shown_objects(&context.cal_store, &context.share_store, &own())
        .await
        .unwrap();
    assert_eq!(own.len(), 3);
}

#[rstest]
#[tokio::test]
async fn test_sync_reports_hidden_as_removed() {
    let context = setup().await;
    owner_put(&context, "a", object("a", "SUMMARY:A\r\n")).await;
    let resolved = copy(Access::Read);
    let (_, _, _, token) =
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, 0)
            .await
            .unwrap();
    owner_put(
        &context,
        "a",
        object("a", "CLASS:CONFIDENTIAL\r\nSUMMARY:A\r\n"),
    )
    .await;
    let (_, changed, removed, _) =
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, token)
            .await
            .unwrap();
    assert!(changed.is_empty());
    assert_eq!(removed, ["a"]);
}

#[rstest]
#[tokio::test]
async fn test_write_keeps_owner_alarms() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    owner_put(
        &context,
        "e",
        object("e", &format!("SUMMARY:Old\r\n{ALARM}")),
    )
    .await;

    // The sharee sees no alarm; its view's ETag is what If-Match carries
    let seen = shown_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        false,
    )
    .await
    .unwrap();
    assert!(!seen.get_ics().contains("VALARM"));
    // The ETag of the stored object (with the alarm) is not the sharee's: 412
    let raw_etag = context
        .cal_store
        .get_object(OWNER, CAL, "e", false)
        .await
        .unwrap()
        .get_etag();
    let raw_if_match = if_match(&raw_etag);
    assert!(matches!(
        shared::put_object(
            &context.cal_store,
            &context.share_store,
            &resolved,
            "e",
            object("e", "SUMMARY:New\r\n"),
            true,
            Preconditions {
                if_match: Some(&raw_if_match),
                if_none_match: None,
            },
        )
        .await,
        Err(Error::PreconditionFailed)
    ));

    let view_if_match = if_match(&seen.get_etag());
    let etag = shared::put_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        object("e", &format!("SUMMARY:New\r\n{SHAREE_ALARM}")),
        true,
        Preconditions {
            if_match: Some(&view_if_match),
            if_none_match: None,
        },
    )
    .await
    .unwrap();
    // The sharee's alarm is its own: it sees it (so it gets an ETag), the owner does not
    let seen = view(&context, SHAREE, "e").await.unwrap();
    assert_eq!(etag, Some(seen.get_etag()));
    assert!(seen.get_ics().contains("Sharee alarm"));
    assert!(!seen.get_ics().contains("Owner alarm"));
    let ics = stored(&context, "e").await;
    assert!(ics.contains("SUMMARY:New"), "{ics}");
    assert!(ics.contains("Owner alarm"), "{ics}");
    assert!(!ics.contains("Sharee alarm"), "{ics}");

    // Without an alarm in what is sent, the answer has the ETag of the new view
    let etag = shared::put_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        object("e", "SUMMARY:Newer\r\n"),
        true,
        Preconditions::default(),
    )
    .await
    .unwrap()
    .unwrap();
    let seen = shown_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        false,
    )
    .await
    .unwrap();
    assert_eq!(etag, seen.get_etag());
    assert!(!seen.get_ics().contains("VALARM"));
    assert!(stored(&context, "e").await.contains("Owner alarm"));
}

#[rstest]
#[tokio::test]
async fn test_new_exception_inherits_master_alarms() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    owner_put(
        &context,
        "s",
        object(
            "s",
            &format!("RRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Series\r\n{ALARM}"),
        ),
    )
    .await;
    let sent = CalendarObject::from_ics(format!(
        "{}BEGIN:VEVENT\r\nUID:s\r\nDTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20260106T100000Z\r\n\
         DTSTART:20260106T120000Z\r\nDTEND:20260106T130000Z\r\nSUMMARY:Moved\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        ics("s", "RRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Series\r\n")
            .trim_end_matches("END:VCALENDAR\r\n")
    ))
    .unwrap();
    shared::put_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "s",
        sent,
        true,
        Preconditions::default(),
    )
    .await
    .unwrap();
    let ics = stored(&context, "s").await;
    assert_eq!(ics.matches("Owner alarm").count(), 2, "{ics}");
}

#[rstest]
#[tokio::test]
async fn test_alarms_are_personal() {
    let context = setup().await;
    share_with(&context, "carol").await;
    let bob = format!("SUMMARY:New\r\n{SHAREE_ALARM}");
    // A new object: the alarm belongs to who sent it
    let etag = copy_put(&context, SHAREE, "n", object("n", &bob))
        .await
        .unwrap();
    assert!(etag.is_some());
    assert!(!stored(&context, "n").await.contains("VALARM"));
    assert!(ics_of(&context, SHAREE, "n").await.contains("Sharee alarm"));
    assert!(!ics_of(&context, "carol", "n").await.contains("VALARM"));

    // Every write keeps the alarms of the others, and everyone hears of the change
    let token = synctoken(&context).await;
    let carol = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Carol alarm\r\nTRIGGER:-P1D\r\nEND:VALARM\r\n";
    copy_put(
        &context,
        "carol",
        "n",
        object("n", &format!("SUMMARY:New\r\n{carol}")),
    )
    .await
    .unwrap();
    assert_eq!(logged_since(&context, token).await, vec!["n"]);
    owner_put(
        &context,
        "n",
        object("n", &format!("SUMMARY:Owner\r\n{ALARM}")),
    )
    .await;
    for (sharee, own, other) in [
        (SHAREE, "Sharee alarm", "Carol alarm"),
        ("carol", "Carol alarm", "Sharee alarm"),
    ] {
        let ics = ics_of(&context, sharee, "n").await;
        assert!(ics.contains("SUMMARY:Owner") && ics.contains(own), "{ics}");
        assert!(
            !ics.contains(other) && !ics.contains("Owner alarm"),
            "{ics}"
        );
    }
    // Reports and queries show the same as a single read
    let resolved = copy(Access::Write);
    for objects in [
        shown_objects(&context.cal_store, &context.share_store, &resolved)
            .await
            .unwrap(),
        shown_query(
            &context.cal_store,
            &context.share_store,
            &resolved,
            CalendarQuery::default(),
        )
        .await
        .unwrap(),
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, 0)
            .await
            .unwrap()
            .1,
    ] {
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].1.get_ics(), ics_of(&context, SHAREE, "n").await);
    }

    // They end with the object, also if its name is used again
    context
        .cal_store
        .delete_object(OWNER, CAL, "n", false)
        .await
        .unwrap();
    owner_put(&context, "n", object("n", "SUMMARY:Again\r\n")).await;
    assert!(!ics_of(&context, SHAREE, "n").await.contains("VALARM"));
}

/// Only who created an object, and the owner of the calendar, decide who sees it
#[rstest]
#[tokio::test]
async fn test_class_of_others_is_kept() {
    const PRIVATE: &str = "CLASS:PRIVATE\r\n";
    let context = setup().await;
    share_with(&context, "carol").await;
    owner_put(&context, "o", object("o", "")).await;
    copy_put(&context, "carol", "c", object("c", ""))
        .await
        .unwrap();
    for id in ["o", "c"] {
        let before = stored(&context, id).await;
        for class in [PRIVATE, "CLASS:CONFIDENTIAL\r\n", "CLASS:X-OTHER\r\n"] {
            copy_rule(
                copy_put(&context, SHAREE, id, object(id, class)).await,
                CopyRule::Class,
            );
        }
        assert_eq!(stored(&context, id).await, before);
        // PUBLIC is what no CLASS means
        for lines in ["CLASS:PUBLIC\r\nSUMMARY:x\r\n", "SUMMARY:y\r\n"] {
            copy_put(&context, SHAREE, id, object(id, lines))
                .await
                .unwrap();
        }
        // Nor when it undoes its deletion
        copy_delete(&context, SHAREE, id).await.unwrap();
        copy_rule(
            copy_put(&context, SHAREE, id, object(id, PRIVATE)).await,
            CopyRule::Class,
        );
        copy_put(&context, SHAREE, id, object(id, ""))
            .await
            .unwrap();
    }

    // Who created it may, also after somebody else changed it: then only it and the owner see it
    copy_put(&context, "carol", "c", object("c", PRIVATE))
        .await
        .unwrap();
    assert!(view(&context, "carol", "c").await.is_ok());
    assert!(stored(&context, "c").await.contains("PRIVATE"));
    assert!(matches!(
        view(&context, SHAREE, "c").await,
        Err(Error::NotFound)
    ));

    // Where the owner's private objects are shown in full, others can change them but not
    // publish them
    owner_put(&context, "o", object("o", PRIVATE)).await;
    let policy = Policy::new(FULL, HIDDEN).unwrap();
    context
        .share_store
        .set_visibility(OWNER, CAL, policy)
        .await
        .unwrap();
    for lines in ["", "CLASS:PUBLIC\r\n", "CLASS:CONFIDENTIAL\r\n"] {
        copy_rule(
            copy_put(&context, SHAREE, "o", object("o", lines)).await,
            CopyRule::Class,
        );
    }
    copy_put(
        &context,
        SHAREE,
        "o",
        object("o", "CLASS:PRIVATE\r\nSUMMARY:z\r\n"),
    )
    .await
    .unwrap();
}

/// The calendar as its owner sees it
fn own() -> Resolved {
    Resolved::for_tests(OWNER.to_owned(), CAL.to_owned(), ResolvedKind::Own)
}

async fn owner_view(context: &TestStoreContext, id: &str) -> Result<CalendarObject, Error> {
    shown_object(&context.cal_store, &context.share_store, &own(), id, true).await
}

/// What a sharee adds and does not make public is hidden from the owner too, and safe from it
#[rstest]
#[case(Policy::default())]
#[case(Policy::new(FULL, FULL).unwrap())]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_private_objects_of_a_sharee_are_hidden_from_the_owner(#[case] policy: Policy) {
    let context = setup().await;
    let (cal_store, shares) = (&context.cal_store, &context.share_store);
    share_with(&context, "carol").await;
    shares.set_visibility(OWNER, CAL, policy).await.unwrap();
    owner_put(&context, "own", object("own", "CLASS:PRIVATE\r\n")).await;
    let (.., token) = shared::sync_changes(cal_store, shares, &own(), 0)
        .await
        .unwrap();
    let count = async || {
        let data = cal_store.calendar_metadata(OWNER, CAL).await.unwrap();
        (data.len, data.deleted_len)
    };
    for class in ["PRIVATE", "CONFIDENTIAL", "X-OTHER"] {
        let private = || object("p", &format!("CLASS:{class}\r\nSUMMARY:Gift\r\n"));
        copy_put(&context, SHAREE, "p", private()).await.unwrap();
        let before = stored(&context, "p").await;
        assert!(ics_of(&context, SHAREE, "p").await.contains("Gift"));

        // Every way to read
        let hidden = async || {
            assert!(matches!(
                owner_view(&context, "p").await,
                Err(Error::NotFound)
            ));
            assert!(view(&context, "carol", "p").await.is_err());
            let (views, listed) = shared::objects(cal_store, shares, &own()).await.unwrap();
            assert_eq!(views.level("p", &private()), HIDDEN);
            let found = shown_query(cal_store, shares, &own(), CalendarQuery::default())
                .await
                .unwrap();
            for objects in [listed, found] {
                let ids: Vec<_> = objects.iter().map(|(id, _)| id.as_str()).collect();
                assert_eq!(ids, ["own"]);
            }
            let (_, changed, removed, _) = shared::sync_changes(cal_store, shares, &own(), token)
                .await
                .unwrap();
            assert!(changed.is_empty() && removed == ["p"], "{removed:?}");
            assert_eq!(count().await, (1, 0));
        };
        hidden().await;

        // Every way to write
        let put = async |id: &str, uid: &str| {
            let object = object(uid, "");
            cal_store.put_object(OWNER, CAL, id, object, true).await
        };
        copy_rule(put("p", "p").await, CopyRule::Level);
        copy_rule(put("p", "other").await, CopyRule::Level);
        assert!(put("q", "p").await.is_err());
        let calendar = cal_store.get_calendar(OWNER, CAL, false).await.unwrap();
        assert!(
            cal_store
                .import_calendar(calendar, vec![object("p", "")], true)
                .await
                .is_err()
        );
        for use_trashbin in [true, false] {
            assert!(matches!(
                cal_store.delete_object(OWNER, CAL, "p", use_trashbin).await,
                Err(Error::NotFound)
            ));
        }
        assert_eq!(stored(&context, "p").await, before);

        // Also in the trash bin, from where only its author gets it back
        copy_delete(&context, SHAREE, "p").await.unwrap();
        hidden().await;
        copy_rule(put("p", "p").await, CopyRule::Level);
        assert!(cal_store.restore_object(OWNER, CAL, "p").await.is_err());
        assert!(
            cal_store
                .delete_object(OWNER, CAL, "p", false)
                .await
                .is_err()
        );
        copy_put(&context, SHAREE, "p", private()).await.unwrap();
        assert_eq!(stored(&context, "p").await, before);

        // Once public the owner sees and changes it, but cannot hide it: nobody else could see it
        copy_put(&context, SHAREE, "p", object("p", ""))
            .await
            .unwrap();
        assert!(owner_view(&context, "p").await.is_ok());
        assert_eq!(count().await, (2, 0));
        copy_rule(
            cal_store.put_object(OWNER, CAL, "p", private(), true).await,
            CopyRule::Class,
        );
        owner_put(&context, "p", object("p", "SUMMARY:Edited\r\n")).await;
        assert!(ics_of(&context, SHAREE, "p").await.contains("Edited"));
    }
}

/// The end of a share does not show private objects to the owner, and does not lose them
#[rstest]
#[tokio::test]
async fn test_private_objects_outlive_the_share() {
    let context = setup().await;
    let shares = &context.share_store;
    copy_put(&context, SHAREE, "p", object("p", "CLASS:PRIVATE\r\n"))
        .await
        .unwrap();
    copy_put(&context, SHAREE, "x", object("x", ""))
        .await
        .unwrap();
    shares.unshare_calendar(OWNER, CAL, SHAREE).await.unwrap();
    assert!(owner_view(&context, "p").await.is_err());
    // All others are the owner's now
    owner_put(&context, "x", object("x", "CLASS:PRIVATE\r\n")).await;
    assert!(owner_view(&context, "x").await.is_ok());

    shares
        .share_calendar(OWNER, CAL, SHAREE, Access::Write, None)
        .await
        .unwrap();
    copy_put(
        &context,
        SHAREE,
        "p",
        object("p", "CLASS:PRIVATE\r\nSUMMARY:Back\r\n"),
    )
    .await
    .unwrap();
    assert!(ics_of(&context, SHAREE, "p").await.contains("Back"));
    assert!(owner_view(&context, "p").await.is_err());
    copy_rule(
        copy_put(&context, SHAREE, "x", object("x", "")).await,
        CopyRule::Level,
    );
}

/// With an account go the private objects it added, which nobody else could see or delete
#[rstest]
#[case(true)]
#[case(false)]
#[tokio::test]
async fn test_removing_an_author(#[case] shared_until_then: bool) {
    let context = setup().await;
    let cal_store = &context.cal_store;
    for (id, class) in [
        ("p", "CLASS:PRIVATE\r\n"),
        ("t", "CLASS:PRIVATE\r\n"),
        ("x", ""),
    ] {
        copy_put(&context, SHAREE, id, object(id, class))
            .await
            .unwrap();
    }
    copy_delete(&context, SHAREE, "t").await.unwrap();
    owner_put(&context, "own", object("own", "CLASS:PRIVATE\r\n")).await;
    let (.., token) = cal_store.sync_changes(OWNER, CAL, 0).await.unwrap();
    if !shared_until_then {
        context
            .share_store
            .unshare_calendar(OWNER, CAL, SHAREE)
            .await
            .unwrap();
    }
    context
        .principal_store
        .remove_principal(SHAREE)
        .await
        .unwrap();
    for id in ["p", "t"] {
        let object = cal_store.get_object(OWNER, CAL, id, true).await;
        assert!(matches!(object, Err(Error::NotFound)));
    }
    let (_, removed, _) = cal_store.sync_changes(OWNER, CAL, token).await.unwrap();
    assert!(removed.contains(&"p".to_owned()));
    // The rest is the owner's
    owner_put(&context, "x", object("x", "CLASS:PRIVATE\r\n")).await;
    for id in ["x", "own"] {
        assert!(owner_view(&context, id).await.is_ok());
    }
}

/// The owner hides private objects after a sync has resolved the share: the token it returns
/// covers that change, so the objects must be reported as removed
#[rstest]
#[tokio::test]
async fn test_sync_uses_the_current_policy() {
    let context = setup().await;
    let set = |private| {
        let shares = context.share_store.clone();
        async move {
            let policy = Policy::new(private, 0).unwrap();
            shares.set_visibility(OWNER, CAL, policy).await.unwrap();
        }
    };
    set(FULL).await;
    owner_put(&context, "p", object("p", "CLASS:PRIVATE\r\n")).await;
    let resolved = resolved_for(&context, SHAREE).await;
    let token = synctoken(&context).await;
    set(HIDDEN).await;
    let (views, changed, removed, new_token) =
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, token)
            .await
            .unwrap();
    assert!(new_token > token);
    assert!(changed.is_empty());
    assert_eq!(removed, ["p"]);
    assert_eq!(views.level("p", &object("p", "CLASS:PRIVATE\r\n")), HIDDEN);
}

/// A share that ends and starts again has the same name: a client with a token from before must
/// hear that its alarms are gone. Its private objects are still there
#[rstest]
#[tokio::test]
async fn test_resharing_is_synced() {
    let context = setup().await;
    context
        .share_store
        .set_visibility(OWNER, CAL, Policy::default())
        .await
        .unwrap();
    owner_put(&context, "other", object("other", "SUMMARY:x\r\n")).await;
    copy_put(&context, SHAREE, "a", object("a", SHAREE_ALARM))
        .await
        .unwrap();
    copy_put(&context, SHAREE, "p", object("p", "CLASS:PRIVATE\r\n"))
        .await
        .unwrap();
    let token = synctoken(&context).await;
    context
        .share_store
        .unshare_calendar(OWNER, CAL, SHAREE)
        .await
        .unwrap();
    assert!(matches!(
        context
            .share_store
            .unshare_calendar(OWNER, CAL, SHAREE)
            .await,
        Err(Error::NotFound)
    ));
    context
        .share_store
        .share_calendar(OWNER, CAL, SHAREE, Access::Write, None)
        .await
        .unwrap();
    let resolved = resolved_for(&context, SHAREE).await;
    let (_, changed, removed, _) =
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, token)
            .await
            .unwrap();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, "a");
    assert!(!changed[0].1.get_ics().contains("VALARM"));
    assert!(removed.is_empty(), "{removed:?}");
    assert!(view(&context, SHAREE, "p").await.is_ok());
}

#[rstest]
#[tokio::test]
async fn test_deleted_objects_can_be_added_again() {
    let context = setup().await;
    share_with(&context, "carol").await;
    owner_put(&context, "e", object("e", &format!("SUMMARY:x\r\n{ALARM}"))).await;
    let with_alarm = || object("e", &format!("SUMMARY:x\r\n{SHAREE_ALARM}"));
    copy_put(&context, "carol", "e", with_alarm())
        .await
        .unwrap();
    let everyones_alarms = async |id: &str, summary: &str| {
        let ics = stored(&context, id).await;
        assert!(
            ics.contains(&format!("SUMMARY:{summary}\r\n")) && ics.contains("Owner alarm"),
            "{ics}"
        );
        let ics = ics_of(&context, "carol", id).await;
        assert!(ics.contains("Sharee alarm"), "{ics}");
        assert!(!ics_of(&context, SHAREE, id).await.contains("VALARM"));
    };
    let owner_delete = async |id: &str| {
        let deleted = context.cal_store.delete_object(OWNER, CAL, id, true).await;
        deleted.unwrap();
    };

    // By who deleted it
    copy_delete(&context, SHAREE, "e").await.unwrap();
    copy_rule(
        copy_put(&context, SHAREE, "e", object("other", "")).await,
        CopyRule::UidChanged,
    );
    copy_put(&context, SHAREE, "e", object("e", "SUMMARY:Back\r\n"))
        .await
        .unwrap();
    everyones_alarms("e", "Back").await;

    // By somebody else, also under a new name: then the object moves, also in the sync of the owner
    copy_delete(&context, "carol", "e").await.unwrap();
    copy_rule(
        copy_put(&context, SHAREE, "e", object("e", "CLASS:PRIVATE\r\n")).await,
        CopyRule::Class,
    );
    let token = synctoken(&context).await;
    copy_put(&context, SHAREE, "e2", object("e", "SUMMARY:Moved\r\n"))
        .await
        .unwrap();
    assert!(matches!(
        view(&context, SHAREE, "e").await,
        Err(Error::NotFound)
    ));
    everyones_alarms("e2", "Moved").await;
    assert_eq!(logged_since(&context, token).await, vec!["e2"]);
    // Who is second under yet another name
    copy_rule(
        copy_put(&context, SHAREE, "e3", object("e", "")).await,
        CopyRule::ForeignUid,
    );

    // What the owner deleted
    for id in ["e2", "e3"] {
        owner_delete("e2").await;
        copy_put(&context, SHAREE, id, object("e", "SUMMARY:Again\r\n"))
            .await
            .unwrap();
        everyones_alarms(id, "Again").await;
    }

    // By the owner, with the alarms it sends
    copy_delete(&context, SHAREE, "e3").await.unwrap();
    let token = synctoken(&context).await;
    owner_put(
        &context,
        "e4",
        object("e", &format!("SUMMARY:Owner\r\n{ALARM}")),
    )
    .await;
    everyones_alarms("e4", "Owner").await;
    assert_eq!(logged_since(&context, token).await, vec!["e4"]);
    copy_rule(
        context
            .cal_store
            .put_object(OWNER, CAL, "e5", object("e", ""), true)
            .await,
        CopyRule::ForeignUid,
    );

    // After who created and deleted it has left
    let by_carol = || object("c", "SUMMARY:Party\r\n");
    copy_put(&context, "carol", "c", by_carol()).await.unwrap();
    copy_delete(&context, "carol", "c").await.unwrap();
    context
        .principal_store
        .remove_principal("carol")
        .await
        .unwrap();
    for id in ["c", "c2"] {
        copy_put(&context, SHAREE, id, by_carol()).await.unwrap();
        assert!(ics_of(&context, SHAREE, id).await.contains("Party"));
        owner_delete(id).await;
    }
}

/// What a sharee did not see when it was deleted stays as it is. The answers are the same for
/// what was hidden and for what was deleted before, so nobody learns which of them it is
#[rstest]
#[tokio::test]
async fn test_unseen_deleted_objects_are_out_of_reach() {
    let context = setup().await;
    share_with(&context, "carol").await;
    let set_policy = async |private, confidential| {
        let policy = Policy::new(private, confidential).unwrap();
        let set = context.share_store.set_visibility(OWNER, CAL, policy).await;
        set.unwrap();
    };
    let refused = async |sharee: &str, id: &str| {
        let before = stored(&context, id).await;
        for class in ["", "CLASS:PRIVATE\r\n", "CLASS:CONFIDENTIAL\r\n"] {
            copy_rule(
                copy_put(&context, sharee, id, object(id, class)).await,
                CopyRule::TrashHref,
            );
            copy_rule(
                copy_put(&context, sharee, "new", object(id, class)).await,
                CopyRule::ForeignUid,
            );
        }
        copy_rule(
            copy_put(&context, sharee, id, object("new", "")).await,
            CopyRule::TrashHref,
        );
        assert_eq!(stored(&context, id).await, before);
        let live = context.cal_store.get_object(OWNER, CAL, id, false).await;
        assert!(matches!(live, Err(Error::NotFound)));
    };

    // Of the owner, at every level below the full one
    for (id, class) in [
        ("open", ""),
        ("private", "CLASS:PRIVATE\r\n"),
        ("confidential", "CLASS:CONFIDENTIAL\r\n"),
    ] {
        owner_put(&context, id, object(id, class)).await;
        let deleted = context.cal_store.delete_object(OWNER, CAL, id, true).await;
        deleted.unwrap();
    }
    for level in 0..FULL {
        set_policy(level, 0).await;
        refused(SHAREE, "private").await;
        refused(SHAREE, "confidential").await;
    }
    // Of a sharee: for the owner too
    copy_put(
        &context,
        SHAREE,
        "bobs",
        object("bobs", "CLASS:PRIVATE\r\n"),
    )
    .await
    .unwrap();
    copy_delete(&context, SHAREE, "bobs").await.unwrap();
    let before = stored(&context, "bobs").await;
    for (id, rule) in [("bobs", CopyRule::Level), ("new", CopyRule::ForeignUid)] {
        copy_rule(
            context
                .cal_store
                .put_object(OWNER, CAL, id, object("bobs", ""), true)
                .await,
            rule,
        );
    }
    assert_eq!(stored(&context, "bobs").await, before);
    set_policy(FULL, FULL).await;
    refused("carol", "bobs").await;

    // The calendar was shared with it after the deletion
    shared_since(&context, SHAREE, LATER).await;
    for id in ["open", "private", "confidential"] {
        refused(SHAREE, id).await;
    }
    // Its own it saw before that share
    copy_put(
        &context,
        SHAREE,
        "bobs2",
        object("bobs", "CLASS:PRIVATE\r\n"),
    )
    .await
    .unwrap();
    assert!(view(&context, "carol", "bobs2").await.is_err());

    // With full access to private objects they are as all others, and keep their CLASS
    for (id, class) in [
        ("private", "CLASS:PRIVATE\r\n"),
        ("confidential", "CLASS:CONFIDENTIAL\r\n"),
    ] {
        copy_rule(
            copy_put(&context, "carol", id, object(id, "")).await,
            CopyRule::Class,
        );
        copy_put(&context, "carol", id, object(id, class))
            .await
            .unwrap();
        assert!(owner_view(&context, id).await.is_ok());
    }
}

/// Another contact neither replaces a deleted one with the same file name, nor one that has no UID
/// either
#[rstest]
#[case("UID:other\r\n")]
#[case("UID:\r\n")]
#[case("")]
#[tokio::test]
async fn test_other_contacts_keep_deleted_ones(#[case] uid: &str) {
    let context = setup().await;
    let resolved = book_copy(Access::Write);
    let card = |uid: &str, name: &str| {
        AddressObject::from_vcf(format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\n{uid}FN:{name}\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    };
    let put = async |id: &str, object: AddressObject| {
        let stores = (&context.addr_store, &context.share_store);
        let conditions = Preconditions::default();
        shared::put_address_object(stores.0, stores.1, &resolved, id, object, true, conditions)
            .await
    };
    let owner_put = async |id: &str, object: AddressObject| {
        AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", id, object, true)
            .await
            .unwrap();
    };
    let trash = async || {
        let sql = "SELECT vcf FROM addressobjects WHERE deleted_at IS NOT NULL ORDER BY id";
        sqlx::query_scalar::<_, String>(sql)
            .fetch_all(&context.db)
            .await
            .unwrap()
    };
    for (id, uid) in [("c", "UID:c\r\n"), ("none", uid)] {
        owner_put(id, card(uid, "Deleted")).await;
        AddressbookWriteStore::delete_object(&context.addr_store, OWNER, "book", id, true)
            .await
            .unwrap();
    }
    let before = trash().await;
    copy_rule(put("c", card(uid, "New")).await, CopyRule::TrashHref);
    if uid != "UID:other\r\n" {
        put("n1", card(uid, "New")).await.unwrap();
        put("n2", card(uid, "New")).await.unwrap();
        owner_put("n3", card(uid, "New")).await;
    }
    assert_eq!(trash().await, before);
    // Itself it can be added again
    put("none", card(uid, "Again")).await.unwrap();
    assert_eq!(trash().await.len(), 1);
    // A live one is changed like any other, also its UID
    put("none", card("UID:changed\r\n", "Again")).await.unwrap();
}

/// Otherwise who got the share between the two deletions could add it again
#[tokio::test]
async fn test_deleting_again_keeps_the_time() {
    let context = setup().await;
    owner_put(&context, "e", object("e", "")).await;
    let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:e\r\nFN:x\r\nEND:VCARD\r\n";
    let card = AddressObject::from_vcf(card.to_owned()).unwrap();
    AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", "e", card, true)
        .await
        .unwrap();
    for table in ["calendarobjects", "addressobjects"] {
        let first = "2020-01-01 00:00:00";
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET deleted_at = ?"
        )))
        .bind(first)
        .execute(&context.db)
        .await
        .unwrap();
        if table == "calendarobjects" {
            context.cal_store.delete_object(OWNER, CAL, "e", true).await
        } else {
            AddressbookWriteStore::delete_object(&context.addr_store, OWNER, "book", "e", true)
                .await
        }
        .unwrap();
        let time: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT deleted_at FROM {table}"
        )))
        .fetch_one(&context.db)
        .await
        .unwrap();
        assert_eq!(time, first, "{table}");
    }
}

/// Several people add a deleted object or contact again at the same time, all under new names or
/// all only if there is none: it is there once, and the others get to know why
#[rstest]
#[case(true)]
#[case(false)]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_adding_again_at_the_same_time(#[case] new_names: bool) {
    let context = setup().await;
    let sharees: Vec<_> = (0..8).map(|n| format!("s{n}")).collect();
    for sharee in &sharees {
        share_with(&context, sharee).await;
        let shares = &context.share_store;
        shares
            .share_addressbook(OWNER, "book", sharee, Access::Write, None)
            .await
            .unwrap();
    }
    let card = || {
        let vcf = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:e\r\nFN:x\r\nEND:VCARD\r\n";
        AddressObject::from_vcf(vcf.to_owned()).unwrap()
    };
    owner_put(&context, "e", object("e", "")).await;
    AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", "e", card(), true)
        .await
        .unwrap();
    copy_delete(&context, SHAREE, "e").await.unwrap();
    AddressbookWriteStore::delete_object(&context.addr_store, OWNER, "book", "e", true)
        .await
        .unwrap();

    let mut tasks = tokio::task::JoinSet::new();
    for sharee in sharees {
        let context = context.clone();
        tasks.spawn(async move {
            let id = if new_names { sharee.as_str() } else { "e" };
            let any = IfNoneMatch::any();
            let conditions = || Preconditions {
                if_match: None,
                if_none_match: Some(&any),
            };
            let shares = &context.share_store;
            let event = shares
                .put_copy_object(OWNER, CAL, &sharee, id, object("e", ""), conditions())
                .await;
            let contact = shares
                .put_copy_address_object(OWNER, "book", &sharee, id, card(), conditions())
                .await;
            [event, contact]
        });
    }
    let results = tasks.join_all().await;
    for kind in 0..2 {
        let mut added = 0;
        for result in &results {
            match &result[kind] {
                Ok(_) => added += 1,
                Err(Error::CopyRule(CopyRule::ForeignUid)) if new_names => {}
                Err(Error::PreconditionFailed) if !new_names => {}
                Err(err) => panic!("{err:?}"),
            }
        }
        assert_eq!(added, 1);
    }
    assert_eq!(
        context
            .cal_store
            .get_objects(OWNER, CAL)
            .await
            .unwrap()
            .len(),
        1
    );
    let contacts = AddressbookReadStore::get_objects(&context.addr_store, OWNER, "book").await;
    assert_eq!(contacts.unwrap().len(), 1);
}

#[rstest]
#[case(Policy::default())]
#[case(Policy::new(1, 0).unwrap())]
#[tokio::test]
async fn test_author_keeps_its_private_objects(#[case] policy: Policy) {
    let context = setup().await;
    share_with(&context, "carol").await;
    context
        .share_store
        .set_visibility(OWNER, CAL, policy)
        .await
        .unwrap();
    let private = |summary: &str| {
        object(
            "p",
            &format!("CLASS:PRIVATE\r\nSUMMARY:{summary}\r\n{SHAREE_ALARM}"),
        )
    };
    let etag = copy_put(&context, SHAREE, "p", private("Doctor"))
        .await
        .unwrap();
    // The author sees, changes and deletes it
    assert_eq!(
        etag,
        Some(view(&context, SHAREE, "p").await.unwrap().get_etag())
    );
    let ics = ics_of(&context, SHAREE, "p").await;
    assert!(
        ics.contains("Doctor") && ics.contains("Sharee alarm"),
        "{ics}"
    );
    copy_put(&context, SHAREE, "p", private("Dentist"))
        .await
        .unwrap();
    assert!(stored(&context, "p").await.contains("Dentist"));
    // Nobody else sees it
    assert!(matches!(
        view(&context, "carol", "p").await,
        Err(Error::NotFound)
    ));
    copy_rule(
        copy_put(&context, "carol", "p", private("x")).await,
        CopyRule::Level,
    );
    copy_delete(&context, SHAREE, "p").await.unwrap();
    copy_put(&context, SHAREE, "p", private("Again"))
        .await
        .unwrap();
    assert!(ics_of(&context, SHAREE, "p").await.contains("Again"));

    // Private objects of the owner stay hidden from the sharee
    owner_put(
        &context,
        "o",
        object("o", "CLASS:PRIVATE\r\nSUMMARY:Secret\r\n"),
    )
    .await;
    copy_rule(
        copy_put(&context, SHAREE, "o", object("o", "")).await,
        CopyRule::Level,
    );
    // Also under the name of an object the sharee created once
    copy_put(&context, SHAREE, "p", object("p", ""))
        .await
        .unwrap();
    owner_put(
        &context,
        "p",
        object("new", "CLASS:PRIVATE\r\nSUMMARY:Secret\r\n"),
    )
    .await;
    for id in ["o", "p"] {
        if let Ok(seen) = view(&context, SHAREE, id).await {
            assert!(!seen.get_ics().contains("Secret"), "{}", seen.get_ics());
        }
    }
}

#[rstest]
#[tokio::test]
async fn test_write_rules() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    let put = |id: &'static str, object: CalendarObject| {
        let context = context.clone();
        let resolved = resolved.clone();
        async move {
            shared::put_object(
                &context.cal_store,
                &context.share_store,
                &resolved,
                id,
                object,
                true,
                Preconditions::default(),
            )
            .await
        }
    };
    owner_put(&context, "live", object("live-uid", "SUMMARY:Live\r\n")).await;
    owner_put(
        &context,
        "trashed",
        object("trashed-uid", "SUMMARY:Trash\r\n"),
    )
    .await;
    context
        .cal_store
        .delete_object(OWNER, CAL, "trashed", true)
        .await
        .unwrap();
    shared_since(&context, SHAREE, LATER).await;
    owner_put(
        &context,
        "private",
        object("private-uid", "CLASS:PRIVATE\r\n"),
    )
    .await;

    // A new name with the UID of another object, live or in the trash bin
    copy_rule(
        put("new1", object("live-uid", "")).await,
        CopyRule::ForeignUid,
    );
    copy_rule(
        put("new2", object("trashed-uid", "")).await,
        CopyRule::ForeignUid,
    );
    // An existing name with another UID
    copy_rule(
        put("live", object("other-uid", "")).await,
        CopyRule::UidChanged,
    );
    // The same for its name, as it was deleted before the sharee could see it
    copy_rule(
        put("trashed", object("trashed-uid", "")).await,
        CopyRule::TrashHref,
    );
    assert!(
        context
            .cal_store
            .get_object(OWNER, CAL, "trashed", false)
            .await
            .is_err()
    );
    // Objects the sharee does not see in full
    copy_rule(
        put("private", object("private-uid", "")).await,
        CopyRule::Level,
    );
    // A read-only share writes nothing
    assert!(matches!(
        shared::put_object(
            &context.cal_store,
            &context.share_store,
            &copy(Access::Read),
            "new3",
            object("new3", ""),
            true,
            Preconditions::default(),
        )
        .await,
        Err(Error::Forbidden)
    ));
    // If-None-Match: * on an existing object
    let any = IfNoneMatch::any();
    assert!(matches!(
        shared::put_object(
            &context.cal_store,
            &context.share_store,
            &resolved,
            "live",
            object("live-uid", "SUMMARY:x\r\n"),
            true,
            Preconditions {
                if_match: None,
                if_none_match: Some(&any),
            },
        )
        .await,
        Err(Error::PreconditionFailed)
    ));

    // Nor can a sharee hide it, from itself and all others
    let before = stored(&context, "live").await;
    copy_rule(
        put(
            "live",
            object("live-uid", "CLASS:CONFIDENTIAL\r\nSUMMARY:Hidden\r\n"),
        )
        .await,
        CopyRule::Class,
    );
    assert_eq!(stored(&context, "live").await, before);
}

#[rstest]
#[tokio::test]
async fn test_races_with_the_owner() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    owner_put(&context, "e", object("e", "SUMMARY:Shared\r\n")).await;
    let seen = shown_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        false,
    )
    .await
    .unwrap();
    let seen_if_match = if_match(&seen.get_etag());
    let put = |with_etag: bool| {
        let context = context.clone();
        let resolved = resolved.clone();
        let seen_if_match = seen_if_match.clone();
        async move {
            shared::put_object(
                &context.cal_store,
                &context.share_store,
                &resolved,
                "e",
                object("e", "SUMMARY:Sharee\r\n"),
                true,
                Preconditions {
                    if_match: with_etag.then_some(&seen_if_match),
                    if_none_match: None,
                },
            )
            .await
        }
    };

    // The owner makes it confidential before the sharee writes: nothing is written back
    owner_put(
        &context,
        "e",
        object("e", "CLASS:CONFIDENTIAL\r\nSUMMARY:Shared\r\n"),
    )
    .await;
    copy_rule(put(true).await, CopyRule::Level);
    assert!(stored(&context, "e").await.contains("CLASS:CONFIDENTIAL"));

    // The owner changes it: the sharee's old ETag fails
    owner_put(&context, "e", object("e", "SUMMARY:Changed\r\n")).await;
    assert!(matches!(put(true).await, Err(Error::PreconditionFailed)));

    // The owner moves it to the trash bin: the old ETag fails, but the sharee can add it again
    context
        .cal_store
        .delete_object(OWNER, CAL, "e", true)
        .await
        .unwrap();
    assert!(matches!(put(true).await, Err(Error::PreconditionFailed)));
    put(false).await.unwrap();
    assert!(stored(&context, "e").await.contains("SUMMARY:Sharee"));
}

#[rstest]
#[tokio::test]
async fn test_moved_object_is_found_in_its_new_time_range() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    owner_put(&context, "m", object("m", "SUMMARY:Meeting\r\n")).await;
    let moved =
        CalendarObject::from_ics(ics("m", "SUMMARY:Meeting\r\n").replace("20260105", "20270105"))
            .unwrap();
    shared::put_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "m",
        moved,
        true,
        Preconditions::default(),
    )
    .await
    .unwrap();
    let range = |year: i32| CalendarQuery {
        time_start: NaiveDate::from_ymd_opt(year, 1, 1),
        time_end: NaiveDate::from_ymd_opt(year, 1, 31),
    };
    assert_eq!(
        shown_query(
            &context.cal_store,
            &context.share_store,
            &resolved,
            range(2027)
        )
        .await
        .unwrap()
        .len(),
        1
    );
    assert!(
        shown_query(
            &context.cal_store,
            &context.share_store,
            &resolved,
            range(2026)
        )
        .await
        .unwrap()
        .is_empty()
    );
}

#[rstest]
#[tokio::test]
async fn test_delete_through_a_share() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    owner_put(&context, "e", object("e", "SUMMARY:x\r\n")).await;
    owner_put(&context, "p", object("p", "CLASS:PRIVATE\r\n")).await;
    owner_put(&context, "c", object("c", "CLASS:CONFIDENTIAL\r\n")).await;
    let delete = |id: &'static str| {
        let context = context.clone();
        let resolved = resolved.clone();
        async move {
            shared::delete_object(
                &context.cal_store,
                &context.share_store,
                &resolved,
                id,
                false,
                Preconditions::default(),
            )
            .await
        }
    };
    copy_rule(delete("p").await, CopyRule::Level);
    assert!(matches!(delete("c").await, Err(Error::NotFound)));
    // Always into the trash bin, even when asked for a hard delete
    delete("e").await.unwrap();
    assert!(
        context
            .cal_store
            .get_object(OWNER, CAL, "e", true)
            .await
            .is_ok()
    );
    assert!(
        context
            .cal_store
            .get_object(OWNER, CAL, "e", false)
            .await
            .is_err()
    );
}

#[rstest]
#[tokio::test]
async fn test_visibility_changes_are_synced() {
    let context = setup().await;
    let shares = &context.share_store;
    // No row (a calendar the setup did not set): hidden, both
    assert_eq!(
        shares.get_visibility(OWNER, "other").await.unwrap(),
        Policy::new(0, 0).unwrap()
    );
    assert_eq!(Policy::default(), Policy::new(0, 0).unwrap());
    assert!(matches!(
        shares
            .set_visibility(OWNER, "nope", Policy::new(1, 0).unwrap())
            .await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        shares
            .set_visibility(
                OWNER,
                CAL,
                Policy {
                    private: 1,
                    confidential: 2
                }
            )
            .await,
        Err(Error::InvalidVisibility)
    ));

    owner_put(&context, "public", object("public", "")).await;
    owner_put(&context, "private", object("private", "CLASS:PRIVATE\r\n")).await;
    owner_put(
        &context,
        "confidential",
        object("confidential", "CLASS:CONFIDENTIAL\r\n"),
    )
    .await;
    let before = context
        .cal_store
        .get_calendar(OWNER, CAL, false)
        .await
        .unwrap()
        .synctoken;
    let policy = Policy::new(3, 2).unwrap();
    shares.set_visibility(OWNER, CAL, policy).await.unwrap();
    assert_eq!(shares.get_visibility(OWNER, CAL).await.unwrap(), policy);
    // Per calendar: another one of the owner keeps its own (here: none set)
    assert_eq!(
        shares.get_visibility(OWNER, "other").await.unwrap(),
        Policy::default()
    );
    let after = context
        .cal_store
        .get_calendar(OWNER, CAL, false)
        .await
        .unwrap()
        .synctoken;
    // One change per object whose view depends on the policy
    assert_eq!(after - before, 2);
    let (changed, _, _) = context
        .cal_store
        .sync_changes(OWNER, CAL, before)
        .await
        .unwrap();
    let mut ids: Vec<_> = changed.iter().map(|(id, _)| id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["confidential", "private"]);
}

#[rstest]
#[tokio::test]
async fn test_contacts_through_a_share() {
    let context = setup().await;
    let resolved = book_copy(Access::Write);
    let card = |name: &str| {
        AddressObject::from_vcf(format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c\r\nFN:{name}\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    };
    let put = |id: &'static str, object: AddressObject| {
        let context = context.clone();
        let resolved = resolved.clone();
        async move {
            shared::put_address_object(
                &context.addr_store,
                &context.share_store,
                &resolved,
                id,
                object,
                true,
                Preconditions::default(),
            )
            .await
        }
    };
    put("c", card("First")).await.unwrap();
    put("c", card("Second")).await.unwrap();
    assert!(
        shared::address_object(&context.addr_store, &resolved, "c", false)
            .await
            .unwrap()
            .get_vcf()
            .contains("Second")
    );
    shared::delete_address_object(
        &context.addr_store,
        &context.share_store,
        &resolved,
        "c",
        false,
        Preconditions::default(),
    )
    .await
    .unwrap();
    // In the owner's trash bin
    assert!(
        AddressbookReadStore::get_object(&context.addr_store, OWNER, "book", "c", true)
            .await
            .is_ok()
    );
    let get = |id| AddressbookReadStore::get_object(&context.addr_store, OWNER, "book", id, false);
    let owner_delete = async |id| {
        AddressbookWriteStore::delete_object(&context.addr_store, OWNER, "book", id, true)
            .await
            .unwrap();
    };
    // Everyone may add it again, also what the owner deleted, and under another name: then it moves
    put("c", card("Third")).await.unwrap();
    owner_delete("c").await;
    put("c", card("Fourth")).await.unwrap();
    assert!(get("c").await.unwrap().get_vcf().contains("Fourth"));
    owner_delete("c").await;
    put("c2", card("Fifth")).await.unwrap();
    assert!(get("c2").await.unwrap().get_vcf().contains("Fifth"));
    let old = AddressbookReadStore::get_object(&context.addr_store, OWNER, "book", "c", true).await;
    assert!(matches!(old, Err(Error::NotFound)));
    // Only once
    copy_rule(put("c3", card("Sixth")).await, CopyRule::ForeignUid);
    // The owner under a new name: it is not in the trash bin anymore, where a sharee would find it
    let owner_put = async |id, name| {
        AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", id, card(name), true)
            .await
            .unwrap();
    };
    owner_delete("c2").await;
    owner_put("c4", "Owner").await;
    copy_rule(put("c2", card("Sixth")).await, CopyRule::ForeignUid);
    // The owner can have several with one UID: a deletion of one can still be undone
    owner_put("c2", "Second").await;
    owner_delete("c2").await;
    put("c2", card("Second")).await.unwrap();
    assert!(get("c4").await.unwrap().get_vcf().contains("Owner"));
    owner_delete("c4").await;

    // Not what was deleted before the book was shared with it
    owner_delete("c2").await;
    shared_since(&context, SHAREE, LATER).await;
    copy_rule(put("c2", card("Sixth")).await, CopyRule::TrashHref);
    copy_rule(put("c3", card("Sixth")).await, CopyRule::ForeignUid);
    assert!(matches!(get("c2").await, Err(Error::NotFound)));
}

#[rstest]
#[tokio::test]
async fn test_read_shares_write_nothing() {
    let context = setup().await;
    owner_put(&context, "e", object("e", "SUMMARY:Kept\r\n")).await;
    let card = AddressObject::from_vcf(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c\r\nFN:Kept\r\nEND:VCARD\r\n".to_owned(),
    )
    .unwrap();
    AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", "c", card, true)
        .await
        .unwrap();
    let read = copy(Access::Read);
    let book = book_copy(Access::Read);
    let changed = |vcf: &str| {
        AddressObject::from_vcf(format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c\r\nFN:{vcf}\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    };

    assert!(matches!(
        shared::put_objects(
            &context.cal_store,
            &context.share_store,
            &read,
            vec![
                ("e".to_owned(), object("e", "SUMMARY:Changed\r\n")),
                ("n".to_owned(), object("n", "")),
            ],
            true,
        )
        .await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        shared::delete_object(
            &context.cal_store,
            &context.share_store,
            &read,
            "e",
            true,
            Preconditions::default(),
        )
        .await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        shared::put_address_object(
            &context.addr_store,
            &context.share_store,
            &book,
            "c",
            changed("Changed"),
            true,
            Preconditions::default(),
        )
        .await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        shared::delete_address_object(
            &context.addr_store,
            &context.share_store,
            &book,
            "c",
            true,
            Preconditions::default(),
        )
        .await,
        Err(Error::Forbidden)
    ));

    assert!(stored(&context, "e").await.contains("SUMMARY:Kept"));
    assert!(
        context
            .cal_store
            .get_object(OWNER, CAL, "n", true)
            .await
            .is_err()
    );
    assert!(
        AddressbookReadStore::get_object(&context.addr_store, OWNER, "book", "c", false)
            .await
            .unwrap()
            .get_vcf()
            .contains("FN:Kept")
    );
}

/// A path resolved before the owner changed the share writes nothing the share does not allow
/// now: the store checks the share again in the transaction of the write
#[rstest]
#[tokio::test]
async fn test_writes_check_the_share_they_go_through() {
    let context = setup().await;
    let shares = &context.share_store;
    owner_put(&context, "e", object("e", "SUMMARY:Kept\r\n")).await;
    let card = |name: &str| {
        AddressObject::from_vcf(format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c\r\nFN:{name}\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    };
    AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", "c", card("Kept"), true)
        .await
        .unwrap();
    // Resolved while the share still wrote
    let resolved = copy(Access::Write);
    let book = book_copy(Access::Write);
    let attempts = |context: TestStoreContext, resolved: Resolved, book: Resolved| async move {
        [
            shared::put_object(
                &context.cal_store,
                &context.share_store,
                &resolved,
                "e",
                object("e", "SUMMARY:Changed\r\n"),
                true,
                Preconditions::default(),
            )
            .await
            .map(drop),
            shared::put_objects(
                &context.cal_store,
                &context.share_store,
                &resolved,
                vec![("n".to_owned(), object("n", ""))],
                true,
            )
            .await,
            shared::delete_object(
                &context.cal_store,
                &context.share_store,
                &resolved,
                "e",
                true,
                Preconditions::default(),
            )
            .await,
            shared::put_address_object(
                &context.addr_store,
                &context.share_store,
                &book,
                "c",
                card("Changed"),
                true,
                Preconditions::default(),
            )
            .await
            .map(drop),
            shared::delete_address_object(
                &context.addr_store,
                &context.share_store,
                &book,
                "c",
                true,
                Preconditions::default(),
            )
            .await,
        ]
    };

    // Now read only
    shares
        .set_calendar_share_access(OWNER, CAL, SHAREE, Access::Read)
        .await
        .unwrap();
    shares
        .set_addressbook_share_access(OWNER, "book", SHAREE, Access::Read)
        .await
        .unwrap();
    for result in attempts(context.clone(), resolved.clone(), book.clone()).await {
        assert!(matches!(result, Err(Error::Forbidden)), "{result:?}");
    }
    // Now gone
    shares.unshare_calendar(OWNER, CAL, SHAREE).await.unwrap();
    shares
        .unshare_addressbook(OWNER, "book", SHAREE)
        .await
        .unwrap();
    for result in attempts(context.clone(), resolved, book).await {
        assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
    }
    // Another home than the share's never writes
    let in_owner_home = Resolved::for_tests(
        OWNER.to_owned(),
        CAL.to_owned(),
        ResolvedKind::Copy {
            access: Access::Write,
            policy: Policy::new(1, 0).unwrap(),
        },
    );
    let book_in_owner_home = Resolved::for_tests(
        OWNER.to_owned(),
        "book".to_owned(),
        ResolvedKind::Copy {
            access: Access::Write,
            policy: Policy::default(),
        },
    );
    for result in attempts(context.clone(), in_owner_home, book_in_owner_home).await {
        assert!(matches!(result, Err(Error::NotFound)), "{result:?}");
    }

    assert!(stored(&context, "e").await.contains("SUMMARY:Kept"));
    assert!(
        context
            .cal_store
            .get_object(OWNER, CAL, "n", true)
            .await
            .is_err()
    );
    assert!(
        AddressbookReadStore::get_object(&context.addr_store, OWNER, "book", "c", false)
            .await
            .unwrap()
            .get_vcf()
            .contains("FN:Kept")
    );
}

/// The conditions of a DELETE are checked in its transaction, on the sharee's view
#[rstest]
#[tokio::test]
async fn test_conditional_delete_through_a_share() {
    let context = setup().await;
    let resolved = copy(Access::Write);
    owner_put(
        &context,
        "e",
        object("e", &format!("SUMMARY:Old\r\n{ALARM}")),
    )
    .await;
    let old_view = shown_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        false,
    )
    .await
    .unwrap()
    .get_etag();
    owner_put(
        &context,
        "e",
        object("e", &format!("SUMMARY:New\r\n{ALARM}")),
    )
    .await;
    let delete = |etag: String| {
        let context = context.clone();
        let resolved = resolved.clone();
        async move {
            let if_match = if_match(&etag);
            shared::delete_object(
                &context.cal_store,
                &context.share_store,
                &resolved,
                "e",
                true,
                Preconditions {
                    if_match: Some(&if_match),
                    if_none_match: None,
                },
            )
            .await
        }
    };
    assert!(matches!(
        delete(old_view).await,
        Err(Error::PreconditionFailed)
    ));
    // The stored ETag (with the owner's alarm) is not the sharee's either
    let raw = context
        .cal_store
        .get_object(OWNER, CAL, "e", false)
        .await
        .unwrap()
        .get_etag();
    assert!(matches!(delete(raw).await, Err(Error::PreconditionFailed)));
    assert!(stored(&context, "e").await.contains("SUMMARY:New"));
    let any = IfNoneMatch::any();
    assert!(matches!(
        shared::delete_object(
            &context.cal_store,
            &context.share_store,
            &resolved,
            "e",
            true,
            Preconditions {
                if_match: None,
                if_none_match: Some(&any),
            },
        )
        .await,
        Err(Error::PreconditionFailed)
    ));
    let view = shown_object(
        &context.cal_store,
        &context.share_store,
        &resolved,
        "e",
        false,
    )
    .await
    .unwrap()
    .get_etag();
    delete(view).await.unwrap();
    assert!(
        context
            .cal_store
            .get_object(OWNER, CAL, "e", false)
            .await
            .is_err()
    );

    // Contacts
    let book = book_copy(Access::Write);
    let card = |name: &str| {
        AddressObject::from_vcf(format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c\r\nFN:{name}\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    };
    let old = card("Old");
    AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", "c", old.clone(), true)
        .await
        .unwrap();
    AddressbookWriteStore::put_object(&context.addr_store, OWNER, "book", "c", card("New"), true)
        .await
        .unwrap();
    let old_if_match = if_match(&old.get_etag());
    assert!(matches!(
        shared::delete_address_object(
            &context.addr_store,
            &context.share_store,
            &book,
            "c",
            true,
            Preconditions {
                if_match: Some(&old_if_match),
                if_none_match: None,
            },
        )
        .await,
        Err(Error::PreconditionFailed)
    ));
    assert!(
        AddressbookReadStore::get_object(&context.addr_store, OWNER, "book", "c", false)
            .await
            .is_ok()
    );
}

async fn synctoken(context: &TestStoreContext) -> i64 {
    context
        .cal_store
        .get_calendar(OWNER, CAL, false)
        .await
        .unwrap()
        .synctoken
}

/// Logged object ids since `token`, sorted
async fn logged_since(context: &TestStoreContext, token: i64) -> Vec<String> {
    let (changed, removed, _) = context
        .cal_store
        .sync_changes(OWNER, CAL, token)
        .await
        .unwrap();
    let mut ids: Vec<_> = changed
        .into_iter()
        .map(|(id, _)| id)
        .chain(removed)
        .collect();
    ids.sort_unstable();
    ids
}

#[rstest]
#[tokio::test]
async fn test_visibility_logs_only_changed_levels() {
    let context = setup().await;
    let shares = &context.share_store;
    owner_put(&context, "public", object("public", "CLASS:PUBLIC\r\n")).await;
    owner_put(&context, "plain", object("plain", "")).await;
    owner_put(&context, "private", object("private", "CLASS:PRIVATE\r\n")).await;
    owner_put(&context, "unknown", object("unknown", "CLASS:X-OTHER\r\n")).await;
    owner_put(
        &context,
        "confidential",
        object("confidential", "CLASS:CONFIDENTIAL\r\n"),
    )
    .await;
    owner_put(&context, "trashed", object("trashed", "CLASS:PRIVATE\r\n")).await;
    context
        .cal_store
        .delete_object(OWNER, CAL, "trashed", true)
        .await
        .unwrap();

    // The setup set (1, 0): the same again changes nothing
    let before = synctoken(&context).await;
    shares
        .set_visibility(OWNER, CAL, Policy::new(1, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(synctoken(&context).await, before);

    // Only PRIVATE changes: private and unknown classes, never the trash bin
    shares
        .set_visibility(OWNER, CAL, Policy::new(2, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(synctoken(&context).await, before + 2);
    assert_eq!(logged_since(&context, before).await, ["private", "unknown"]);

    // Only CONFIDENTIAL changes
    let before = synctoken(&context).await;
    shares
        .set_visibility(OWNER, CAL, Policy::new(2, 1).unwrap())
        .await
        .unwrap();
    assert_eq!(logged_since(&context, before).await, ["confidential"]);

    // A calendar without a setting: setting the default changes nothing
    context
        .cal_store
        .insert_calendar(Calendar {
            principal: OWNER.to_owned(),
            id: "fresh".to_owned(),
            meta: CalendarMetadata::default(),
            timezone_id: None,
            deleted_at: None,
            synctoken: 0,
            subscription_url: None,
            push_topic: "fresh-topic".to_owned(),
            components: vec![CalendarObjectType::Event],
        })
        .await
        .unwrap();
    context
        .cal_store
        .put_object(OWNER, "fresh", "p", object("p", "CLASS:PRIVATE\r\n"), true)
        .await
        .unwrap();
    let fresh = |context: TestStoreContext| async move {
        context
            .cal_store
            .get_calendar(OWNER, "fresh", false)
            .await
            .unwrap()
            .synctoken
    };
    let before = fresh(context.clone()).await;
    shares
        .set_visibility(OWNER, "fresh", Policy::default())
        .await
        .unwrap();
    assert_eq!(fresh(context.clone()).await, before);
}

/// A sharee whose share ends and is made again (with the same name) syncs with its old token
/// and learns what changed meanwhile, also through changes while nothing was shared
#[rstest]
#[tokio::test]
async fn test_visibility_change_while_unshared_reaches_the_old_token() {
    let context = setup().await;
    let shares = &context.share_store;
    shares
        .set_visibility(OWNER, CAL, Policy::new(4, 0).unwrap())
        .await
        .unwrap();
    owner_put(
        &context,
        "p",
        object("p", "CLASS:PRIVATE\r\nSUMMARY:Doctor\r\n"),
    )
    .await;
    let resolve = |context: TestStoreContext| async move {
        rustical_store::access::resolve_calendar(
            &context.share_store,
            &context.cal_store,
            SHAREE,
            "cal_shared_by_user",
            false,
        )
        .await
        .unwrap()
        .0
    };
    let resolved = resolve(context.clone()).await;
    let (_, changed, _, token) =
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, 0)
            .await
            .unwrap();
    assert!(
        changed
            .iter()
            .any(|(id, object)| id == "p" && object.get_ics().contains("Doctor"))
    );

    shares.unshare_calendar(OWNER, CAL, SHAREE).await.unwrap();
    shares
        .set_visibility(OWNER, CAL, Policy::new(0, 0).unwrap())
        .await
        .unwrap();
    let share = shares
        .share_calendar(OWNER, CAL, SHAREE, Access::Write, None)
        .await
        .unwrap();
    assert_eq!(share.name, "cal_shared_by_user");

    let resolved = resolve(context.clone()).await;
    let (_, changed, removed, _) =
        shared::sync_changes(&context.cal_store, &context.share_store, &resolved, token)
            .await
            .unwrap();
    assert!(changed.is_empty());
    assert_eq!(removed, ["p"]);
}
