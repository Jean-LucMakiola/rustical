use super::{MoveError, MoveOutcome, PRINCIPAL_COLUMNS, PrincipalMove, move_principals};
use crate::{
    principal_store::SqlitePrincipalStore,
    tests::{TestStoreContext, test_store_context},
};
use rstest::rstest;
use rustical_store::{
    Error,
    auth::{AuthenticationProvider, Principal, PrincipalType},
};
use sqlx::{AssertSqlSafe, SqlitePool};
use std::collections::{BTreeMap, BTreeSet};

/// Every other column. A new one belongs here only if it can never hold the id of a principal.
/// Otherwise it belongs into `PRINCIPAL_COLUMNS`, or moved principals lose what it says.
const OTHER_COLUMNS: &[(&str, &[&str])] = &[
    (
        "principals",
        &["displayname", "principal_type", "password_hash", "disabled"],
    ),
    // `alias`: the ids from before
    ("principal_aliases", &["alias", "created_at"]),
    (
        "app_tokens",
        &["id", "token", "displayname", "created_at", "last_used"],
    ),
    (
        "calendars",
        &[
            "id",
            "synctoken",
            "displayname",
            "description",
            "order",
            "color",
            "timezone_id",
            "deleted_at",
            "subscription_url",
            "push_topic",
            "comp_event",
            "comp_todo",
            "comp_journal",
        ],
    ),
    (
        "calendarobjects",
        &[
            "cal_id",
            "id",
            "uid",
            "ics",
            "updated_at",
            "deleted_at",
            "first_occurence",
            "last_occurence",
            "etag",
            "object_type",
        ],
    ),
    (
        "calendarobjectchangelog",
        &[
            "cal_id",
            "object_id",
            "operation",
            "synctoken",
            "created_at",
        ],
    ),
    (
        "addressbooks",
        &[
            "id",
            "synctoken",
            "displayname",
            "description",
            "deleted_at",
            "push_topic",
        ],
    ),
    (
        "addressobjects",
        &["addressbook_id", "id", "vcf", "updated_at", "deleted_at"],
    ),
    (
        "addressobjectchangelog",
        &[
            "addressbook_id",
            "object_id",
            "operation",
            "synctoken",
            "created_at",
        ],
    ),
    (
        "birthday_calendars",
        &[
            "id",
            "displayname",
            "description",
            "order",
            "color",
            "timezone_id",
            "deleted_at",
            "push_topic",
        ],
    ),
    // `name`: a part of the address in the sharee's home. It can contain the id the owner had when
    // the share began, and stays the same because devices have it saved
    (
        "calendar_shares",
        &[
            "cal_id",
            "name",
            "access",
            "displayname",
            "color",
            "order",
            "created_at",
        ],
    ),
    (
        "addressbook_shares",
        &[
            "addressbook_id",
            "name",
            "access",
            "displayname",
            "color",
            "created_at",
        ],
    ),
    (
        "calendar_visibility",
        &["cal_id", "private", "confidential"],
    ),
    (
        "calendar_object_sharees",
        &["cal_id", "object_id", "uid", "alarms", "trashed_at"],
    ),
    ("calendar_object_authors", &["cal_id", "object_id", "uid"]),
    (
        "addressbook_object_sharees",
        &["addressbook_id", "object_id", "trashed_at"],
    ),
    ("principal_emails", &["email"]),
    // By the push topic of the collection, not by principal
    (
        "davpush_subscriptions",
        &[
            "id",
            "topic",
            "expiration",
            "push_resource",
            "public_key",
            "public_key_type",
            "auth_secret",
        ],
    ),
    ("davpush_vapid_key", &["id", "vapid_key"]),
];

