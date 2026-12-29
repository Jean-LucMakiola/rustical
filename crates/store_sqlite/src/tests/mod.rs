use crate::{
    SqliteDavPushStore, addressbook_store::SqliteAddressbookStore,
    calendar_store::SqliteCalendarStore, create_db_pool, principal_store::SqlitePrincipalStore,
    share_store::SqliteShareStore,
};
use rstest::{fixture, rstest};
use rustical_store::auth::{AuthenticationProvider, Principal, PrincipalType};
use sqlx::SqlitePool;

mod addressbook_store;
mod calendar_store;
mod principal_store;

#[derive(Debug, Clone)]
pub struct TestStoreContext {
    pub db: SqlitePool,
    pub addr_store: SqliteAddressbookStore,
    pub cal_store: SqliteCalendarStore,
    pub principal_store: SqlitePrincipalStore,
    pub dav_push_store: SqliteDavPushStore,
    pub share_store: SqliteShareStore,
}

#[fixture]
pub async fn test_store_context() -> TestStoreContext {
    let (send_addr, _recv) = tokio::sync::mpsc::channel(1);
    let (send_cal, _recv) = tokio::sync::mpsc::channel(1);
    let (send_share, _recv) = tokio::sync::mpsc::channel(1);
    let db = create_db_pool(":memory:", true).await.unwrap();

    let principal_store = SqlitePrincipalStore::new(db.clone());
    // Populate with test data
    principal_store
        .insert_principal(
            Principal {
                id: "user".to_owned(),
                displayname: None,
                memberships: vec![],
                password: None,
                principal_type: PrincipalType::Individual,
                disabled: false,
            },
            false,
        )
        .await
        .unwrap();
    principal_store
        .add_app_token("user", "test".to_string(), "pass".to_string())
        .await
        .unwrap();

    TestStoreContext {
        db: db.clone(),
        addr_store: SqliteAddressbookStore::new(db.clone(), send_addr, false),
        cal_store: SqliteCalendarStore::new(db.clone(), send_cal, false),
        principal_store,
        dav_push_store: SqliteDavPushStore::new(db.clone()),
        share_store: SqliteShareStore::new(db, send_share),
    }
}

/// Of simultaneous attempts to create a principal one wins, the others change nothing
#[rstest]
#[tokio::test]
async fn test_concurrent_insert_principal(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let principal_store = context.await.principal_store;
    let insert = |n: usize| {
        let principal_store = principal_store.clone();
        async move {
            let principal = Principal {
                id: "new".to_owned(),
                displayname: Some(n.to_string()),
                principal_type: PrincipalType::Individual,
                password: None,
                memberships: vec![],
                disabled: false,
            };
            (n, principal_store.insert_principal(principal, false).await)
        }
    };
    let tasks: Vec<_> = (0..20).map(|n| tokio::spawn(insert(n))).collect();
    let mut created = vec![];
    for task in tasks {
        match task.await.unwrap() {
            (n, Ok(())) => created.push(n),
            (_, Err(rustical_store::Error::AlreadyExists)) => {}
            (_, Err(err)) => panic!("{err}"),
        }
    }
    assert_eq!(created.len(), 1);
    let principal = principal_store.get_principal("new").await.unwrap().unwrap();
    assert_eq!(principal.displayname, Some(created[0].to_string()));
}

/// Also birthday calendars, and nothing in the trash bin
#[rstest]
#[tokio::test]
async fn test_rename(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    use rustical_store::{
        AddressbookReadStore, AddressbookWriteStore, CalendarReadStore, CalendarWriteStore,
    };
    let TestStoreContext {
        db,
        addr_store,
        cal_store,
        ..
    } = context.await;
    sqlx::raw_sql(
        "INSERT INTO calendars (principal, id, push_topic, comp_event, comp_todo, comp_journal)
            VALUES ('user', 'cal', 'a', TRUE, FALSE, FALSE);
        INSERT INTO addressbooks (principal, id, push_topic) VALUES ('user', 'book', 'b');
        INSERT INTO birthday_calendars (principal, id, push_topic) VALUES ('user', 'book', 'c');",
    )
    .execute(&db)
    .await
    .unwrap();
    let birthdays = "_birthdays_book";
    let rename = async || {
        [
            cal_store.rename_calendar("user", "cal", "New").await,
            addr_store.rename_calendar("user", birthdays, "New").await,
            addr_store.rename_addressbook("user", "book", "New").await,
        ]
    };
    assert!(rename().await.iter().all(Result::is_ok));
    let names = [
        cal_store
            .get_calendar("user", "cal", false)
            .await
            .unwrap()
            .meta
            .displayname,
        addr_store
            .get_calendar("user", birthdays, false)
            .await
            .unwrap()
            .meta
            .displayname,
        addr_store
            .get_addressbook("user", "book", false)
            .await
            .unwrap()
            .displayname,
    ];
    assert_eq!(
        names,
        [const { Some("New") }; 3].map(|name| name.map(str::to_owned))
    );
    cal_store
        .delete_calendar("user", "cal", true)
        .await
        .unwrap();
    addr_store
        .delete_calendar("user", birthdays, true)
        .await
        .unwrap();
    addr_store
        .delete_addressbook("user", "book", true)
        .await
        .unwrap();
    for result in rename().await {
        assert!(matches!(result, Err(rustical_store::Error::NotFound)));
    }
}

#[rstest]
#[tokio::test]
async fn test_invalid_principal_id(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let principal_store = context.await.principal_store;

    assert!(
        matches!(
            principal_store
                .insert_principal(
                    Principal {
                        id: "group:nicegroup".to_owned(),
                        displayname: None,
                        principal_type: PrincipalType::Individual,
                        password: None,
                        memberships: vec![],
                        disabled: false,
                    },
                    false,
                )
                .await,
            Err(rustical_store::Error::InvalidPrincipalId)
        ),
        ": not allowed since it breaks basic auth"
    );

    assert!(
        matches!(
            principal_store
                .insert_principal(
                    Principal {
                        id: "nice$user".to_owned(),
                        displayname: None,
                        principal_type: PrincipalType::Individual,
                        password: None,
                        memberships: vec![],
                        disabled: false,
                    },
                    false,
                )
                .await,
            Err(rustical_store::Error::InvalidPrincipalId)
        ),
        ": not allowed since '$' symbol is reserved for principal impersonation"
    );
}
