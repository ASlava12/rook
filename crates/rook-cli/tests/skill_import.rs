use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rook"))
        .current_dir(root)
        .env("ROOK_HOME", root.join("home"))
        .env("ROOK_CONFIG_DIR", root.join("config"))
        .args(["--json", "skills", "import", "snapshot"])
        .args(args)
        .output()
        .unwrap()
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("snapshot");
    let path = root.join("vendor/plugins/tools/fixture-skill");
    fs::create_dir_all(path.join("references")).unwrap();
    fs::write(
        path.join("SKILL.md"),
        "---\nname: fixture-skill\ndescription: Check a fixture\n---\nRead the reference.",
    )
    .unwrap();
    fs::write(path.join("references/data.txt"), "saved data").unwrap();
    let entries = json!([
        {"skill":"fixture-skill","bucket":"vendor/plugins","path":"tools/fixture-skill","files":2,"origin":"private","dest":"../outside"},
        {"skill":"fixture-skill","bucket":"other","path":"fixture-skill","files":1}
    ]);
    fs::write(root.join("manifest.json"), entries.to_string()).unwrap();
    dir
}

#[test]
fn import_is_selective_preserves_resources_and_never_replaces() {
    let dir = fixture();
    let root = dir.path();
    let list = run(root, &["--filter", "FIXTURE"]);
    assert!(list.status.success(), "{:?}", list);
    let data: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(data.as_array().unwrap().len(), 2);
    assert!(!data.to_string().contains("private"));
    let target = root.join("home/skills/fixture-skill/references/data.txt");
    assert!(!target.exists());
    assert!(!run(root, &["--select", "fixture-skill"]).status.success());
    let args = ["--select", "vendor/plugins/tools/fixture-skill"];
    let result = run(root, &args);
    assert!(result.status.success(), "{:?}", result);
    assert_eq!(fs::read_to_string(&target).unwrap(), "saved data");
    fs::write(&target, "local edit").unwrap();
    assert!(!run(root, &args).status.success());
    assert_eq!(fs::read_to_string(&target).unwrap(), "local edit");
}

#[test]
fn incomplete_or_invalid_snapshots_cannot_install() {
    let dir = fixture();
    let root = dir.path();
    let src = root.join("snapshot");
    let args = ["--select", "vendor/plugins/tools/fixture-skill"];
    fs::write(src.join("skipped.json"), json!([{"path":"tools/fixture-skill/missing.png"}]).to_string())
        .unwrap();
    let skipped = run(root, &args);
    assert!(String::from_utf8_lossy(&skipped.stderr).contains("skipped files"), "{:?}", skipped);
    fs::write(src.join("skipped.json"), "[]").unwrap();
    fs::remove_file(src.join("vendor/plugins/tools/fixture-skill/references/data.txt")).unwrap();
    let short = run(root, &args);
    assert!(String::from_utf8_lossy(&short.stderr).contains("expected 2 files"), "{:?}", short);
    let bad = json!({"bucket":"vendor","skill":"fixture-skill","path":"../fixture-skill","files":1});
    fs::write(src.join("manifest.json"), json!([bad]).to_string()).unwrap();
    assert!(!run(root, &[]).status.success());
    assert!(!root.join("home/skills/fixture-skill").exists());
}

#[test]
fn duplicate_selectors_are_rejected_before_copying() {
    let dir = fixture();
    let root = dir.path();
    let manifest = root.join("snapshot/manifest.json");
    let rows: Vec<Value> = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    fs::write(manifest, json!([rows[0], rows[0]]).to_string()).unwrap();
    let output = run(root, &["--select", "vendor/plugins/tools/fixture-skill"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("duplicate selector"));
    assert!(!root.join("home/skills/fixture-skill").exists());
}

#[cfg(unix)]
#[test]
fn snapshot_directory_links_are_not_followed() {
    let dir = fixture();
    let root = dir.path();
    let vendor = root.join("snapshot/vendor");
    let outside = root.join("outside");
    fs::rename(&vendor, &outside).unwrap();
    std::os::unix::fs::symlink(outside, vendor).unwrap();
    assert!(!run(root, &["--select", "vendor/plugins/tools/fixture-skill"]).status.success());
    assert!(!root.join("home/skills/fixture-skill").exists());
}
