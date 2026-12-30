//! File tools. Paged rather than capped, and refusing ambiguous edits.

use std::path::Path;

use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};

use rook_llm::ToolSpec;

use crate::{Result, Tool, ToolContext, ToolError, ToolOutcome, arg_str, arg_usize};

mod changes;
mod log_summary;
pub use log_summary::{summarize_log_events, unsupported_log};

/// A directory where a file was expected, refused in words rather than in
/// `Is a directory (os error 21)` — which names neither the argument that was
/// wrong nor what a right one looks like, and reads as a broken tool rather
/// than a bad call.
fn not_a_file(path: &Path, instead: &str) -> Option<ToolOutcome> {
    path.is_dir().then(|| ToolOutcome::error(format!("{} is a directory — {instead}", path.display())))
}

fn path_arg(args: &serde_json::Value) -> Vec<String> {
    args.get("path").and_then(|v| v.as_str()).map(|p| vec![p.to_string()]).unwrap_or_default()
}

/// Enough that a whole source file usually arrives in one call, and small
/// enough that the byte budget rather than the line count is what stops it.
const DEFAULT_LINES: usize = 2000;

pub struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".into(),
            description: "Read lines (0-based).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path, relative to the workspace." },
                    "projection": {"type":"string","enum":["log_events"],"description":"Group prose events over 24h. Returns event count and [code or null, count, latest timestamp] rows. No paging or summary parameter."},
                    "summary": {"type":"string","enum":["errors_24h"],"description":"Count errors by code over 24h. Zoned timestamp LEVEL CODE, JSON Lines or key=value. Recognizes Java and Python traces. Returns final summary without messages. No paging."},
                    "offset": { "type": "integer", "description": "First line to return, 0-based.", "default": 0 },
                    "limit": { "type": "integer", "description": "How many lines to return.", "default": 2000 }
                },
                "required": ["path"]
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let path = ctx.resolve(&arg_str(args, self.name(), "path")?)?;
        // `list_dir`, which is what the tool is called. It said `list_files`,
        // which is a tool nobody has: a model reading that calls it, is told
        // there is no such tool, and spends a step finding its way back from a
        // message that was meant to save it one.
        if let Some(refused) = not_a_file(&path, "`list_dir` shows what is in it") {
            return Ok(refused);
        }
        if let Some(projection) = args.get("projection") {
            if projection != "log_events"
                || ["offset", "limit", "summary"].iter().any(|key| args.get(key).is_some())
            {
                return Ok(ToolOutcome::error("Use projection=log_events without summary, offset or limit."));
            }
            return log_summary::events(ctx, &path).await;
        }
        if let Some(summary) = args.get("summary") {
            if summary != "errors_24h" || args.get("offset").is_some() || args.get("limit").is_some() {
                return Ok(ToolOutcome::error("Use summary=errors_24h without offset or limit."));
            }
            return log_summary::read(ctx, &path).await;
        }
        let offset = arg_usize(args, "offset", 0);
        // A limit of zero returned no lines and a note to call again from where
        // it stopped, which is where it started. This tool pages rather than
        // refusing, so the answer to a limit that cannot page is the default one.
        let limit = match arg_usize(args, "limit", DEFAULT_LINES) {
            0 => DEFAULT_LINES,
            given => given,
        };

        // The window rather than the file: reading a large file whole to return
        // two thousand lines of it made its size the caller's problem in memory
        // as well as in context.
        let window = match ctx.files {
            Some(_) => Window::of(&ctx.read_text(&path).await?, offset, limit, ctx.max_output_bytes),
            None => match read_window(ctx, &path, offset, limit, ctx.max_output_bytes).await? {
                Some(window) => window,
                None => {
                    return Ok(ToolOutcome::error(format!(
                        "{} looks binary; read_file only handles text. For PDF documents use read_pdf with selected pages",
                        path.display()
                    ))
                    .with("binary", true));
                }
            },
        };
        let total_lines = window.total_lines;

        if offset > 0 && offset >= total_lines {
            return Ok(ToolOutcome::error(format!(
                "{} has {total_lines} line(s); there is nothing at offset {offset}",
                path.display()
            ))
            .with("total_lines", total_lines as u64));
        }

        // An empty file answered with nothing at all, which reads as a tool
        // that failed: a model given it went and ran `find` to check the file
        // was there. Saying so costs a line and settles it.
        if window.total_bytes == 0 {
            return Ok(ToolOutcome::ok(format!("{} is empty (0 bytes)", path.display()))
                .with("total_lines", 0)
                .with("returned_lines", 0));
        }

        // Room reserved for the "call again with offset=" line, which is added
        // after the budget is spent and would otherwise push the reply over it.
        let budget = ctx.max_output_bytes.saturating_sub(80);
        let shown: Vec<&str> = window.lines.iter().map(String::as_str).collect();
        let mut page = page(&shown, offset, budget, ctx.literal_read);

        let stopped_at = offset + page.shown;
        if stopped_at < total_lines {
            page.body.push_str(&format!(
                "\n[{} more lines; call read_file again with offset={stopped_at}]\n",
                total_lines - stopped_at
            ));
        }

        Ok(ToolOutcome {
            images: Vec::new(),
            content: page.body,
            is_error: false,
            truncated: page.cut || stopped_at < total_lines || offset > 0,
            full_bytes: window.total_bytes,
            meta: Default::default(),
        }
        .with("total_lines", total_lines as u64)
        .with("returned_lines", page.shown as u64))
    }

    fn observed_paths(&self, args: &serde_json::Value) -> Vec<String> {
        path_arg(args)
    }
}

