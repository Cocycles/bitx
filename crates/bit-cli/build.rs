//! The main thread's stack on Windows: 8 MB, as on Linux and macOS. Windows gives an executable's main thread 1 MB
//! by default, and bitx's recursive walks (a large workspace's install, of 300+ components) overflow it there:
//! "thread 'main' has overflowed its stack".

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows-msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    } else if target.contains("windows-gnu") {
        println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
    }
}
