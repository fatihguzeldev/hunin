mod hunin;

fn main() -> std::io::Result<()> {
    let checksum = (0..60).sum::<i32>() + 7;
    println!("{checksum}");
    hunin::observe(&format!(
        r#""kind":"value","name":"checksum","unit":"count","value":{checksum}"#
    ))
}