/// The lines a read asked for, and what the file has around them.
struct Window {
    lines: Vec<String>,
    total_lines: usize,
    total_bytes: usize,
}

impl Window {
    /// From text a front end already holds — an editor buffer is text by
    /// definition, and it is the editor's memory, not ours.
    fn of(text: &str, offset: usize, limit: usize, budget: usize) -> Self {
        let mut lines = Vec::new();
        let mut retained = 0usize;
        for line in text.lines().skip(offset).take(limit) {
            if retained >= budget {
                break;
            }
            let line = rook_llm::truncate(line, budget - retained);
            retained = retained.saturating_add(line.len()).saturating_add(16);
            lines.push(line);
        }
        Self { lines, total_lines: text.lines().count(), total_bytes: text.len() }
    }
}

/// `None` when the file is not text. The check reads the first buffered chunk
/// rather than the whole file, so deciding a file is not worth reading does not
/// read it.
async fn read_window(
    ctx: &ToolContext,
    path: &std::path::Path,
    offset: usize,
    limit: usize,
    budget: usize,
) -> Result<Option<Window>> {
    let owned = path.to_path_buf();
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || {
        let (root, relative) = ctx.disk_path(&owned)?;
        let file = rook_contain::files::open(&root, &relative)
            .map_err(|source| ToolError::Io { path: owned.clone(), source })?;
        use std::io::{BufRead, Read};

        let total_bytes = file.metadata().map(|m| m.len() as usize).unwrap_or(0);
        let mut reader = std::io::BufReader::new(file);

        let prefix = reader.fill_buf().map_err(|e| ToolError::Io { path: owned.clone(), source: e })?;
        if prefix.iter().take(8192).any(|b| *b == 0) {
            return Ok(None);
        }

        let mut window = Window { lines: Vec::new(), total_lines: 0, total_bytes };
        let mut retained = 0usize;
        let mut raw = Vec::new();
        loop {
            raw.clear();
            match reader.by_ref().take(crate::MAX_LINE).read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // A line past the cap: take what was read as the line and step over
            // the rest of it, so the numbering still describes the file.
            if raw.len() as u64 == crate::MAX_LINE && !raw.ends_with(b"\n") {
                let mut skipped = Vec::new();
                loop {
                    skipped.clear();
                    match reader.by_ref().take(crate::MAX_LINE).read_until(b'\n', &mut skipped) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if skipped.ends_with(b"\n") => break,
                        Ok(_) => {}
                    }
                }
            }
            let n = window.total_lines;
            window.total_lines += 1;
            if n >= offset && window.lines.len() < limit && retained < budget {
                let text = String::from_utf8_lossy(&raw);
                let line = rook_llm::truncate(text.trim_end_matches(['\n', '\r']), budget - retained);
                retained = retained.saturating_add(line.len()).saturating_add(16);
                window.lines.push(line);
            }
        }
        Ok(Some(window))
    })
    .await
    .map_err(|e| ToolError::Invalid { tool: "read_file".into(), message: e.to_string() })?
}

/// Optionally numbered lines up to a byte budget.
///
/// The budget is the point: `limit` counts lines, and one line of a minified
/// bundle can be larger than the whole context window. A line that does not fit
/// on its own is cut rather than dropped, so the caller still sees what is there.
fn page(lines: &[&str], offset: usize, max_bytes: usize, literal: bool) -> Page {
    let mut page = Page { body: String::new(), shown: lines.len(), cut: false };
    for (i, line) in lines.iter().enumerate() {
        let prefix = if literal { String::new() } else { format!("{:>6}\t", offset + i + 1) };
        let room = max_bytes.saturating_sub(page.body.len() + prefix.len() + 1);
        if room == 0 {
            page.shown = i;
            return page;
        }
        page.body.push_str(&prefix);
        if line.len() <= room {
            page.body.push_str(line);
        } else {
            let note = format!(" … [{} more bytes on this line]", line.len());
            let cut = char_boundary_at_or_before(line, room.saturating_sub(note.len()));
            page.body.push_str(&line[..cut]);
            page.body.push_str(&note);
            page.cut = true;
        }
        page.body.push('\n');
    }
    page
}

