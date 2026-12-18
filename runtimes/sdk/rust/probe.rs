pub mod hunin;

fn main() -> std::io::Result<()> {
    hunin::run(|h| {
        h.measure("image.bytes", 4096.0, "bytes");
        true
    })
}
