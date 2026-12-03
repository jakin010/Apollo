use super::{BlockedHash, BlocklistWrite, HashList, ListName, PdqHex};

#[test]
fn hashes_are_normalized_to_lowercase() {
    let lower = "0123456789abcdef".repeat(4);
    let parsed = |s: &str| s.parse::<PdqHex>().ok().map(String::from);
    assert_eq!(parsed(&lower.to_uppercase()), Some(lower.clone()));
    assert_eq!(parsed(&lower), Some(lower.clone()));
    assert_eq!(parsed(&lower[1..]), None);
    assert_eq!(parsed(&format!("{}g", &lower[1..])), None);
    assert_eq!(parsed(""), None);
}

#[test]
fn a_list_name_with_a_space_is_refused() {
    assert_eq!("my-list".parse::<ListName>().unwrap().as_str(), "my-list");
    assert!("my list".parse::<ListName>().is_err());
}

#[test]
fn lists_parse_with_comments_and_report_bad_lines() {
    let h = "f".repeat(64);
    let text = format!(
        "# block list\n{} 1  # from case 7\n\n\t{} \t 2\r\n",
        h.to_uppercase(),
        "0".repeat(64)
    );
    let HashList(list) = text.parse().unwrap();
    let got: Vec<_> = list
        .iter()
        .map(|e| (e.hash.as_str(), e.category, e.line))
        .collect();
    assert_eq!(got, [(h.as_str(), 1, 2), (&"0".repeat(64), 2, 4)]);
    assert_eq!("".parse(), Ok(HashList::default()));
    assert_eq!("# nothing\n\n".parse(), Ok(HashList::default()));

    let fields = "expected `<hash> <category id>`";
    for (text, message) in [
        (format!("{h}\n"), format!("line 1: {fields}")),
        (format!("{h} # 1\n"), format!("line 1: {fields}")),
        (format!("\n{h} 1 2\n"), format!("line 2: {fields}")),
        (
            "abc 1\n".into(),
            "line 1: 'abc' is not a PDQ hash (64 hex digits)".into(),
        ),
        (
            format!("{h} 1\n{h} x\n"),
            "line 2: 'x' is not a category id".into(),
        ),
        (
            format!("{h} -1\n"),
            "line 1: '-1' is not a category id".into(),
        ),
    ] {
        let err = text.parse::<HashList>().unwrap_err();
        assert_eq!(err.to_string(), message);
    }
}

#[test]
fn a_write_is_normalized_and_refuses_a_bad_or_repeated_hash_by_its_place() {
    let hash = |c: char| c.to_string().repeat(64);
    let add = |hash: String| BlockedHash {
        hash,
        category: 3,
        reference: Some("case 7".into()),
    };
    let write = BlocklistWrite::new(&[add(hash('A'))], &[hash('B')]).unwrap();
    assert_eq!(write.adds, [add(hash('a'))]);
    assert_eq!(write.removes, [hash('b')]);

    for (adds, removes, message) in [
        (vec!["abc".into()], vec![], "adds[0] is not a PDQ hash"),
        (
            vec![],
            vec![hash('a'), "abc".into()],
            "removes[1] is not a PDQ hash",
        ),
        (
            vec![hash('a'), hash('A')],
            vec![],
            "adds[1] repeats a hash listed before it",
        ),
        (
            vec![hash('a')],
            vec![hash('A')],
            "removes[0] repeats a hash listed before it",
        ),
    ] {
        let adds: Vec<_> = adds.into_iter().map(add).collect();
        let err = BlocklistWrite::new(&adds, &removes).unwrap_err();
        assert_eq!(err.to_string(), message);
    }
}