/// `str::floor_char_boundary` says this in one call and is stable only from
/// 1.91; the declared minimum here is 1.90.
fn char_boundary_at_or_before(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

struct Page {
    body: String,
    /// Lines that fit whole or in part. Fewer than asked for when the budget ran
    /// out first.
    shown: usize,
    /// A line was too long for the budget by itself. `offset` cannot page past
    /// it, since it addresses lines.
    cut: bool,
}

pub struct WriteFile;

#[async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".into(),
            description: "Write a whole file. For targeted changes use `edit_file`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let path = ctx.resolve(&arg_str(args, self.name(), "path")?)?;
        if let Some(refused) = not_a_file(&path, "name the file to write inside it") {
            return Ok(refused);
        }
        let content = arg_str(args, self.name(), "content")?;
        let existed = path.exists();
        let before = changes::before_write(ctx, &path, &content).await;
        ctx.write_text(&path, &content).await?;
        Ok(ToolOutcome::ok(format!(
            "{} {} ({} bytes)",
            if existed { "overwrote" } else { "created" },
            path.display(),
            content.len()
        ))
        .with("created", !existed)
        .with(
            "_written_sha256",
            json!([[path.to_string_lossy(), format!("{:x}", Sha256::digest(content.as_bytes()))]]),
        )
        .with(
            "file_changes",
            json!({"files":[changes::file(&path, before.as_deref(), &content)],"omitted_files":0}),
        ))
    }

    async fn preview(&self, ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let path = ctx.resolve(&arg_str(args, self.name(), "path").ok()?).ok()?;
        let before = ctx.read_text(&path).await.unwrap_or_default();
        Some(diff(&path, &before, args.get("content")?.as_str()?))
    }

    fn touched_paths(&self, args: &serde_json::Value) -> Vec<String> {
        path_arg(args)
    }

    fn overwrites(&self) -> bool {
        true
    }
}

/// Written out once because the schema names it twice, and a shape that drifted
/// between the two would be a tool documenting something it does not accept.
fn edit_list() -> serde_json::Value {
    json!({
        "type": "array",
        "minItems": 1,
        "items": {
            "type": "object",
            "properties": {
                "old": { "type": "string" },
                "new": { "type": "string" },
                "replace_all": { "type": "boolean" }
            },
            "required": ["old", "new"]
        }
    })
}

/// Deleting is the one change to a file that `run_command` cannot undo.
///
/// Everything else the shell does to a file leaves the content somewhere — a
/// move, an overwrite by a build. A `rm` leaves nothing, and the loop only
/// checkpoints what a tool says it will touch, so a deletion through the shell
/// is outside `rook session rewind` entirely. Through here it is inside it.
pub struct DeleteFile;

#[async_trait]
impl Tool for DeleteFile {
    fn name(&self) -> &str {
        "delete_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "delete_file".into(),
            description: "Delete one file. Use this rather than `rm`, which no rewind can undo.".into(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let path = ctx.resolve(&arg_str(args, self.name(), "path")?)?;
        if let Some(refused) = not_a_file(
            &path,
            "this deletes one file, so name the files or use `run_command` and accept that a \
             rewind will not bring them back",
        ) {
            return Ok(refused);
        }
        let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let (root, relative) = ctx.disk_path(&path)?;
        rook_contain::files::remove(&root, &relative)
            .map_err(|e| ToolError::Io { path: path.clone(), source: e })?;
        Ok(ToolOutcome::ok(format!("deleted {} ({bytes} bytes)", path.display())).with("bytes", bytes))
    }

    async fn preview(&self, ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let path = ctx.resolve(&arg_str(args, self.name(), "path").ok()?).ok()?;
        let before = ctx.read_text(&path).await.ok()?;
        // Not `diff` alone: with nothing on either side it says the file "would
        // be written unchanged", which is the opposite of what is about to
        // happen, in the one place a person is deciding whether to let it.
        Some(match before.is_empty() {
            true => format!("{} would be deleted (it is empty)", path.display()),
            false => diff(&path, &before, ""),
        })
    }

    fn touched_paths(&self, args: &serde_json::Value) -> Vec<String> {
        path_arg(args)
    }

    /// The whole file goes, so the slower race applies: deleting something
    /// another turn has looked at since this one did is the same mistake as
    /// overwriting it.
    fn overwrites(&self) -> bool {
        true
    }
}

pub struct MoveFile;

#[async_trait]
impl Tool for MoveFile {
    fn name(&self) -> &str {
        "move_file"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "move_file".into(),
            description: "Move or rename a file. Use this rather than \
                          reading and rewriting it, which retypes every line."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": { "from": { "type": "string" }, "to": { "type": "string" } },
                "required": ["from", "to"]
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let from = arg_str(args, self.name(), "from")?;
        let to = arg_str(args, self.name(), "to")?;
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || move_one(&ctx, &from, &to))
            .await
            .map_err(|e| ToolError::Denied(format!("file mover failed: {e}")))?
    }

