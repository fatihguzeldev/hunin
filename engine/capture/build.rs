fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let disk = "../../sources/platforms/macos/disk.c";
        println!("cargo:rerun-if-changed={disk}");
        println!("cargo:rustc-link-lib=framework=IOKit");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        cc::Build::new().file(disk).compile("hunin_disk");
        let file = "../../sources/platforms/macos/socket.c";
        println!("cargo:rerun-if-changed={file}");
        cc::Build::new().file(file).compile("hunin_socket");
        let power = "../../sources/platforms/macos/power.m";
        println!("cargo:rerun-if-changed={power}");
        println!("cargo:rustc-link-lib=framework=Foundation");
        cc::Build::new().file(power).compile("hunin_power");
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
            let devices = "../../sources/gpu/metal/devices.m";
            println!("cargo:rerun-if-changed={devices}");
            println!("cargo:rustc-link-lib=framework=Metal");
            cc::Build::new()
                .file(devices)
                .flag("-fobjc-arc")
                .compile("hunin_metal_devices");
        }
        let counters = "../../sources/platforms/counters/apple.c";
        println!("cargo:rerun-if-changed={counters}");
        cc::Build::new().file(counters).compile("hunin_rusage");
    }
}
