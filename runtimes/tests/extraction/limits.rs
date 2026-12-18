use hunin_runtimes::{Limits, python, v8};
use serde_json::json;

#[test]
fn extractor_enforces_input_and_record_budgets() {
    let limits = Limits {
        max_input_bytes: 2,
        ..Limits::default()
    };
    assert!(v8::extract(b"{} ", "p", limits).is_err());
    let input = json!({"runtime":"cpython","version":"3.14.6","functions":[]});
    let limits = Limits {
        max_records: 0,
        ..Limits::default()
    };
    assert!(python::extract(&serde_json::to_vec(&input).unwrap(), "p", limits).is_err());
}

#[test]
fn repeated_long_frame_projections_count_toward_the_entire_record_byte_budget() {
    let name = "n".repeat(12_000);
    let url = format!("file:///{}.js", "p".repeat(12_000));
    let input = json!({"startTime":0,"endTime":1000,"nodes":[{"id":1,"callFrame":{"functionName":name,"scriptId":"1","url":url,"lineNumber":0,"columnNumber":0}}],"samples":[1,1,1,1,1,1,1,1],"timeDeltas":[10,10,10,10,10,10,10,10]});
    let bytes = serde_json::to_vec(&input).unwrap();
    let limits = Limits {
        max_output_bytes: 100_000,
        ..Limits::default()
    };
    let error = v8::extract(&bytes, "long-frame", limits).unwrap_err();
    assert!(error.to_string().contains("byte budget"));
    let successful = v8::extract(
        &bytes,
        "long-frame",
        Limits {
            max_output_bytes: 400_000,
            ..Limits::default()
        },
    )
    .unwrap();
    let serialized = successful
        .records
        .iter()
        .map(|r| serde_json::to_vec(r).unwrap().len())
        .sum::<usize>();
    assert!(serialized > 100_000);
    assert!(serialized <= 400_000);
}

#[test]
fn an_individual_retained_record_cannot_exceed_the_core_record_boundary() {
    let input = json!({"startTime":0,"endTime":10,"nodes":[{"id":1,"callFrame":{"functionName":"f","scriptId":"1","url":"f.js","lineNumber":0,"columnNumber":0},"future":vec![0;600_000]}],"samples":[1],"timeDeltas":[1]});
    let error =
        v8::extract(&serde_json::to_vec(&input).unwrap(), "p", Limits::default()).unwrap_err();
    assert!(error.to_string().contains("1 MiB"));
}
