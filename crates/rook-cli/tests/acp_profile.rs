use std::process::Command;

#[test]
fn acp_selection_is_pinned_and_does_not_change_default_settings() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    let original = "[execution_environment.profiles.lab]\nkind='ssh'\nhost='user@fixture'\nprogram='private-wrapper'\nremote_workspace='/srv/app'\n";
    std::fs::write(&config, original).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rook"))
            .env("ROOK_HOME", home.path())
            .env("ROOK_CONFIG_DIR", home.path())
            .arg("acp")
            .args(args)
            .output()
            .unwrap()
    };
    let list = run(&["--ssh-profiles"]);
    assert!(list.status.success(), "{:?}", list);
    assert!(!String::from_utf8_lossy(&list.stdout).contains("private-wrapper"));
    let profiles: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    let lab = &profiles[0];
    assert_eq!(lab["name"], "lab");
    let id = lab["id"].as_str().unwrap();
    let args = ["--ssh-profile", "lab", "--profile-id", id];
    assert!(!run(&args[..2]).status.success());
    let opened = run(&args);
    assert!(opened.status.success(), "{:?}", opened);
    assert!(std::path::Path::new(lab["cwd"].as_str().unwrap()).is_dir());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    for value in ["fixture", "/srv/app", "private-wrapper"] {
        std::fs::write(&config, original.replace(value, &format!("{value}2"))).unwrap();
        let stale = run(&args);
        assert!(!stale.status.success());
        assert!(String::from_utf8_lossy(&stale.stderr).contains("profile changed"));
    }
}
