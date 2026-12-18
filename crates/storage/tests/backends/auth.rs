//! Shared auth: the public key and revocations.

use apollo_domain::Revocation;
use apollo_storage::SharedKey;

use super::{Raw, on_every_backend};

#[tokio::test]
async fn instances_publishing_on_a_new_database_are_all_told_the_one_key_stored() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        assert_eq!(store.auth_key().await.unwrap(), None, "{}", backend.name);
        let keys: Vec<String> = (0..8).map(|i| format!("k4.public.key{i}")).collect();
        let (a, b, c, d) = tokio::join!(
            store.publish_auth_key(&keys[0], "n0"),
            store.publish_auth_key(&keys[1], "n1"),
            store.publish_auth_key(&keys[2], "n2"),
            store.publish_auth_key(&keys[3], "n3"),
        );
        let (e, f, g, h) = tokio::join!(
            store.publish_auth_key(&keys[4], "n4"),
            store.publish_auth_key(&keys[5], "n5"),
            store.publish_auth_key(&keys[6], "n6"),
            store.publish_auth_key(&keys[7], "n7"),
        );
        let told: Vec<_> = [a, b, c, d, e, f, g, h]
            .into_iter()
            .map(|r| r.unwrap())
            .collect();
        let stored = store.auth_key().await.unwrap().unwrap();
        assert!(
            told.iter().all(|k| *k == stored),
            "{}: {told:?} vs {stored:?}",
            backend.name
        );
        let i = keys.iter().position(|k| *k == stored.public_key).unwrap();
        assert_eq!(stored.node.as_deref(), Some(format!("n{i}").as_str()));
    })
    .await;
}

#[tokio::test]
async fn publishing_again_keeps_the_stored_key_and_replacing_rotates_it() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        let first = store
            .publish_auth_key("k4.public.first", "a")
            .await
            .unwrap();
        assert_eq!(
            first,
            SharedKey {
                public_key: "k4.public.first".into(),
                node: Some("a".into()),
            },
            "{}",
            backend.name
        );
        let other = store
            .publish_auth_key("k4.public.other", "x")
            .await
            .unwrap();
        assert_eq!(other, first, "{}", backend.name);
        assert_eq!(store.auth_key().await.unwrap(), Some(first));
        store
            .replace_auth_key("k4.public.rotated", "r")
            .await
            .unwrap();
        let rotated = SharedKey {
            public_key: "k4.public.rotated".into(),
            node: Some("r".into()),
        };
        assert_eq!(store.auth_key().await.unwrap(), Some(rotated.clone()));
        // Publishing after a rotation keeps the rotated key.
        assert_eq!(
            store.publish_auth_key("k4.public.late", "l").await.unwrap(),
            rotated,
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn replacing_the_key_on_a_new_database_stores_it() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        store.replace_auth_key("k4.public.new", "n").await.unwrap();
        assert_eq!(
            store.auth_key().await.unwrap(),
            Some(SharedKey {
                public_key: "k4.public.new".into(),
                node: Some("n".into()),
            }),
            "{}",
            backend.name
        );
    })
    .await;
}

#[tokio::test]
async fn revocations_are_stored_once_each_however_often_revoked() {
    on_every_backend(|backend| async move {
        let store = &*backend.store;
        assert!(store.revocations().await.unwrap().is_empty());
        let id = Revocation::Id("jti-1".into());
        let subject = Revocation::Subject("bob".into());
        for _ in 0..2 {
            store.add_revocation(&id).await.unwrap();
            store.add_revocation(&subject).await.unwrap();
        }
        let mut listed = store.revocations().await.unwrap();
        listed.sort_by_key(std::string::ToString::to_string);
        assert_eq!(listed, [id.clone(), subject.clone()], "{}", backend.name);
        // An id and a subject with the same value are two entries.
        store
            .add_revocation(&Revocation::Subject("jti-1".into()))
            .await
            .unwrap();
        assert_eq!(store.revocations().await.unwrap().len(), 3);
        assert!(store.remove_revocation(&id).await.unwrap());
        assert!(!store.remove_revocation(&id).await.unwrap());
        let left = store.revocations().await.unwrap();
        assert_eq!(left.len(), 2, "{}", backend.name);
        assert!(!left.contains(&id));
        assert!(left.contains(&Revocation::Subject("jti-1".into())));
    })
    .await;
}

#[tokio::test]
async fn surreal_revocation_rows_of_the_wrong_shape_are_left_out() {
    on_every_backend(|backend| async move {
        let Raw::Surreal { client, .. } = &backend.raw else {
            return;
        };
        let store = &*backend.store;
        store
            .add_revocation(&Revocation::Id("jti-1".into()))
            .await
            .unwrap();
        client
            .query(
                "CREATE revocation:['id', 'bad'] CONTENT { kind: 'id', value: 42 };
                 CREATE revocation:['scope', 'x'] CONTENT { kind: 'scope', value: 'x' };",
            )
            .await
            .and_then(surrealdb::IndexedResults::check)
            .unwrap();
        assert_eq!(
            store.revocations().await.unwrap(),
            [Revocation::Id("jti-1".into())]
        );
    })
    .await;
}