async fn columns(db: &SqlitePool) -> BTreeSet<(String, String)> {
    sqlx::query_as(
        "SELECT tables.name, columns.name
            FROM sqlite_master AS tables, pragma_table_xinfo(tables.name) AS columns
            WHERE tables.type = 'table' AND tables.name NOT LIKE 'sqlite_%'
            AND tables.name != '_sqlx_migrations'",
    )
    .fetch_all(db)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

#[rstest]
#[tokio::test]
async fn test_every_column_is_known(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let db = context.await.db;
    let mut known: BTreeSet<_> = PRINCIPAL_COLUMNS
        .iter()
        .map(|(table, column, _)| ((*table).to_owned(), (*column).to_owned()))
        .collect();
    known.insert(("principals".to_owned(), "id".to_owned()));
    for (table, columns) in OTHER_COLUMNS {
        for column in *columns {
            let new = known.insert(((*table).to_owned(), (*column).to_owned()));
            assert!(new, "{table}.{column} is there twice");
        }
    }
    let actual = columns(&db).await;
    let unknown: Vec<_> = actual.difference(&known).collect();
    assert!(
        unknown.is_empty(),
        "Do these hold the ids of principals? Yes: PRINCIPAL_COLUMNS, no: OTHER_COLUMNS. {unknown:?}"
    );
    let gone: Vec<_> = known.difference(&actual).collect();
    assert!(gone.is_empty(), "{gone:?}");

    // What the database itself says
    let references: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT tables.name, keys."from"
            FROM sqlite_master AS tables, pragma_foreign_key_list(tables.name) AS keys
            WHERE tables.type = 'table' AND keys."table" = 'principals'"#,
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert!(references.len() > 5);
    for (table, column) in references {
        assert!(
            PRINCIPAL_COLUMNS
                .iter()
                .any(|(t, c, _)| (*t, *c) == (&table, &column)),
            "{table}.{column}"
        );
    }
}

/// `anna`, `ben` and the group `team`, each with something in every table
async fn fill(db: &SqlitePool) {
    let mut sql = String::from(
        "BEGIN; PRAGMA defer_foreign_keys = ON;
        INSERT INTO principals (id, principal_type) VALUES ('team', 'GROUP');
        INSERT INTO davpush_subscriptions VALUES
            ('s', 'anna-cal', '2100-01-01', 'https://push', 'k', 'p256dh', 'a');",
    );
    for (me, you) in [("anna", "ben"), ("ben", "anna")] {
        sql += &format!(
            "INSERT INTO principals (id, principal_type) VALUES ('{me}', 'INDIVIDUAL');
            INSERT INTO principal_emails VALUES ('{me}', '{me}@example.org');
            INSERT INTO app_tokens (id, principal, token, displayname)
                VALUES ('{me}-token', '{me}', 'hash', 'phone');
            INSERT INTO memberships VALUES ('{me}', 'team'), ('{me}', '{you}');
            INSERT INTO calendars (principal, id, synctoken, displayname, color, push_topic,
                comp_event, comp_todo, comp_journal, deleted_at) VALUES
                ('{me}', 'cal', 7, 'Cal', '#f00', '{me}-cal', 1, 1, 0, NULL),
                ('{me}', 'gone', 3, 'Gone', NULL, '{me}-gone', 1, 1, 0, '2026-01-01');
            INSERT INTO calendarobjects (principal, cal_id, id, uid, ics, object_type, deleted_at)
                VALUES ('{me}', 'cal', 'a', 'a', '{me}', 0, NULL),
                ('{me}', 'cal', 'b', 'b', '{me}', 1, '2026-01-01');
            INSERT INTO calendarobjectchangelog (principal, cal_id, object_id, operation, synctoken)
                VALUES ('{me}', 'cal', 'a', 0, 6), ('{me}', 'cal', 'b', 1, 7);
            INSERT INTO addressbooks (principal, id, synctoken, push_topic)
                VALUES ('{me}', 'book', 5, '{me}-book');
            INSERT INTO addressobjects (principal, addressbook_id, id, vcf)
                VALUES ('{me}', 'book', 'c', 'vcf');
            INSERT INTO addressobjectchangelog
                (principal, addressbook_id, object_id, operation, synctoken)
                VALUES ('{me}', 'book', 'c', 0, 5);
            INSERT INTO birthday_calendars (principal, id, color, push_topic)
                VALUES ('{me}', 'book', '#0f0', '{me}-birthdays');
            INSERT INTO calendar_shares
                (owner, cal_id, sharee, name, access, displayname, created_by)
                VALUES ('{me}', 'cal', '{you}', 'cal_shared_by_{me}', 'write', 'Mine', '{me}');
            INSERT INTO addressbook_shares
                (owner, addressbook_id, sharee, name, access, created_by)
                VALUES ('{me}', 'book', '{you}', 'book_shared_by_{me}', 'write', '{me}');
            INSERT INTO calendar_visibility VALUES ('{me}', 'cal', 2, 1);
            INSERT INTO calendar_object_sharees
                (owner, cal_id, object_id, sharee, uid, alarms, trashed_at)
                VALUES ('{me}', 'cal', 'b', '{you}', 'b', 'alarms', '2026-01-01');
            INSERT INTO calendar_object_authors (owner, cal_id, object_id, uid, author)
                VALUES ('{me}', 'cal', 'a', 'a', '{you}');
            INSERT INTO addressbook_object_sharees
                (owner, addressbook_id, object_id, sharee, trashed_at)
                VALUES ('{me}', 'book', 'c', '{you}', '2026-01-01');
            INSERT INTO principal_aliases (alias, principal) VALUES ('{me}-before', '{me}');"
        );
    }
    sql += "COMMIT;";
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(db).await.unwrap();
}

type Dump = BTreeMap<String, Vec<String>>;

/// All rows of all tables. With `rename`, as they have to be after moving the first to the second
async fn dump(db: &SqlitePool, rename: Option<(&str, &str)>) -> Dump {
    let mut tables: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (table, column) in columns(db).await {
        tables.entry(table).or_default().push(column);
    }
    let mut dump = Dump::new();
    for (table, columns) in tables {
        let is_id = |column: &str| {
            (table == "principals" && column == "id")
                || PRINCIPAL_COLUMNS
                    .iter()
                    .any(|(t, c, _)| *t == table && *c == column)
        };
        let columns: Vec<_> = columns
            .iter()
            .map(|column| match rename {
                Some((from, to)) if is_id(column) => {
                    format!(r#"quote(iif("{column}" = '{from}', '{to}', "{column}"))"#)
                }
                _ => format!(r#"quote("{column}")"#),
            })
            .collect();
        let sql = format!(r#"SELECT {} FROM "{table}""#, columns.join(" || ',' || "));
        let mut rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_all(db)
            .await
            .unwrap();
        rows.sort();
        dump.insert(table, rows);
    }
    dump
}

fn moves(list: &[(&str, &str)]) -> Vec<PrincipalMove> {
    list.iter()
        .map(|(from, to)| PrincipalMove {
            from: (*from).to_owned(),
            to: (*to).to_owned(),
        })
        .collect()
}

async fn problems(db: &SqlitePool, list: &[(&str, &str)]) -> Vec<String> {
    let before = dump(db, None).await;
    let result = move_principals(db, &moves(list), false).await;
    assert_eq!(before, dump(db, None).await, "refused, but changed");
    match result {
        Err(MoveError::Refused(problems)) => problems,
        result => panic!("{list:?}: {result:?}"),
    }
}

async fn foreign_keys_hold(db: &SqlitePool) {
    let broken = sqlx::query("PRAGMA foreign_key_check")
        .fetch_all(db)
        .await
        .unwrap();
    assert!(broken.is_empty());
}

fn principal(id: &str) -> Principal {
    Principal {
        id: id.to_owned(),
        displayname: None,
        principal_type: PrincipalType::Individual,
        password: None,
        memberships: vec![],
        disabled: false,
    }
}

/// Everything has the new id, and nothing else is different
#[rstest]
#[tokio::test]
async fn test_everything_goes_along(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let db = context.await.db;
    fill(&db).await;
    for (table, column, _) in PRINCIPAL_COLUMNS {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            r#"SELECT COUNT(*) FROM "{table}" WHERE "{column}" = 'anna'"#
        )))
        .fetch_one(&db)
        .await
        .unwrap();
        assert!(
            count > 0 || (*table, *column) == ("memberships", "member_of"),
            "{table}.{column} is not tested"
        );
    }
    let before = dump(&db, None).await;
    let mut expected = dump(&db, Some(("anna", "1"))).await;

    let outcome = move_principals(&db, &moves(&[("anna", "1")]), true)
        .await
        .unwrap();
    assert_eq!(before, dump(&db, None).await, "a dry run changed something");
    let moved = move_principals(&db, &moves(&[("anna", "1")]), false)
        .await
        .unwrap();
    assert_eq!(outcome, moved, "a dry run says something else");
    let MoveOutcome::Moved { replaced, content } = &moved[0] else {
        panic!("{moved:?}");
    };
    assert!(!replaced);
    assert_eq!(content["calendars"], 2);
    assert_eq!(content["events and tasks"], 2);
    assert_eq!(content["shares given"], 2);
    assert_eq!(content["shares received"], 2);

    let mut after = dump(&db, None).await;
    // The two things that are new: the alias, and a name instead of none
    let aliases = after.get_mut("principal_aliases").unwrap();
    let position = aliases.iter().position(|row| row.contains("'anna'"));
    assert!(aliases.remove(position.unwrap()).contains("'1'"));
    for row in expected.get_mut("principals").unwrap() {
        if row.contains("'1'") {
            *row = row.replacen("NULL", "'anna'", 1);
        }
    }
    assert_eq!(expected, after);
    foreign_keys_hold(&db).await;
}

/// All at once, although they share with each other. Then again, and back
#[rstest]
#[tokio::test]
async fn test_list_again_and_back(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let TestStoreContext {
        db,
        principal_store,
        ..
    } = context.await;
    fill(&db).await;
    let list = [("anna", "1"), ("ben", "2")];
    let before = dump(&db, None).await;
    move_principals(&db, &moves(&list), false).await.unwrap();
    let after = dump(&db, None).await;
    foreign_keys_hold(&db).await;
    for (alias, id) in [
        ("anna", "1"),
        ("anna-before", "1"),
        ("ben", "2"),
        ("ben-before", "2"),
    ] {
        let found = principal_store.get_principal_of_alias(alias).await.unwrap();
        assert_eq!(found.as_deref(), Some(id));
    }

    let again = move_principals(&db, &moves(&list), false).await.unwrap();
    assert_eq!(again, [MoveOutcome::MovedBefore, MoveOutcome::MovedBefore]);
    assert_eq!(after, dump(&db, None).await);

    // One that is new and one that was moved before
    move_principals(&db, &moves(&[("ben", "2"), ("user", "3")]), false)
        .await
        .unwrap();

    move_principals(&db, &moves(&[("1", "anna"), ("2", "ben")]), false)
        .await
        .unwrap();
    foreign_keys_hold(&db).await;
    let back = dump(&db, None).await;
    for (table, rows) in before {
        // The names stay, and the numbers are aliases now. `user` is not back
        if !matches!(
            table.as_str(),
            "principals" | "principal_aliases" | "app_tokens"
        ) {
            assert_eq!(rows, back[&table], "{table}");
        }
    }
    let found = principal_store.get_principal_of_alias("1").await.unwrap();
    assert_eq!(found.as_deref(), Some("anna"));
    let found = principal_store.get_principal_of_alias("anna").await;
    assert_eq!(found.unwrap(), None);
}

#[rstest]
#[tokio::test]
async fn test_refused_as_a_whole(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let db = context.await.db;
    fill(&db).await;
    let refused = problems(&db, &[("user", "9"), ("nobody", "1"), ("anna", "ben")]).await;
    assert_eq!(refused.len(), 2, "all reasons at once: {refused:?}");
    assert_eq!(refused[0], r#""nobody" does not exist"#);
    assert!(refused[1].contains("exists and is not empty"));
    assert!(refused[1].contains("calendars: 2"), "{refused:?}");

    for list in [
        &[("anna", "1"), ("ben", "1")][..],
        &[("anna", "1"), ("anna", "2")],
        &[("anna", "1"), ("anna", "1")],
        // Swapping and chains
        &[("anna", "ben"), ("ben", "anna")],
        &[("anna", "1"), ("1", "2")],
        &[("anna", "anna")],
        // Somebody else had it before
        &[("anna", "ben-before")],
        // Moved already, but not there
        &[("anna-before", "1")],
        &[("anna", "")],
        &[("anna", " 1")],
        &[("anna", "a:b")],
        &[("anna", "a$b")],
        &[("anna", "a/b")],
        &[("anna", "..")],
        &[("anna", "a\nb")],
    ] {
        problems(&db, list).await;
    }
    problems(&db, &[("anna", &"1".repeat(256))]).await;
}

/// Any single thing makes a principal not empty
#[rstest]
#[case("INSERT INTO app_tokens (id, principal, token, displayname) VALUES ('t', '1', 'x', 'x')")]
#[case("UPDATE principals SET password_hash = 'x' WHERE id = '1'")]
#[case("INSERT INTO memberships VALUES ('user', '1')")]
#[case("INSERT INTO principal_aliases (alias, principal) VALUES ('one', '1')")]
#[case(
    "INSERT INTO addressbooks (principal, id, push_topic, deleted_at)
        VALUES ('1', 'x', 'x', '2026-01-01')"
)]
#[case(
    "INSERT INTO calendar_shares (owner, cal_id, sharee, name, access)
        VALUES ('anna', 'cal', '1', 'x', 'read')"
)]
#[tokio::test]
async fn test_target_with_content(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
    #[case] content: &'static str,
) {
    let TestStoreContext {
        db,
        principal_store,
        ..
    } = context.await;
    fill(&db).await;
    principal_store
        .insert_principal(principal("1"), false)
        .await
        .unwrap();
    sqlx::raw_sql(content).execute(&db).await.unwrap();
    let refused = problems(&db, &[("anna", "1")]).await;
    assert!(refused[0].contains("not empty"), "{refused:?}");
}

