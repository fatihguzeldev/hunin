use hunin_platforms::native::coverage::sha256;
use serde_json::{Value, json};
use std::path::Path;

pub fn check_outputs(directory: &Path, inputs: &[(String, usize, usize, Vec<u8>)]) -> Value {
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["algorithm"], "nearest-neighbor");
    assert_eq!(manifest["width"], 32);
    assert_eq!(manifest["height"], 32);
    let entries = manifest["assets"].as_array().unwrap();
    assert_eq!(entries.len(), inputs.len());
    let mut checks = Vec::new();
    for ((name, width, height, pixels), entry) in inputs.iter().zip(entries) {
        let stem = name.strip_suffix(".ppm").unwrap();
        let output = format!("{stem}.preview.ppm");
        let mut expected = b"P6\n32 32\n255\n".to_vec();
        let mut checksum = 0u64;
        for y in 0..32 {
            for x in 0..32 {
                let start = ((y * height / 32) * width + x * width / 32) * 3;
                for &channel in &pixels[start..start + 3] {
                    expected.push(channel);
                    checksum += u64::from(channel);
                }
            }
        }
        let path = directory.join(&output);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            expected,
            "every generated PPM byte"
        );
        assert_eq!(entry["input"], name.as_str());
        assert_eq!(entry["output"], output);
        assert_eq!(entry["source_width"], *width);
        assert_eq!(entry["source_height"], *height);
        assert_eq!(entry["bytes"], 3085);
        assert_eq!(entry["checksum"], checksum);
        checks.push(json!({"input":name,"output":output,"sha256":sha256(&path).unwrap(),"bytes":expected.len(),"checksum":checksum}));
    }
    assert_eq!(
        std::fs::read_dir(directory).unwrap().count(),
        inputs.len() + 1
    );
    json!({"outcome":"passed","scope":"all manifest entries and every output byte","assets":checks})
}