    async fn preview(&self, ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let from = ctx.resolve(&arg_str(args, self.name(), "from").ok()?).ok()?;
        let to = ctx.resolve(&arg_str(args, self.name(), "to").ok()?).ok()?;
        let bytes = std::fs::metadata(&from).map(|m| m.len()).unwrap_or(0);
        Some(format!("{} → {} ({bytes} bytes, contents unchanged)", from.display(), to.display()))
    }

    /// Both ends: one loses a file and the other gains one, and a rewind that
    /// knew about only one of them would put the file back in two places or in
    /// neither.
    fn touched_paths(&self, args: &serde_json::Value) -> Vec<String> {
        ["from", "to"]
            .into_iter()
            .filter_map(|key| args.get(key).and_then(|v| v.as_str()).map(str::to_string))
            .collect()
    }

    /// The file leaves where it was, which is the same loss as overwriting it.
    fn overwrites(&self) -> bool {
        true
    }
}

// Resolve the parent without following the last entry: moving a link must not
// silently move its target. Checkpoints represent regular files, not links.
fn move_entry(ctx: &ToolContext, raw: &str) -> Result<std::path::PathBuf> {
    let path = std::path::Path::new(raw);
    let name = path.file_name().ok_or_else(|| ToolError::Invalid {
        tool: "move_file".into(),
        message: "name a file to move".into(),
    })?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    Ok(ctx.resolve(&parent.to_string_lossy())?.join(name))
}

fn move_one(ctx: &ToolContext, from: &str, to: &str) -> Result<ToolOutcome> {
    let from = move_entry(ctx, from)?;
    let to = move_entry(ctx, to)?;
    if std::fs::symlink_metadata(&from).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(ToolOutcome::error(
            "moving symbolic links is not supported; the link and its target were left in place",
        ));
    }
    if let Some(refused) = not_a_file(&from, "this moves one file, so name the file to move") {
        return Ok(refused);
    }
    // Refused rather than overwritten: a move that lands on something is a
    // deletion nobody asked for, and the tool that deletes says so in its
    // own name.
    if std::fs::symlink_metadata(&to).is_ok() {
        return Ok(ToolOutcome::error(format!(
            "{} is already there — delete it first if that is what you meant, or move to a \
                 path that is free",
            to.display()
        )));
    }
    let (from_root, from_relative) = ctx.disk_path(&from)?;
    let (to_root, to_relative) = ctx.disk_path(&to)?;
    let bytes = rook_contain::files::move_file(&from_root, &from_relative, &to_root, &to_relative)
        .map_err(|e| ToolError::Io { path: to.clone(), source: e })?;
    Ok(ToolOutcome::ok(format!("moved {} to {} ({bytes} bytes)", from.display(), to.display()))
        .with("bytes", bytes))
}

#[test]
fn lazy_advertisement_keeps_nested_shapes_and_constraints() {
    let lazy = EditFile.advertisement(true).parameters;
    let p = EditFile.spec().parameters;
    assert_eq!(lazy["required"], json!(["files"]));
    assert_eq!(lazy["properties"]["files"], p["properties"]["files"]);
    let edits = &p["properties"]["edits"];
    assert_eq!(edits["type"], "array");
    assert_eq!(edits["minItems"], 1);
    assert_eq!(edits["items"]["properties"]["old"]["type"], "string");
    assert_eq!(edits["items"]["properties"]["new"]["type"], "string");
    assert_eq!(edits["items"]["required"], json!(["old", "new"]));
    let files = &p["properties"]["files"];
    assert_eq!(files["minItems"], 1);
    assert_eq!(files["items"]["required"], json!(["path", "edits"]));
    assert_eq!(&files["items"]["properties"]["edits"], edits);
}

pub struct EditFile;