/// One that signed in with the new id before the move
#[rstest]
#[tokio::test]
async fn test_target_is_empty(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let TestStoreContext {
        db,
        principal_store,
        ..
    } = context.await;
    fill(&db).await;
    sqlx::raw_sql(
        "INSERT INTO principals (id, principal_type, displayname, disabled)
            VALUES ('1', 'INDIVIDUAL', 'Anna B.', TRUE), ('2', 'INDIVIDUAL', NULL, FALSE);
        INSERT INTO principals (id, principal_type) VALUES ('new-team', 'GROUP');
        INSERT INTO memberships VALUES
            ('1', 'team'), ('1', 'new-team'), ('1', 'anna'), ('2', 'new-team');
        INSERT INTO principal_emails VALUES ('1', 'new@example.org');",
    )
    .execute(&db)
    .await
    .unwrap();
    let outcomes = move_principals(&db, &moves(&[("anna", "1"), ("ben", "2")]), false)
        .await
        .unwrap();
    for outcome in outcomes {
        assert!(matches!(outcome, MoveOutcome::Moved { replaced: true, .. }));
    }
    let anna = principal_store.get_principal("1").await.unwrap().unwrap();
    assert_eq!(anna.displayname.as_deref(), Some("Anna B."));
    assert!(anna.disabled, "it was disabled for a reason");
    let ben = principal_store.get_principal("2").await.unwrap().unwrap();
    assert_eq!(ben.displayname.as_deref(), Some("ben"));
    assert!(!ben.disabled);
    let emails: Vec<(String, String)> =
        sqlx::query_as("SELECT principal, email FROM principal_emails ORDER BY principal")
            .fetch_all(&db)
            .await
            .unwrap();
    let expected = [("1", "new@example.org"), ("2", "ben@example.org")];
    assert_eq!(emails, expected.map(|(id, m)| (id.into(), m.into())));
    // What the identity provider has assigned already
    let memberships: Vec<(String, String)> =
        sqlx::query_as("SELECT principal, member_of FROM memberships ORDER BY 1, 2")
            .fetch_all(&db)
            .await
            .unwrap();
    let expected = [
        ("1", "2"),
        ("1", "new-team"),
        ("1", "team"),
        ("2", "1"),
        ("2", "new-team"),
        ("2", "team"),
    ];
    assert_eq!(
        memberships,
        expected.map(|(id, group)| (id.into(), group.into()))
    );
    foreign_keys_hold(&db).await;
}

