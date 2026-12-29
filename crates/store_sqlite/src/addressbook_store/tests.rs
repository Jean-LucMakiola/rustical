use std::collections::HashSet;

use rstest::rstest;
use rustical_ical::AddressObject;
use rustical_store::{
    Access, Addressbook, AddressbookReadStore, AddressbookWriteStore, Preconditions, ShareStore,
};

use crate::tests::{TestStoreContext, test_store_context};

#[rstest]
#[tokio::test]
async fn test_sync_full(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let addr_store = context.await.addr_store;

    let principal = "user".to_string();
    let addr_id = "addr".to_string();

    let addressbook = Addressbook {
        id: addr_id.clone(),
        principal: principal.clone(),
        displayname: None,
        description: None,
        deleted_at: None,
        synctoken: 0,
        push_topic: "alskdj".to_string(),
    };
    addr_store.insert_addressbook(addressbook).await.unwrap();

    let object = AddressObject::example_minimal();
    let id1 = "53fe5a9f-df12-478c-9ed2-1a01d83e4975";
    let id2 = "d3008843-1204-4b7e-98b8-f038328431fe";
    let id3 = "688a2ebf-fe3b-40f1-a67b-1a137552a831";
    let id4 = "61022a0d-b478-4116-98bc-a06da19dc568";

    // A list of operations where objects get removed that never existed and objects get recreated
    // https://github.com/lennart-k/rustical/issues/251
    let operations = [
        (true, id1, 1),
        (true, id2, 2),
        (false, id1, 3),
        (true, id1, 4),
        (true, id3, 5),
        (false, id4, 6),
    ];

    for (add, id, synctoken_after) in operations {
        if add {
            addr_store
                .put_object(&principal, &addr_id, id, object.clone(), true)
                .await
                .unwrap();
        } else {
            addr_store
                .delete_object(&principal, &addr_id, id, false)
                .await
                .unwrap();
        }

        // Check that sync token gets incremented after every operation
        assert_eq!(
            addr_store
                .get_addressbook(&principal, &addr_id, false)
                .await
                .unwrap()
                .synctoken,
            synctoken_after
        );

        for synctoken in 0..=synctoken_after {
            let (added, removed, newtoken) = addr_store
                .sync_changes(&principal, &addr_id, synctoken)
                .await
                .unwrap();

            let total_ids: Vec<&str> = added
                .iter()
                .map(|(id, _)| id.as_str())
                .chain(removed.iter().map(String::as_str))
                .collect();
            let unique_ids: HashSet<&str> = total_ids.clone().into_iter().collect();
            assert_eq!(
                total_ids.len(),
                unique_ids.len(),
                "Entries must all be unique"
            );
            assert_eq!(
                newtoken, synctoken_after,
                "since we're not doing syncs in batches the new synctoken must match the collection's synctoken"
            );
        }
    }
}

#[rstest]
#[tokio::test]
async fn test_sync_squash_operations(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let addr_store = context.await.addr_store;

    let principal = "user".to_string();
    let addr_id = "addr".to_string();

    let addressbook = Addressbook {
        id: addr_id.clone(),
        principal: principal.clone(),
        displayname: None,
        description: None,
        deleted_at: None,
        synctoken: 0,
        push_topic: "alskdj".to_string(),
    };
    addr_store.insert_addressbook(addressbook).await.unwrap();

    let object = AddressObject::example_minimal();
    let id = "53fe5a9f-df12-478c-9ed2-1a01d83e4975".to_string();

    assert_eq!(
        (vec![], vec![], 0),
        addr_store
            .sync_changes(&principal, &addr_id, 0)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );

    addr_store
        .put_object(&principal, &addr_id, &id, object.clone(), true)
        .await
        .unwrap();

    assert_eq!(
        (vec![id.clone()], vec![], 1),
        addr_store
            .sync_changes(&principal, &addr_id, 0)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );

    addr_store
        .delete_object(&principal, &addr_id, &id, true)
        .await
        .unwrap();

    assert_eq!(
        (vec![], vec![id.clone()], 2),
        addr_store
            .sync_changes(&principal, &addr_id, 0)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );

    addr_store
        .put_object(&principal, &addr_id, &id, object.clone(), true)
        .await
        .unwrap();

    assert_eq!(
        (vec![id.clone()], vec![], 3),
        addr_store
            .sync_changes(&principal, &addr_id, 0)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );
}

#[rstest]
#[tokio::test]
async fn test_sync_no_changes_token(
    #[from(test_store_context)]
    #[future]
    context: TestStoreContext,
) {
    let addr_store = context.await.addr_store;

    let principal = "user".to_string();
    let addr_id = "addr".to_string();

    let addressbook = Addressbook {
        id: addr_id.clone(),
        principal: principal.clone(),
        displayname: None,
        description: None,
        deleted_at: None,
        synctoken: 0,
        push_topic: "alskdj".to_string(),
    };
    addr_store.insert_addressbook(addressbook).await.unwrap();

    let object = AddressObject::example_minimal();
    let id = "53fe5a9f-df12-478c-9ed2-1a01d83e4975".to_string();

    assert_eq!(
        (vec![], vec![], 0),
        addr_store
            .sync_changes(&principal, &addr_id, 0)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );

    addr_store
        .put_object(&principal, &addr_id, &id, object.clone(), true)
        .await
        .unwrap();

    assert_eq!(
        (vec![id.clone()], vec![], 1),
        addr_store
            .sync_changes(&principal, &addr_id, 0)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );

    assert_eq!(
        (vec![], vec![], 1),
        addr_store
            .sync_changes(&principal, &addr_id, 1)
            .await
            .map(|(added, deleted, token)| (
                added.into_iter().map(|(id, _)| id).collect(),
                deleted,
                token
            ))
            .unwrap(),
    );
}

