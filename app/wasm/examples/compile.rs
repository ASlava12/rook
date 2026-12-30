fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for name in ["outline", "commits", "lines"] {
        std::fs::write(
            root.join(format!("../assets/{name}.wasm")),
            wat::parse_file(root.join(format!("{name}.wat"))).unwrap(),
        )
        .unwrap();
    }
}
