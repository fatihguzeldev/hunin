use serde_json::{Value, json};

pub fn decode(reply: &Value) -> Value {
    let mut v: Value = serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply["isError"], v["status"] == "error", "{v}");
    for tag in v
        .as_object_mut()
        .unwrap()
        .remove("numbers")
        .unwrap_or(json!([]))
        .as_array()
        .unwrap()
    {
        let mut slot = &mut v;
        for key in tag["path"].as_array().unwrap() {
            slot = if let Some(k) = key.as_str() {
                &mut slot[k]
            } else {
                &mut slot[key.as_u64().unwrap() as usize]
            };
        }
        assert_eq!(slot, &tag["value"]);
        *slot = serde_json::from_str(tag["value"].as_str().unwrap()).unwrap();
    }
    v
}