/// An alias and an id are never the same, or it would lead to somebody else
#[rstest]
#[tokio::test]
async fn test_nobody_gets_an_alias_as_id(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let TestStoreContext {
        db,
        principal_store,
        ..
    } = context.await;
    fill(&db).await;
    move_principals(&db, &moves(&[("anna", "1")]), false)
        .await
        .unwrap();
    for overwrite in [false, true] {
        assert!(matches!(
            principal_store
                .insert_principal(principal("anna"), overwrite)
                .await,
            Err(Error::PrincipalIdIsAlias)
        ));
    }
    for sql in [
        "UPDATE principals SET id = 'anna' WHERE id = 'user'",
        "INSERT INTO principal_aliases (alias, principal) VALUES ('user', '1')",
        "UPDATE principal_aliases SET alias = 'user' WHERE alias = 'anna'",
    ] {
        assert!(sqlx::raw_sql(sql).execute(&db).await.is_err(), "{sql}");
    }

    // An alias ends with its principal, or alone
    principal_store.remove_alias("anna").await.unwrap();
    assert!(matches!(
        principal_store.remove_alias("anna").await,
        Err(Error::NotFound)
    ));
    principal_store
        .insert_principal(principal("anna"), false)
        .await
        .unwrap();
    principal_store
        .remove_principal_and_collections("1")
        .await
        .unwrap();
    let aliases = principal_store.get_aliases().await.unwrap();
    assert_eq!(aliases, [("ben-before".to_owned(), "ben".to_owned())]);
}

