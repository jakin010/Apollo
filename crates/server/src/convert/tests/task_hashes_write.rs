use apollo_engine::blocklist::result_hashes::ResultHashes;
use apollo_proto as pb;

use crate::convert::blocklist::{MAX_HASH_BATCH, MAX_REFERENCE};
use crate::convert::{TaskHashesWrite, removal_reference};

#[test]
fn blocklist_writes_by_reference_and_from_a_task_are_checked() {
    assert_eq!(removal_reference("case 7".into()).unwrap(), "case 7");
    assert_eq!(
        removal_reference(String::new()).unwrap_err(),
        "`reference` is empty"
    );
    assert!(removal_reference("r".repeat(MAX_REFERENCE)).is_ok());
    assert_eq!(
        removal_reference("r".repeat(MAX_REFERENCE + 1)).unwrap_err(),
        "`reference` is over 256 bytes"
    );

    let hash = "ab".repeat(32);
    let req = |f: &dyn Fn(&mut pb::AddTaskHashesRequest)| {
        let mut r = pb::AddTaskHashesRequest {
            list: "known".into(),
            task_id: "t".into(),
            category: 2,
            ..Default::default()
        };
        f(&mut r);
        TaskHashesWrite::try_from(r)
    };
    // Empty fields select everything, with no reference.
    assert_eq!(
        req(&|_| {}).unwrap(),
        TaskHashesWrite {
            list: "known".parse().unwrap(),
            task_id: "t".into(),
            category: 2,
            reference: None,
            pick: ResultHashes::default(),
        }
    );
    let full = req(&|r| {
        r.reference = "case 7".into();
        r.model = "hash".into();
        r.hashes = vec![hash.to_uppercase()];
        r.from = 1.5;
        r.to = 1.5;
    })
    .unwrap();
    assert_eq!(full.reference.as_deref(), Some("case 7"));
    assert_eq!(
        full.pick,
        ResultHashes {
            model: Some("hash".into()),
            hashes: vec![hash.clone()],
            between: Some((1.5, 1.5)),
        }
    );
    // `to` alone is a range from the start.
    assert_eq!(req(&|r| r.to = 3.0).unwrap().pick.between, Some((0.0, 3.0)));

    for (f, needle) in [
        (
            &(|r: &mut pb::AddTaskHashesRequest| r.list.clear())
                as &dyn Fn(&mut pb::AddTaskHashesRequest),
            "`list` is empty",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.reference = "r".repeat(MAX_REFERENCE + 1),
            "`reference` is over 256 bytes",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.hashes = vec![hash.clone(), "x".into()],
            "hashes[1] is not a PDQ hash",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| {
                r.hashes = vec![hash.clone(), hash.to_uppercase()];
            },
            "hashes[1] repeats an earlier hash",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| {
                r.hashes = (0..=MAX_HASH_BATCH).map(|i| format!("{i:064x}")).collect();
            },
            "5001 hashes in one call",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| {
                r.from = 5.0;
                r.to = 1.0;
            },
            "0 <= from <= to",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.from = -1.0,
            "0 <= from <= to",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.to = f64::INFINITY,
            "0 <= from <= to",
        ),
        (
            &|r: &mut pb::AddTaskHashesRequest| r.to = f64::NAN,
            "0 <= from <= to",
        ),
    ] {
        let err = req(f).unwrap_err();
        assert!(err.contains(needle), "{err}");
        assert!(!err.contains(&hash), "{err}");
    }
}
