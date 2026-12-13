//! ACP project roots are local session identifiers. Remote paths never become
//! process working directories and the profile is pinned for the server lifetime.
use anyhow::{Result, ensure};
use rook_core::{Config, Rook, paths};
use rook_tools::environments::{Profile, Settings};
use serde_json::json;
use sha2::{Digest, Sha256};

fn identity(name: &str, profile: &Profile) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&(name, profile))?)))
}
fn validate(settings: &Settings) -> Result<()> {
    let errors = settings.errors();
    ensure!(errors.is_empty(), "{}", errors.join(", "));
    Ok(())
}
pub fn list() -> Result<()> {
    let settings = Config::load()?.execution_environment;
    validate(&settings)?;
    let mut profiles = Vec::new();
    paths::ensure_dirs()?;
    let base = paths::home().canonicalize()?.join("ssh-projects");
    for (name, profile) in &settings.profiles {
        if let Profile::Ssh { host, remote_workspace, .. } = profile {
            let id = identity(name, profile)?;
            profiles
                .push(json!({"name":name,"host":host,"root":remote_workspace,"id":id,"cwd":base.join(&id)}));
        }
    }
    println!("{}", serde_json::to_string(&profiles)?);
    Ok(())
}
fn check(settings: &Settings, name: &str, id: &str) -> Result<()> {
    validate(settings)?;
    let Some(profile @ Profile::Ssh { .. }) = settings.profiles.get(name) else {
        anyhow::bail!("unknown SSH profile");
    };
    ensure!(identity(name, profile)? == id, "SSH profile changed; select it again");
    Ok(())
}
pub fn open(name: String, id: String, seed: Option<rook_core::service::WorkspaceSeed>) -> Result<Rook> {
    check(&Config::load()?.execution_environment, &name, &id)?;
    let mut root = paths::home().canonicalize()?;
    for component in ["ssh-projects", &id] {
        root.push(component);
        if let Err(e) = std::fs::create_dir(&root)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        ensure!(root.is_dir() && root.canonicalize()? == root, "invalid SSH project directory");
    }
    let mut rook = super::bridge::project(root, seed)?;
    let settings = &mut rook.config.execution_environment;
    check(settings, &name, &id)?;
    settings.selected = name;
    settings.native_workspace = true;
    validate(settings)?;
    Ok(rook)
}
