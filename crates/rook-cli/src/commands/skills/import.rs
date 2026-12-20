//! Read local bundle inventories without enabling a plugin or executing its helpers.
use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rook_contain::files::RecoveryFiles;
use serde::{Deserialize, Serialize};

use crate::source::Source;

#[derive(Deserialize)]
struct Entry {
    bucket: String,
    path: String,
    skill: String,
    files: usize,
}

#[derive(Deserialize)]
struct Skipped {
    path: String,
}

#[derive(Serialize)]
struct Item {
    name: String,
    selector: String,
    files: usize,
    skipped: usize,
}

fn inventory(root: &Path) -> Result<Vec<Item>> {
    let dir = RecoveryFiles::open(root, Path::new("."), false)?;
    let read = |file: &str| dir.read(Path::new(file), 4 << 20).with_context(|| format!("reading {file}"));
    let entries: Vec<Entry> = serde_json::from_slice(&read("manifest.json")?).context("manifest.json")?;
    let mut skipped: Vec<Skipped> = if dir.exists(Path::new("skipped.json"))? {
        serde_json::from_slice(&read("skipped.json")?).context("skipped.json")?
    } else {
        Vec::new()
    };
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    // Never resolve the original machine's absolute paths or trust a destination field.
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    for entry in entries {
        let selector = format!("{}/{}", entry.bucket, entry.path);
        ensure!(
            selector.len() <= 2048
                && selector.split('/').all(|part| !matches!(part, "" | "." | "..")
                    && !part.ends_with('.')
                    && part.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)))
                && entry.path.rsplit('/').next() == Some(entry.skill.as_str()),
            "invalid snapshot selector {selector:?}"
        );
        ensure!(seen.insert(selector.clone()), "duplicate selector {selector}");
        let prefix = format!("{}/", entry.path);
        let start = skipped.partition_point(|f| f.path < prefix);
        let omitted = skipped[start..].partition_point(|f| f.path.starts_with(&prefix));
        items.push(Item { name: entry.skill, selector, files: entry.files, skipped: omitted });
    }
    items.sort_by(|a, b| a.selector.cmp(&b.selector));
    Ok(items)
}

pub(super) fn run(
    source: &Source,
    root: &Path,
    filter: Option<&str>,
    select: Option<&str>,
    json: bool,
) -> Result<()> {
    let items = inventory(root).with_context(|| format!("reading skill snapshot {}", root.display()))?;
    let Some(selector) = select else {
        let query = filter.unwrap_or_default().to_ascii_lowercase();
        let matches: Vec<_> =
            items.iter().filter(|item| item.selector.to_ascii_lowercase().contains(&query)).collect();
        if json {
            println!("{}", serde_json::to_string_pretty(&matches)?);
        } else {
            println!("name\tfiles\tskipped\tselector");
            for item in matches {
                println!("{}\t{}\t{}\t{}", item.name, item.files, item.skipped, item.selector);
            }
        }
        return Ok(());
    };
    let item = items.iter().find(|i| i.selector == selector).context("no exact selector in manifest.json")?;
    ensure!(item.skipped == 0, "incomplete bundle, skipped files: {}", item.skipped);
    let rook = source.local()?;
    ensure!(rook.skills().versions_of(&item.name).is_empty(), "skill already exists: {}", item.name);
    let path = rook_core::catalog::import_bundle(
        root,
        Path::new(selector),
        &item.name,
        item.files,
        &rook_core::paths::user_skills_dir(),
    )?;
    rook.reload_skills();
    rook.capture_skill(&item.name, Some(format!("local import: {selector}")))
        .with_context(|| format!("installed {} but could not capture its history", path.display()))?;
    if json {
        println!("{}", serde_json::json!({"name":item.name,"path":path,"selector":selector}));
    } else {
        println!("installed {} from {selector}", path.display());
    }
    Ok(())
}