/// Token checks are not cached under the old id
#[rstest]
#[tokio::test]
async fn test_app_token_after_the_move(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let TestStoreContext {
        db,
        principal_store,
        ..
    } = context.await;
    let valid = async |store: &SqlitePrincipalStore, id: &str| {
        let user = store.validate_app_token(id, "pass").await.unwrap();
        user.map(|user| user.id)
    };
    assert_eq!(valid(&principal_store, "user").await.unwrap(), "user");
    move_principals(&db, &moves(&[("user", "1")]), false)
        .await
        .unwrap();
    assert_eq!(valid(&principal_store, "1").await.unwrap(), "1");
    assert_eq!(valid(&principal_store, "user").await, None);
}

/// A database of an older version is brought up to date by the move, and left alone without one
#[tokio::test]
async fn test_database_of_an_older_version() {
    let all = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let older = std::env::temp_dir().join(format!("rustical-older-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&older).unwrap();
    for entry in std::fs::read_dir(&all).unwrap() {
        let name = entry.unwrap().file_name();
        // What runs in production: no disabled principals, no aliases
        if name.to_string_lossy().as_ref() < "20261229" {
            std::fs::copy(all.join(&name), older.join(&name)).unwrap();
        }
    }
    let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
    let migrator = sqlx::migrate::Migrator::new(older.as_path()).await.unwrap();
    std::fs::remove_dir_all(&older).unwrap();
    migrator.run(&db).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO principals (id, principal_type) VALUES ('anna', 'INDIVIDUAL');
        INSERT INTO calendars (principal, id, push_topic, comp_event, comp_todo, comp_journal)
            VALUES ('anna', 'cal', 'a', TRUE, FALSE, FALSE);",
    )
    .execute(&db)
    .await
    .unwrap();
    let before = (columns(&db).await, dump(&db, None).await);

    let anna = moves(&[("anna", "1")]);
    problems(&db, &[("anna", "")]).await;
    move_principals(&db, &anna, true).await.unwrap();
    assert_eq!(before, (columns(&db).await, dump(&db, None).await));

    move_principals(&db, &anna, false).await.unwrap();
    let store = SqlitePrincipalStore::new(db.clone());
    let anna = store.get_principal("1").await.unwrap().unwrap();
    assert!(!anna.disabled);
    // Nothing left to do for the server
    let after = columns(&db).await;
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    assert_eq!(after, columns(&db).await);
}
