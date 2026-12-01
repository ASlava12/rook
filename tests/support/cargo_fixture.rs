use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// A sibling package's binaries are outside this test's `CARGO_BIN_EXE_*`.
/// Cargo reports the executable independently of where it placed the test.
pub(super) fn fixture_binary(cache: &'static OnceLock<PathBuf>, package: &str, name: &str) -> &'static Path {
    cache.get_or_init(|| {
        let output = Command::new(env!("CARGO"))
            .args(["build", "--locked", "-p", package, "--bin", name, "--message-format=json"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap_or_else(|error| panic!("could not start Cargo for {name}: {error}"));
        assert!(
            output.status.success(),
            "could not build {name}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
            .filter(|message| message["reason"] == "compiler-artifact" && message["target"]["name"] == name)
            .filter_map(|message| message["executable"].as_str().map(PathBuf::from))
            .find(|path| path.is_file())
            .unwrap_or_else(|| panic!("Cargo did not report an executable for {name}"))
    })
}
