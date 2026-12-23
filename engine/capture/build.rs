fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let file = "../../sources/platforms/macos/socket.c";
        println!("cargo:rerun-if-changed={file}");
        cc::Build::new().file(file).compile("hunin_socket");
        let counters = "../../sources/platforms/counters/apple.c";
        println!("cargo:rerun-if-changed={counters}");
        cc::Build::new().file(counters).compile("hunin_rusage");
    }
}