/// The names other tools taught a model for the same two strings, accepted
/// rather than corrected: a small model wrote `from`/`to` and the edit was
/// refused for its spelling, not its content.
#[derive(serde::Deserialize, Clone)]
struct Edit {
    #[serde(alias = "from", alias = "search", alias = "find", alias = "old_string")]
    old: String,
    #[serde(alias = "to", alias = "replace", alias = "replacement", alias = "new_string")]
    new: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit_file"
    }

    // A type-only array stub leaves constrained decoders without an item
    // shape. Qwen then returns empty arrays even for a single substitution.
    fn advertisement(&self, lazy: bool) -> ToolSpec {
        let mut spec = self.spec();
        if lazy {
            // The batch form also covers a single file. Advertise the
            // nested edit schema once while accepting both forms.
            spec.description = "files[{path,edits[{old,new}]}]".into();
            spec.parameters = json!({
                "type":"object", "required":["files"],
                "properties":{"files":spec.parameters["properties"]["files"].take()}
            });
        }
        spec
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_file".into(),
            description: "Apply edits atomically. Use {path, edits:[{old,new}]} or {files:[{path, edits:[{old,new}]}]}. Match each old literally and once unless replace_all.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "edits": edit_list(),
                    "files": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": { "path": { "type": "string" }, "edits": edit_list() },
                            "required": ["path", "edits"]
                        }
                    }
                }
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let mut edited = Vec::new();
        let (mut replaced, mut edits) = (0usize, 0usize);
        // Every file worked out before any is written: a refactor that fails on
        // the third must not leave the first two changed, which is the rule this
        // already kept within one file.
        for target in resolved_targets(ctx, args)? {
            let path = ctx.resolve(&target.path)?;
            if let Some(refused) = not_a_file(&path, "name the file to edit inside it. Nothing was written") {
                return Ok(refused);
            }
            let before = ctx.read_text(&path).await?;
            let mut text = before.clone();
            for (i, edit) in target.edits.iter().enumerate() {
                match apply(&text, edit) {
                    Ok((updated, count)) => {
                        text = updated;
                        replaced += count;
                    }
                    Err(reason) => {
                        return Ok(ToolOutcome::error(format!(
                            "edit {} of {} did not apply to {}: {reason}. Nothing was written, \
                             here or in any other file.",
                            i + 1,
                            target.edits.len(),
                            path.display()
                        ))
                        .with("failed_edit", i as u64 + 1));
                    }
                }
            }
            edits += target.edits.len();
            edited.push((path, text, before));
        }

        let names: Vec<String> = edited.iter().map(|(p, ..)| p.display().to_string()).collect();
        for (i, (path, text, _)) in edited.iter().enumerate() {
            // Everything that can be decided was decided above, so a failure
            // here is the filesystem refusing — and by then the files before it
            // are written. Saying which is the difference between a half-done
            // refactor somebody can finish and one they have to find.
            ctx.write_text(path, text).await.map_err(|e| match i {
                0 => e,
                done => ToolError::Invalid {
                    tool: "edit_file".into(),
                    message: format!(
                        "{e} — {} of {} were already written: {}",
                        done,
                        edited.len(),
                        names[..done].join(", ")
                    ),
                },
            })?;
        }
        // What it now says, where it changed. A model that could not see the
        // result of its edit read the whole file back to check it — twice, in
        // one turn on this machine — and a file is many times the size of the
        // three lines around what moved.
        let mut said = format!("{edits} edit(s), {replaced} replacement(s) in {}", names.join(", "));
        for (path, text, before) in edited.iter().take(HUNKS_SHOWN) {
            said.push_str(&format!("\n\n{}", hunks(path, before, text)));
        }
        let changes: Vec<_> = edited
            .iter()
            .take(HUNKS_SHOWN)
            .map(|(path, text, before)| changes::file(path, Some(before), text))
            .collect();
        let hashes: Vec<_> = edited
            .iter()
            .map(|(path, text, _)| {
                json!([path.to_string_lossy(), format!("{:x}", Sha256::digest(text.as_bytes()))])
            })
            .collect();
        Ok(ToolOutcome::ok(said).with("_written_sha256", hashes).with("occurrences", replaced as u64).with(
            "file_changes",
            json!({"files":changes,"omitted_files":edited.len().saturating_sub(HUNKS_SHOWN)}),
        ))
    }

    async fn preview(&self, ctx: &ToolContext, args: &serde_json::Value) -> Option<String> {
        let mut shown = Vec::new();
        for target in resolved_targets(ctx, args).ok()? {
            let path = ctx.resolve(&target.path).ok()?;
            let before = ctx.read_text(&path).await.ok()?;
            // The same edits the call would make, against a copy nothing writes:
            // an approval shown anything else is an approval of something else.
            let mut after = before.clone();
            for edit in &target.edits {
                after = apply(&after, edit).ok()?.0;
            }
            shown.push(diff(&path, &before, &after));
        }
        Some(shown.join("\n"))
    }

    fn touched_paths(&self, args: &serde_json::Value) -> Vec<String> {
        match parse_targets(args) {
            Ok(targets) => targets.into_iter().map(|t| t.path).collect(),
            Err(_) => path_arg(args),
        }
    }
}

