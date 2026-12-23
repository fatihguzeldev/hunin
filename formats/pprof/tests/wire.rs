use flate2::{Compression, write::GzEncoder};
use hunin_pprof::decode;
use std::io::Write;
fn var(mut n: u64) -> Vec<u8> {
    let mut b = vec![];
    while n >= 128 {
        b.push((n as u8 & 127) | 128);
        n >>= 7;
    }
    b.push(n as u8);
    b
}
fn number(tag: u64, n: u64) -> Vec<u8> {
    let mut b = var(tag << 3);
    b.extend(var(n));
    b
}
fn data(tag: u64, v: &[u8]) -> Vec<u8> {
    let mut b = var(tag << 3 | 2);
    b.extend(var(v.len() as u64));
    b.extend(v);
    b
}
fn zip(v: &[u8]) -> Vec<u8> {
    let mut z = GzEncoder::new(vec![], Compression::default());
    z.write_all(v).unwrap();
    z.finish().unwrap()
}
fn profile(location_id: u64) -> Vec<u8> {
    profile_named(location_id, "resize")
}
fn profile_named(location_id: u64, name: &str) -> Vec<u8> {
    let mut root = vec![];
    for text in [
        "",
        "cpu",
        "nanoseconds",
        name,
        "fixture.go",
        "phase",
        "preview",
        "samples",
        "count",
    ] {
        root.extend(data(6, text.as_bytes()));
    }
    root.extend(data(1, &[number(1, 1), number(2, 2)].concat()));
    root.extend(data(1, &[number(1, 7), number(2, 8)].concat()));
    root.extend(data(
        5,
        &[number(1, 1), number(2, 3), number(4, 4), number(5, 9)].concat(),
    ));
    let line = [number(1, 1), number(2, 12), number(3, 7)].concat();
    root.extend(data(
        4,
        &[number(1, 1), number(3, 4096), data(4, &line)].concat(),
    ));
    let label = [number(1, 5), number(2, 6)].concat();
    root.extend(data(
        2,
        &[
            data(1, &var(location_id)),
            data(2, &[var(30_000_000), var(3)].concat()),
            data(3, &label),
            data(100, &[0, 255]),
        ]
        .concat(),
    ));
    root.extend(number(10, 100_000_000));
    root.extend(number(12, 10_000_000));
    root.extend(number(101, u64::MAX));
    root
}

#[test]
fn units_order_labels_dictionary_and_unknown_fields_survive() {
    let raw = profile(1);
    let rows = decode(&raw).unwrap();
    assert_eq!(rows, decode(&zip(&raw)).unwrap());
    let sample = rows.last().unwrap();
    assert_eq!(rows[0]["extensions"]["101"][0]["unsigned"], u64::MAX);
    assert_eq!(rows[0]["string_table"][6], "preview");
    assert_eq!(sample["weights"][0]["unit"], "nanoseconds");
    assert_eq!(sample["weights"][1]["type"], "samples");
    assert_eq!(sample["weights"][0]["value"], 30_000_000);
    assert_eq!(sample["weights"][1]["value"], 3);
    assert_eq!(sample["labels"][0]["string"], "preview");
    assert_eq!(sample["extensions"]["100"][0]["bytes"][1], 255);
    assert_eq!(sample["stack"][0]["name"], "resize");
    assert_eq!(sample["stack"][0]["line"], 12);
    assert_eq!(sample["stack"][0]["column"], 7);
    assert!(sample.get("time_ns").is_none());
}

#[test]
fn malformed_input_is_rejected_and_loss_does_not_erase_weight() {
    assert!(decode(&profile(99)).is_err());
    let mut trailing = zip(&profile(1));
    trailing.extend(zip(b""));
    assert!(decode(&trailing).is_err());
    let mut raw = profile(1);
    raw.push(0x80);
    assert!(decode(&raw).is_err());
    let rows = decode(&profile_named(1, "runtime/pprof.lostProfileEvent")).unwrap();
    let sample = rows.last().unwrap();
    assert_eq!(sample["lost"], true);
    assert_eq!(sample["values"][0], 30_000_000);
}

#[test]
fn unsymbolized_location_keeps_mapping_and_weights_without_reading_external_files() {
    for pc in [0x3fff, 0x4010, 0x5000] {
        let mut raw = profile(2);
        raw.extend(data(6, b"absent.so"));
        raw.extend(data(6, b"f01dbad2"));
        raw.extend(data(
            3,
            &[
                number(1, 4),
                number(2, 0x4000),
                number(3, 0x5000),
                number(4, 0x2000),
                number(5, 9),
                number(6, 10),
            ]
            .concat(),
        ));
        raw.extend(data(
            4,
            &[number(1, 2), number(2, 4), number(3, pc)].concat(),
        ));
        let rows = decode(&zip(&raw)).unwrap();
        let sample = rows.last().unwrap();
        assert_eq!(sample["values"], serde_json::json!([30_000_000, 3]));
        let frame = &sample["stack"][0];
        assert!(frame["name"].is_null());
        assert_eq!(frame["address"], pc);
        assert_eq!(frame["mapping"], 4);
        assert_eq!(frame["build"], "f01dbad2");
        assert_eq!(
            frame["file_offset"].as_u64(),
            (pc == 0x4010).then_some(0x2010)
        );
    }
}

#[test]
fn mixed_packed_and_unpacked_recursion() {
    let mut raw = profile(1);
    let sample = [
        number(1, 1),
        data(1, &var(1)),
        data(2, &var(2_000_000)),
        number(2, 1),
    ]
    .concat();
    raw.extend(data(2, &sample));
    let rows = decode(&raw).unwrap();
    let sample = rows.last().unwrap();
    assert_eq!(sample["stack"].as_array().unwrap().len(), 2);
    assert_eq!(sample["values"], serde_json::json!([2_000_000, 1]));
    raw.extend(data(2, &[8, 128]));
    assert!(
        decode(&raw)
            .unwrap_err()
            .to_string()
            .contains("truncated protobuf varint")
    );
}
