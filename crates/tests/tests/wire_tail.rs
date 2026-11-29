use pojoc_tests::{pojoc_wire_tail as tail, pojoc_wire_tail_union as union};

fn frame(version: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![version];
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn tail_selection_is_versioned() {
    let value = tail::WireTail {
        id: 7,
        title: "é",
        bytes: [4, 5].into_iter().collect(),
        numbers: [0x1234, 0x5678].into_iter().collect(),
        words: Some(["x", ""].into_iter().collect()),
    };
    let expected: &[&[u8]] = &[
        &[
            1, 7, 2, 4, 5, 2, 0x34, 0x12, 0x78, 0x56, 2, 1, b'x', 0, 0xc3, 0xa9,
        ],
        &[
            1, 0, 7, 2, 0xc3, 0xa9, 2, 0x34, 0x12, 0x78, 0x56, 2, 1, b'x', 0, 4, 5,
        ],
        &[
            1, 7, 2, 4, 5, 2, 0xc3, 0xa9, 2, 1, b'x', 0, 0x34, 0x12, 0x78, 0x56,
        ],
        &[
            1, 7, 2, 4, 5, 2, 0x34, 0x12, 0x78, 0x56, 2, 0xc3, 0xa9, 2, 1, b'x',
        ],
    ];
    for (index, payload) in expected.iter().enumerate() {
        let version = index as u8 + 1;
        let mut bytes = Vec::new();
        tail::encode_for_version(&mut bytes, &value, version.into()).unwrap();
        assert_eq!(bytes, frame(version, payload));
        let decoded = tail::decode(&bytes).unwrap();
        assert_eq!(decoded.title, value.title);
        assert_eq!(decoded.bytes, value.bytes);
        assert_eq!(decoded.numbers, value.numbers);
        assert_eq!(decoded.words.unwrap().as_slice(), &["x", ""]);
        assert_eq!(tail::seek_title(&bytes).unwrap(), "é");
        assert_eq!(tail::seek_numbers(&bytes).unwrap(), value.numbers);
    }
    let invalid_text = frame(1, &[0, 7, 0, 0, 0xff]);
    assert!(tail::decode(&invalid_text).is_err());
    assert_eq!(tail::seek_id(&invalid_text).unwrap(), 7);
    assert!(tail::decode(&frame(3, &[0, 7, 0, 0, 0xff])).is_err());
    assert!(tail::decode(&frame(4, &[1, 7, 0, 0, 0, 4])).is_err());
    assert!(tail::decode(&frame(4, &[1, 7, 0, 0, 0, 0, b'x'])).is_err());
    assert!(tail::decode(&frame(4, &[0, 7, 0, 0, 0, b'x'])).is_err());
    assert!(tail::decode(&frame(4, &[1, 7, 0, 0, 0, 1, 0xff])).is_err());
    let first = frame(1, expected[0]);
    let second = frame(4, expected[3]);
    assert!(tail::decode(&first[..first.len() - 1]).is_err());
    let stream = [first.as_slice(), second.as_slice()].concat();
    let mut pos = 0;
    assert_eq!(
        tail::open_envelope(&stream, &mut pos).unwrap().payload,
        expected[0]
    );
    assert_eq!(pos, first.len());
    assert_eq!(
        tail::open_envelope(&stream, &mut pos).unwrap().payload,
        expected[3]
    );
    assert_eq!(pos, stream.len());
}

#[test]
fn string_tail_counts_keep_empty_values_distinct() {
    let mut value = tail::WireTail::default();
    for count in [0, 1, 127, 128] {
        value.words = Some(std::iter::repeat_n("", count).collect());
        let mut bytes = Vec::new();
        tail::encode(&mut bytes, &value);
        assert_eq!(tail::decode(&bytes).unwrap().words.unwrap().len(), count);
        assert_eq!(
            bytes.len(),
            11 + usize::from(count >= 128) + count.saturating_sub(1)
        );
    }
}

#[test]
fn union_boundary_contains_known_and_unknown_variants() {
    let row = || union::Row {
        words: ["a", "é"],
        flag: true,
        tag: 9,
    };
    for (choice, variant) in [
        (union::Value::Text("é"), vec![0, 2, 0xc3, 0xa9]),
        (union::Value::Text(""), vec![0, 0]),
        (union::Value::Row(row()), vec![1, 5, 1, 1, b'a', 0xc3, 0xa9]),
        (
            union::Value::Unknown {
                discriminant: 9,
                data: vec![0xff, 0xfe],
            },
            vec![9, 2, 0xff, 0xfe],
        ),
    ] {
        let value = union::WireTailUnion {
            inline_row: row(),
            choice,
            tail: [9].into_iter().collect(),
        };
        let mut bytes = Vec::new();
        union::encode_for_version(&mut bytes, &value, 1).unwrap();
        let payload = [variant.as_slice(), &[1, 1, b'a', 2, 0xc3, 0xa9, 9]].concat();
        assert_eq!(bytes, frame(1, &payload));
        let decoded = union::decode(&bytes).unwrap();
        assert_eq!(decoded.inline_row.words, ["a", "é"]);
        assert_eq!(decoded.tail.as_slice(), &[9]);
        let mut reencoded = Vec::new();
        union::encode_for_version(&mut reencoded, &decoded, 1).unwrap();
        assert_eq!(bytes, reencoded);
    }
    assert!(union::decode(&frame(1, &[0, 1, 0xc3, 0xa9])).is_err());
    let value = union::WireTailUnion {
        inline_row: row(),
        choice: union::Value::RowV2(row()),
        tail: [9].into_iter().collect(),
    };
    let mut bytes = Vec::new();
    union::encode(&mut bytes, &value).unwrap();
    let row = [1, 9, 1, b'a', 2, 0xc3, 0xa9];
    let payload = [&[2, 7][..], &row, &row, &[9]].concat();
    assert_eq!(bytes, frame(2, &payload));
    assert!(matches!(
        union::decode(&bytes).unwrap().choice,
        union::Value::RowV2(_)
    ));
}