/// One file and what to do to it.
struct Target {
    path: String,
    edits: Vec<Edit>,
}

fn resolved_targets(ctx: &ToolContext, args: &serde_json::Value) -> Result<Vec<Target>> {
    let mut targets = parse_targets(args)?;
    for target in &mut targets {
        target.path = ctx.resolve(&target.path)?.to_string_lossy().into_owned();
    }
    distinct(targets)
}

/// Accepts `files` for several and `path` with `edits` for one, so a refactor
/// and a one-line fix are the same tool.
fn parse_targets(args: &serde_json::Value) -> Result<Vec<Target>> {
    let invalid = |message: String| ToolError::Invalid { tool: "edit_file".into(), message };
    // The `files` shape written into `edits` says plainly what it meant: these
    // edits, in these files. A model wrote exactly that, doubly encoded, and
    // spent the next four steps being told `edits` was not an array of edits.
    let files = args.get("files").or_else(|| args.get("edits").filter(|e| is_files_shaped(e)));
    let Some(files) = files else {
        return Ok(vec![Target { path: arg_str(args, "edit_file", "path")?, edits: parse_edits(args)? }]);
    };
    let files = files.as_array().filter(|f| !f.is_empty()).ok_or_else(|| {
        invalid(
            "`files` must be a non-empty array of {path, edits} — for one file, pass `path` \
                 and `edits` instead"
                .into(),
        )
    })?;
    // A list of paths beside one `edits` is one reading, not a guess: the
    // same edits, in each file. A model wrote exactly that.
    if files.iter().all(|f| f.is_string()) && args.get("edits").is_some() {
        let edits = parse_edits(args)?;
        let targets = files
            .iter()
            .filter_map(|f| f.as_str())
            .map(|path| Target { path: path.into(), edits: edits.clone() })
            .collect();
        return distinct(targets);
    }
    // Said before the entry is read, and by what it is: a model handed a
    // list of path strings here, and was told that `path` was missing from
    // an argument it had just written three times.
    if let Some(wrong) = files.iter().find(|f| !f.is_object()) {
        return Err(invalid(format!(
            "each entry of `files` is an object {{path, edits}}, not {} — for one file pass `path` \
             and `edits` at the top instead",
            kind_of(wrong)
        )));
    }
    let targets: Vec<Target> = files
        .iter()
        .map(|f| Ok(Target { path: arg_str(f, "edit_file", "path")?, edits: parse_edits(f)? }))
        .collect::<Result<_>>()?;
    distinct(targets)
}

/// Each entry is read from disk on its own, so two for the same file would
/// both start from the original and the second write would quietly undo the
/// first.
fn distinct(targets: Vec<Target>) -> Result<Vec<Target>> {
    let mut seen = std::collections::BTreeSet::new();
    if let Some(twice) = targets.iter().find(|t| !seen.insert(&t.path)) {
        return Err(ToolError::Invalid {
            tool: "edit_file".into(),
            message: format!(
                "{} appears twice in `files` — put all of its edits in one entry, in the order they \
                 should apply",
                twice.path
            ),
        });
    }
    Ok(targets)
}

