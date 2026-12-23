#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn measured_leaf() -> u32 {
    let start = std::time::Instant::now();
    let mut i = 0u64;
    while start.elapsed().as_millis() < 300 {
        for _ in 0..10_000 {
            i = std::hint::black_box(i.wrapping_add(1));
        }
    }
    std::hint::black_box(i);
    1777
}

#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn measured_parent() -> u32 {
    std::hint::black_box(measured_leaf())
}

fn main() {
    println!("{}", measured_parent());
}
