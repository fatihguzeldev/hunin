fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let file = "../../sources/platforms/macos/socket.c";
        println!("cargo:rerun-if-changed={file}");
        cc::Build::new().file(file).compile("hunin_socket");
        let power = "../../sources/platforms/macos/power.m";
        println!("cargo:rerun-if-changed={power}");
        println!("cargo:rustc-link-lib=framework=Foundation");
        cc::Build::new().file(power).compile("hunin_power");
        let counters = "../../sources/platforms/counters/apple.c";
        println!("cargo:rerun-if-changed={counters}");
        cc::Build::new().file(counters).compile("hunin_rusage");
    }
}