/// What a JSON value is, in the word a message uses.
fn kind_of(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// The change as a person reads one. Bounded, because a rewritten file is a diff
/// the size of the file twice over, and this is a question in a terminal.
fn diff(path: &std::path::Path, before: &str, after: &str) -> String {
    const MOST: usize = 8 * 1024;
    if before == after {
        return format!("{} would be written unchanged", path.display());
    }
    changes::preview(before, after, 3, MOST).0
}

/// The same change as an answer rather than a question: one line of context
/// either side and a tighter bound, because this is paid for on every edit and
/// what it has to say is "here is what it now says, where you changed it".
fn hunks(path: &std::path::Path, before: &str, after: &str) -> String {
    const MOST: usize = 2 * 1024;
    if before == after {
        return format!("{} is unchanged", path.display());
    }
    changes::preview(before, after, 1, MOST).0
}

/// How many files of a refactor answer with their diff. The rest are named in
/// the line above it, and a refactor across forty files must not answer with
/// forty diffs.
const HUNKS_SHOWN: usize = 3;

/// Accepts a bare `{old, new}` alongside `edits`, so a model that learnt the
/// single-edit shape elsewhere is not refused over a detail of framing.
fn parse_edits(args: &serde_json::Value) -> Result<Vec<Edit>> {
    let invalid = |message: String| ToolError::Invalid { tool: "edit_file".into(), message };

    if let Some(edits) = args.get("edits") {
        let edits: Vec<Edit> = serde_json::from_value(edits.clone()).map_err(|e| {
            // An entry carrying the new text and no `old` is not a malformed
            // edit: it is a whole file, which is a different tool with a
            // different risk. Named, because "missing field `old`" was answered
            // by writing the same thing again — the whole class of retry this
            // repository keeps meeting.
            match whole_file_in(edits) {
                Some(field) => invalid(format!(
                    "an edit replaces `old` with `new`, and `{field}` with no `old` is the whole \
                     file — that is `write_file`, with `path` and `content`"
                )),
                None => invalid(format!(
                    "`edits` must be an array of objects with string fields `old` and `new` ({e}). \
                     Use an empty string in `new` to delete the matched text."
                )),
            }
        })?;
        if edits.is_empty() {
            return Err(invalid("`edits` is empty — there is nothing to change".into()));
        }
        return Ok(edits);
    }
    match (args.get("old"), args.get("new")) {
        (Some(_), Some(_)) => Ok(vec![Edit {
            old: arg_str(args, "edit_file", "old")?,
            new: arg_str(args, "edit_file", "new")?,
            replace_all: args.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false),
        }]),
        _ => Err(invalid("no edits given — pass `edits: [{old, new}]`".into())),
    }
}

/// Whether this is a list of files with their edits rather than a list of
/// edits: every entry an object carrying both, which no edit does.
fn is_files_shaped(value: &serde_json::Value) -> bool {
    value.as_array().is_some_and(|entries| {
        !entries.is_empty() && entries.iter().all(|e| e.get("path").is_some() && e.get("edits").is_some())
    })
}

/// The field an entry used for the new text, when it gave no `old`.
///
/// A model wrote `{path, replacement: <the whole class>}` inside `edits`, which
/// says plainly what it meant: replace the file. Only when there is no `old` —
/// an entry with both is an edit whose `new` is spelled unusually, and
/// `parse_edits` has aliases for that.
fn whole_file_in(edits: &serde_json::Value) -> Option<&'static str> {
    let entry = edits.as_array()?.first()?.as_object()?;
    if entry.contains_key("old") || entry.contains_key("from") {
        return None;
    }
    ["replacement", "content", "text", "body"].into_iter().find(|field| entry.contains_key(*field))
}

fn apply(text: &str, edit: &Edit) -> std::result::Result<(String, usize), String> {
    // The empty string matches between every pair of characters, so `replace_all`
    // would interleave `new` through the whole file and report it as a success —
    // and the ambiguity message below is what would send a model there.
    if edit.old.is_empty() {
        return Err("`old` is empty, which matches everywhere. To put text at a \
                    particular place, match the line it goes next to; to replace the \
                    file, use write_file"
            .into());
    }
    if edit.old == edit.new {
        return Err("`old` and `new` are the same, so this edit would change nothing".into());
    }
    match text.matches(&edit.old).count() {
        0 => Err(match nearest_line(text, &edit.old) {
            // A model that guessed the text is told what is there instead: a
            // `9001` written for a port it never read was refused twice
            // before it looked.
            Some(line) => format!(
                "that text is not in the file as given — read it again, it may have changed. \
                 The nearest line is: {line}"
            ),
            // "Read it again" is the wrong advice for a model that just did:
            // twice in two smoke runs, one asked to replace `9001` in a file it
            // had read as `8443`, was told to read it again, read it, and wrote
            // the identical edit. A bare token shares no word with any line, so
            // the nearest-line rule offers nothing — but the lines of the same
            // shape are exactly what it needed to see.
            None => match lines_alike(text, &edit.old) {
                Some(lines) => {
                    format!("that text is not in the file as given. Lines of the same kind: {lines}")
                }
                None => "that text is not in the file as given — read it again, it may have changed".into(),
            },
        }),
        n if n > 1 && !edit.replace_all => {
            Err(format!("that text appears {n} times; add surrounding context or set replace_all"))
        }
        n if edit.replace_all => Ok((text.replace(&edit.old, &edit.new), n)),
        _ => Ok((text.replacen(&edit.old, &edit.new, 1), 1)),
    }
}