/// Contacts from before the column `uid` get it at the next start, also more than one part of them
#[tokio::test]
async fn test_fill_uids() {
    let context = test_store_context().await;
    let store = &context.addr_store;
    let addressbook = Addressbook {
        id: "addr".to_owned(),
        principal: "user".to_owned(),
        displayname: None,
        description: None,
        deleted_at: None,
        synctoken: 0,
        push_topic: "topic".to_owned(),
    };
    store.insert_addressbook(addressbook).await.unwrap();
    let card = |uid: &str| format!("BEGIN:VCARD\r\nVERSION:3.0\r\n{uid}FN:x\r\nEND:VCARD\r\n");
    let mut expected = vec![];
    for (id, vcf, uid) in [
        ("broken", "nothing".to_owned(), ""),
        ("empty", card("UID:\r\n"), ""),
        ("folded", card("UID:a\r\n b-c\r\n"), "ab-c"),
        ("none", card(""), ""),
    ] {
        expected.push((id.to_owned(), vcf, uid.to_owned()));
    }
    for n in 0..1100 {
        let (id, uid) = (format!("u{n:04}"), format!("uid-{n}"));
        expected.push((id, card(&format!("UID:{uid}\r\n")), uid));
    }
    for (id, vcf, _) in &expected {
        sqlx::query("INSERT INTO addressobjects (principal, addressbook_id, id, vcf) VALUES ('user', 'addr', ?, ?)")
            .bind(id)
            .bind(vcf)
            .execute(&context.db)
            .await
            .unwrap();
    }
    // One that is known is not read again
    sqlx::query("UPDATE addressobjects SET uid = 'known' WHERE id = 'u0001'")
        .execute(&context.db)
        .await
        .unwrap();
    expected[5].2 = "known".to_owned();

    store.fill_uids().await.unwrap();

    let sql = "SELECT id, vcf, uid FROM addressobjects ORDER BY id";
    let stored: Vec<(String, String, String)> =
        sqlx::query_as(sql).fetch_all(&context.db).await.unwrap();
    assert_eq!(stored.len(), expected.len());
    for (stored, expected) in stored.into_iter().zip(expected) {
        assert_eq!(stored, expected);
    }
}

/// All ways to write a contact store its UID
#[tokio::test]
async fn test_uid_is_stored() {
    let context = test_store_context().await;
    let store = &context.addr_store;
    let addressbook = Addressbook {
        id: "addr".to_owned(),
        principal: "user".to_owned(),
        displayname: None,
        description: None,
        deleted_at: None,
        synctoken: 0,
        push_topic: "topic".to_owned(),
    };
    store.insert_addressbook(addressbook.clone()).await.unwrap();
    let card = |uid: &str| {
        let vcf = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:x\r\nEND:VCARD\r\n");
        AddressObject::from_vcf(vcf).unwrap()
    };
    sqlx::query("INSERT INTO principals (id, principal_type) VALUES ('bob', 'INDIVIDUAL')")
        .execute(&context.db)
        .await
        .unwrap();
    let shares = &context.share_store;
    shares
        .share_addressbook("user", "addr", "bob", Access::Write, None)
        .await
        .unwrap();
    let uid = async |id: &str| -> Option<String> {
        sqlx::query_scalar("SELECT uid FROM addressobjects WHERE id = ?")
            .bind(id)
            .fetch_one(&context.db)
            .await
            .unwrap()
    };
    let put = async |id: &str, object, overwrite| {
        AddressbookWriteStore::put_object(store, "user", "addr", id, object, overwrite)
            .await
            .unwrap();
    };
    let sharee_put = async |id: &str, object| {
        let conditions = Preconditions::default();
        shares
            .put_copy_address_object("user", "addr", "bob", id, object, conditions)
            .await
            .unwrap();
    };
    put("a", card("1"), false).await;
    assert_eq!(uid("a").await.unwrap(), "1");
    put("a", card("2"), true).await;
    assert_eq!(uid("a").await.unwrap(), "2");
    sharee_put("a", card("3")).await;
    assert_eq!(uid("a").await.unwrap(), "3");
    sharee_put("b", card("4")).await;
    assert_eq!(uid("b").await.unwrap(), "4");
    let import = vec![("c".to_owned(), card("5"))];
    store
        .import_addressbook(addressbook, import, true)
        .await
        .unwrap();
    assert_eq!(uid("c").await.unwrap(), "5");
}
