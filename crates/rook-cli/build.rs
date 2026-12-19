fn main() {
    // Local runs poll the parent and delegated agents on the main thread.
    // Match the stack reserve used by the CLI parser on Windows. The linker
    // reserves address space, only committing pages as the stack grows.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => println!("cargo:rustc-link-arg-bin=rook=/STACK:8388608"),
            Ok("gnu") => println!("cargo:rustc-link-arg-bin=rook=-Wl,--stack,8388608"),
            _ => {}
        }
    }
}