/// The line sharing the most words with the first line of `wanted`, if any
/// share one. Words, not characters: a line with the same identifier in it is
/// what a model that misremembered a value needs shown.
fn nearest_line<'a>(text: &'a str, wanted: &str) -> Option<&'a str> {
    let words: Vec<&str> = wanted.lines().next()?.split_whitespace().collect();
    // The first of the lines sharing the most: `max_by_key` keeps the last of
    // equals, which in a file of assignments sharing `=` is whichever came
    // last, and a nearest line should not depend on that.
    let mut best: Option<(usize, &str)> = None;
    for line in text.lines() {
        let shared = line.split_whitespace().filter(|w| words.contains(w)).count();
        if shared > 0 && best.is_none_or(|(most, _)| shared > most) {
            best = Some((shared, line));
        }
    }
    best.map(|(_, line)| line.trim())
}

/// Up to three lines holding a token of the same shape as `wanted` — a number
/// where a number was asked for, a quoted string where a string was.
///
/// The word-sharing rule above finds nothing for a bare literal, because a bare
/// literal has no words to share, and that is precisely the case a model gets
/// wrong: it remembers a value rather than reading one.
fn lines_alike(text: &str, wanted: &str) -> Option<String> {
    let wanted = wanted.trim();
    let digits = |s: &str| s.chars().any(|c| c.is_ascii_digit());
    let alike: fn(&str) -> bool = if wanted.chars().all(|c| c.is_ascii_digit() || c == '_') && digits(wanted)
    {
        |line: &str| line.chars().any(|c| c.is_ascii_digit())
    } else if wanted.starts_with('"') && wanted.ends_with('"') && wanted.len() > 1 {
        |line: &str| line.contains('"')
    } else {
        return None;
    };

    let found: Vec<&str> = text.lines().map(str::trim).filter(|line| alike(line)).take(3).collect();
    (!found.is_empty()).then(|| found.join(" · "))
}

pub struct ListDir;

#[async_trait]
impl Tool for ListDir {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_dir".into(),
            description: "List entries honoring .gitignore. Output is capped.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "default": "." },
                    "depth": { "type": "integer", "default": 2 },
                    "limit": { "type": "integer", "default": 500 }
                }
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let root = ctx.resolve(raw)?;
        let depth = arg_usize(args, "depth", 2);
        let limit = arg_usize(args, "limit", 500);

        let mut entries = Vec::new();
        let mut total = 0usize;
        // Not following links is the default; stated because it is the
        // workspace boundary, and a default is not a decision. `require_git`
        // is not the default: without it a `.gitignore` is silently ignored
        // outside a repository, and a Rook workspace need not be one.
        for entry in ignore::WalkBuilder::new(&root)
            .max_depth(Some(depth))
            .follow_links(false)
            .require_git(false)
            .build()
            .flatten()
        {
            if rook_contain::files::is_write_temporary(entry.path()) {
                continue;
            }
            if entry.depth() == 0 {
                continue;
            }
            total += 1;
            if entries.len() >= limit {
                continue;
            }
            let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            // Forward slashes, as the manifests store them and as a directory is
            // already marked here. Native separators made the listing disagree
            // with itself on Windows — `src/` on one line and `src\main.rs` on
            // the next — and left the model two spellings for one path.
            let rel = rel.display().to_string().replace('\\', "/");
            entries.push(format!("{rel}{}", if is_dir { "/" } else { "" }));
        }
        entries.sort();
        let truncated = total > entries.len();
        let mut body = entries.join("\n");
        if truncated {
            body.push_str(&format!("\n[{} more entries not shown]", total - entries.len()));
        }
        Ok(ToolOutcome {
            images: Vec::new(),
            content: body,
            is_error: false,
            truncated,
            full_bytes: 0,
            meta: Default::default(),
        }
        .with("entries", total as u64))
    }
}

#[cfg(test)]
mod audit_tests {
    #[tokio::test]
    async fn a_window_retains_only_its_byte_budget() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large");
        let mut file = std::fs::File::create(&path).unwrap();
        for _ in 0..64 {
            writeln!(file, "{}", "x".repeat(64 * 1024)).unwrap();
        }
        drop(file);
        let ctx = crate::ToolContext::new(dir.path().to_path_buf());
        let budget = 64 * 1024;
        let window = super::read_window(&ctx, &path, 0, usize::MAX, budget).await.unwrap().unwrap();
        assert!(window.total_bytes > budget * 32);
        assert!(window.lines.iter().map(String::len).sum::<usize>() <= budget);
        assert_eq!(window.total_lines, 64);
    }
}
