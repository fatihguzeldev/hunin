mod hunin;

fn main() -> std::io::Result<()> {
    hunin::observe(r#""kind":"start","name":"work","operation":"work-1""#)?;
    let checksum = (0..60).sum::<i32>() + 7;
    hunin::observe(r#""kind":"end","name":"work","operation":"work-1""#)?;
    hunin::observe(
        r#""kind":"custom","name":"batch","value":{"items":1},"fields":{"value.items":{"unit":"count","meaning":"completed items"}}"#,
    )?;
    println!("{checksum}");
    hunin::observe(&format!(
        r#""kind":"value","name":"checksum","unit":"count","value":{checksum}"#
    ))
}
