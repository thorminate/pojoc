#![allow(dead_code)]

mod original {
    include!(concat!(env!("OUT_DIR"), "/pojoc_wire_order.rs"));
}
mod reordered {
    include!(concat!(env!("OUT_DIR"), "/pojoc_wire_order_reordered.rs"));
}

#[test]
fn declaration_order_and_renames_preserve_wire_identity() {
    let value = original::WireOrder {
        id: 7,
        label: "seek",
        category: None,
        comment: Some("Hej"),
        note: None,
        rows: [original::Row {
            first: 42,
            a: None,
            zz: Some("yes"),
            z: None,
        }]
        .into_iter()
        .collect(),
        flag: false,
    };
    let mut payloads = Vec::new();
    for version in [1, 2] {
        let mut bytes = Vec::new();
        original::encode_for_version(&mut bytes, &value, version).unwrap();
        assert_eq!(original::decode(&bytes).unwrap().rows[0].zz, Some("yes"));
        let copy = reordered::decode(&bytes).unwrap();
        assert_eq!(copy.comment, Some("Hej"));
        let mut encoded = Vec::new();
        reordered::encode_for_version(&mut encoded, &copy, version).unwrap();
        assert_eq!(bytes, encoded);
        let payload = original::open_envelope(&bytes, &mut 0).unwrap().payload;
        payloads.push(payload.to_vec());
    }
    // Version 2 adds one leading fixed byte. The inherited fields, including
    // the nested presence bitmap, retain their layout.
    assert_eq!(&payloads[0][2..], &payloads[1][3..]);
    let mut value = value;
    value.note = Some("new note");
    value.rows[0].a = Some("new a");
    let mut bytes = Vec::new();
    original::encode_for_version(&mut bytes, &value, 3).unwrap();
    let copy = reordered::decode(&bytes).unwrap();
    assert_eq!(copy.comment, Some("Hej"));
    assert_eq!(copy.note, Some("new note"));
    assert_eq!(copy.rows[0].zz, Some("yes"));
    assert_eq!(copy.rows[0].a, Some("new a"));
}
