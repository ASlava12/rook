//! What the file tools promise. Every claim in a description is a claim the
//! model relies on: paging that silently returns nothing, or a cap that is not
//! enforced, is worse than a refusal.

use rook_tools::{Tool, ToolContext, ToolOutcome, files};

struct Workspace {
    dir: tempfile::TempDir,
    ctx: ToolContext,
}

#[tokio::test]
async fn saved_file_changes_describe_the_actual_write_bound_diff_and_skip_large_old_text() {
    let w = Workspace::new();
    w.file("there.txt", "old\n");
    let out = files::WriteFile
        .call(&w.ctx, &serde_json::json!({"path":"there.txt","content":"new\n"}))
        .await
        .unwrap();
    let diff = &out.meta["file_changes"]["files"][0];
    assert!(
        diff["diff"].as_str().unwrap().contains("-old") && diff["diff"].as_str().unwrap().contains("+new"),
        "{diff}"
    );
    assert_eq!(diff["limited"], false);
    assert_eq!(std::fs::read_to_string(w.dir.path().join("there.txt")).unwrap(), "new\n");
    w.file("large.txt", &"x".repeat(65537));
    let out = files::WriteFile
        .call(&w.ctx, &serde_json::json!({"path":"large.txt","content":"small\n"}))
        .await
        .unwrap();
    assert_eq!(out.meta["file_changes"]["files"][0]["limited"], true);
    assert!(out.meta["file_changes"]["files"][0]["diff"].as_str().unwrap().contains("not captured"));
    assert_eq!(
        std::fs::read_to_string(w.dir.path().join("large.txt")).unwrap(),
        "small\n",
        "an unavailable optional diff never prevents a write"
    );
    let before = "before\n".repeat(7000);
    let after = "after\n".repeat(7000);
    assert!(before.len() < 65536 && before.len() > 8192);
    w.file("many.txt", &before);
    let out =
        files::WriteFile.call(&w.ctx, &serde_json::json!({"path":"many.txt","content":after})).await.unwrap();
    let diff = &out.meta["file_changes"]["files"][0];
    assert_eq!(diff["limited"], true, "the full change exceeds the output budget");
    assert!(diff["diff"].as_str().unwrap().len() <= 8192, "{diff}");
    assert!(
        diff["diff"].as_str().unwrap().contains("-before")
            && diff["diff"].as_str().unwrap().contains("+after"),
        "both sides of the rewrite survive shortening: {diff}"
    );
    let mut targets = Vec::new();
    for at in 0..4 {
        let name = format!("edit-{at}.txt");
        w.file(&name, "old\n");
        targets.push(serde_json::json!({"path":name,"edits":[{"old":"old","new":"new"}]}));
    }
    let out = files::EditFile.call(&w.ctx, &serde_json::json!({"files":targets})).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.meta["file_changes"]["files"].as_array().unwrap().len(), 3);
    assert_eq!(out.meta["file_changes"]["omitted_files"], 1);
    assert!(out.meta["file_changes"]["files"][1]["path"].as_str().unwrap().ends_with("edit-1.txt"));
}

impl Workspace {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path().to_path_buf());
        Self { dir, ctx }
    }

    fn file(&self, name: &str, contents: &str) -> &Self {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
        self
    }

    async fn read(&self, args: serde_json::Value) -> ToolOutcome {
        files::ReadFile.call(&self.ctx, &args).await.unwrap()
    }

    async fn list(&self, args: serde_json::Value) -> ToolOutcome {
        files::ListDir.call(&self.ctx, &args).await.unwrap()
    }
}

/// `rm` through the shell is outside every checkpoint, so the one change to a
/// file that cannot be undone was the one with no tool behind it.
#[tokio::test]
async fn a_deletion_names_the_file_it_would_take_and_takes_only_that() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    std::fs::write(dir.path().join("gone.rs"), "fn old() {}\n").unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();

    let shown = files::DeleteFile
        .preview(&ctx, &serde_json::json!({"path": "gone.rs"}))
        .await
        .expect("what would go is shown before it goes");
    assert!(shown.contains("-fn old"), "{shown}");
    assert!(dir.path().join("gone.rs").exists(), "and showing it does not do it");

    // The checkpoint is taken from what the tool says it touches, so this is
    // what makes the deletion undoable at all.
    assert_eq!(files::DeleteFile.touched_paths(&serde_json::json!({"path": "gone.rs"})), ["gone.rs"]);

    let out = files::DeleteFile.call(&ctx, &serde_json::json!({"path": "gone.rs"})).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(!dir.path().join("gone.rs").exists());

    // An empty file has nothing to diff, and "would be written unchanged" is the
    // opposite of what is about to happen to it.
    std::fs::write(dir.path().join("empty.rs"), "").unwrap();
    let empty = files::DeleteFile.preview(&ctx, &serde_json::json!({"path": "empty.rs"})).await.unwrap();
    assert!(empty.contains("would be deleted"), "{empty}");

    let refused = files::DeleteFile.call(&ctx, &serde_json::json!({"path": "src"})).await.unwrap();
    assert!(refused.is_error, "a directory is not one file: {}", refused.content);
    assert!(dir.path().join("src").is_dir());
}

/// A new file has nothing to diff against, and an overwrite has everything.
#[tokio::test]
async fn what_a_write_would_change_can_be_seen_before_it_is_approved() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    std::fs::write(dir.path().join("there.txt"), "old\n").unwrap();

    let fresh = files::WriteFile
        .preview(&ctx, &serde_json::json!({"path": "new.txt", "content": "hello\n"}))
        .await
        .expect("a file that does not exist yet is still a change");
    assert!(fresh.contains("+hello"), "{fresh}");

    let over = files::WriteFile
        .preview(&ctx, &serde_json::json!({"path": "there.txt", "content": "new\n"}))
        .await
        .unwrap();
    assert!(over.contains("-old") && over.contains("+new"), "{over}");
    assert_eq!(std::fs::read_to_string(dir.path().join("there.txt")).unwrap(), "old\n", "nothing written");
}

#[tokio::test]
async fn a_file_comes_back_with_line_numbers() {
    let w = Workspace::new();
    w.file("a.txt", "first\nsecond\n");

    let out = w.read(serde_json::json!({"path": "a.txt"})).await;

    assert_eq!(out.content, "     1\tfirst\n     2\tsecond\n");
    assert!(!out.truncated);
    assert_eq!(out.meta["total_lines"], 2);
}

#[tokio::test]
async fn paging_numbers_the_lines_it_actually_returned() {
    let w = Workspace::new();
    w.file("a.txt", &(1..=10).map(|i| format!("line {i}\n")).collect::<String>());

    let out = w.read(serde_json::json!({"path": "a.txt", "offset": 3, "limit": 2})).await;

    assert!(out.content.starts_with("     4\tline 4\n     5\tline 5\n"), "{}", out.content);
    assert!(out.content.contains("5 more lines"), "{}", out.content);
    assert!(out.content.contains("offset=5"), "it must say where to continue: {}", out.content);
    assert!(out.truncated);
}

#[tokio::test]
async fn reading_past_the_end_says_how_long_the_file_is() {
    let w = Workspace::new();
    w.file("a.txt", "only one line\n");

    let out = w.read(serde_json::json!({"path": "a.txt", "offset": 500})).await;

    assert!(out.is_error, "an empty answer would be indistinguishable from an empty file");
    assert!(out.content.contains("has 1 line(s)"), "{}", out.content);
    assert!(out.content.contains("offset 500"), "{}", out.content);
}

#[tokio::test]
async fn one_enormous_line_is_cut_to_the_output_budget() {
    let w = Workspace::new();
    // The shape of a minified bundle: `limit` counts lines, so a line-based cap
    // alone would paste the whole thing into context.
    w.file("bundle.js", &"x".repeat(2 * 1024 * 1024));

    let out = w.read(serde_json::json!({"path": "bundle.js"})).await;

    assert!(out.content.len() <= w.ctx.max_output_bytes, "returned {} bytes", out.content.len());
    assert!(out.truncated, "a cut line is a truncated read");
    assert!(
        out.content.contains("more bytes on this line"),
        "{}",
        &out.content[..200.min(out.content.len())]
    );
    assert_eq!(out.full_bytes, 2 * 1024 * 1024, "what was there is still reported");
}

#[tokio::test]
async fn many_long_lines_stop_at_the_budget_and_say_where_to_resume() {
    let w = Workspace::new();
    let line = "y".repeat(10_000);
    w.file("wide.txt", &(0..100).map(|_| format!("{line}\n")).collect::<String>());

    let out = w.read(serde_json::json!({"path": "wide.txt"})).await;

    assert!(out.content.len() <= w.ctx.max_output_bytes);
    let shown = out.meta["returned_lines"].as_u64().unwrap();
    assert!(shown > 0 && shown < 100, "some but not all: {shown}");
    assert!(out.content.contains(&format!("offset={shown}")), "{}", out.content.lines().last().unwrap());
}

#[tokio::test]
async fn a_binary_file_is_named_rather_than_pasted() {
    let w = Workspace::new();
    w.file("a.bin", "text\0with a nul");

    let out = w.read(serde_json::json!({"path": "a.bin"})).await;

    assert!(out.is_error);
    assert!(out.content.contains("looks binary"), "{}", out.content);
    assert_eq!(out.meta["binary"], true);
}

/// Not an error, and not silence either: a model handed nothing at all for an
/// empty `__init__.py` went and ran `find` to check the file was there. An
/// empty answer is what a broken tool looks like.
#[tokio::test]
async fn an_empty_file_reads_as_empty_rather_than_as_an_error() {
    let w = Workspace::new();
    w.file("empty.txt", "");

    let out = w.read(serde_json::json!({"path": "empty.txt"})).await;

    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("is empty"), "and it says so in words: {:?}", out.content);
    assert_eq!(out.meta["total_lines"], 0);
}

/// Renaming by reading a file and writing it somewhere else retypes every
/// line of it through the model, which is where a long file loses one — and it
/// costs three calls for something the filesystem does in one.
#[tokio::test]
async fn a_file_moves_with_its_contents_exactly() {
    let w = Workspace::new();
    let long: String = (0..500).map(|n| format!("line {n}\n")).collect();
    w.file("old/name.rs", &long);

    let out = files::MoveFile
        .call(&w.ctx, &serde_json::json!({ "from": "old/name.rs", "to": "new/place/name.rs" }))
        .await
        .unwrap();

    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("moved"), "{}", out.content);
    assert_eq!(
        std::fs::read_to_string(w.dir.path().join("new/place/name.rs")).unwrap(),
        long,
        "byte for byte, and the parent directory made on the way"
    );
    assert!(!w.dir.path().join("old/name.rs").exists(), "and it is not in both places");
}

/// A move that lands on something is a deletion nobody asked for.
#[tokio::test]
async fn a_move_onto_an_existing_file_is_refused() {
    let w = Workspace::new();
    w.file("a.txt", "first");
    w.file("b.txt", "second");

    let out =
        files::MoveFile.call(&w.ctx, &serde_json::json!({ "from": "a.txt", "to": "b.txt" })).await.unwrap();

    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("already there"), "it says why: {}", out.content);
    assert_eq!(std::fs::read_to_string(w.dir.path().join("b.txt")).unwrap(), "second", "nothing was lost");
    assert!(w.dir.path().join("a.txt").exists(), "and nothing was moved");
}

/// Both ends, or a rewind puts the file back in two places or in neither.
#[test]
fn a_move_names_both_ends_as_touched() {
    let touched = rook_tools::Tool::touched_paths(
        &files::MoveFile,
        &serde_json::json!({ "from": "a.txt", "to": "b.txt" }),
    );
    assert_eq!(touched, ["a.txt", "b.txt"]);
}

#[tokio::test]
async fn writing_creates_the_parent_directories() {
    let w = Workspace::new();

    let out = files::WriteFile
        .call(&w.ctx, &serde_json::json!({"path": "a/b/c.txt", "content": "hello"}))
        .await
        .unwrap();

    assert!(!out.is_error, "{}", out.content);
    assert_eq!(std::fs::read_to_string(w.dir.path().join("a/b/c.txt")).unwrap(), "hello");
}

#[tokio::test]
async fn listing_marks_directories_and_honours_gitignore() {
    let w = Workspace::new();
    w.file(".gitignore", "target/\n");
    w.file("src/main.rs", "fn main() {}");
    w.file("target/debug/huge", "x");

    let out = w.list(serde_json::json!({"path": "."})).await;

    assert!(out.content.contains("src/"), "{}", out.content);
    assert!(out.content.contains("src/main.rs"), "{}", out.content);
    assert!(!out.content.contains("target"), "an ignored path must not be listed: {}", out.content);
}

#[tokio::test]
async fn listing_caps_and_says_how_much_it_left_out() {
    let w = Workspace::new();
    for i in 0..50 {
        w.file(&format!("f{i}.txt"), "x");
    }

    let out = w.list(serde_json::json!({"path": ".", "limit": 10})).await;

    assert!(out.truncated);
    assert!(out.content.contains("40 more entries"), "{}", out.content);
    assert_eq!(out.meta["entries"], 50);
}

/// `limit: 0` asked for no lines and got an answer saying to call again from
/// where it stopped — which is where it started.
#[tokio::test]
async fn a_page_of_no_lines_is_not_a_page() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "a\nb\nc\n").unwrap();
    let ctx = ToolContext::new(dir.path().to_path_buf());

    let out = files::ReadFile.call(&ctx, &serde_json::json!({ "path": "f.txt", "limit": 0 })).await.unwrap();

    assert!(!out.content.contains("offset=0"), "an answer that says to repeat the call: {}", out.content);
    assert!(out.content.contains('c'), "it pages rather than refusing, so it answers: {}", out.content);
}

/// A model that mistypes a tool name has already spent a step; `unknown tool
/// "read_fil"` spends the next one too.
#[tokio::test]
async fn an_unknown_tool_names_the_ones_it_might_have_meant() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    let tools = rook_tools::ToolBox::standard();

    let said = tools.call(&ctx, "read_fil", &serde_json::json!({})).await.unwrap_err().to_string();
    assert!(said.contains("read_fil"), "{said}");
    assert!(said.contains("read_file"), "the one it meant: {said}");

    let unrelated = tools.call(&ctx, "zzzzzzzzzz", &serde_json::json!({})).await.unwrap_err().to_string();
    assert!(!unrelated.contains("did you mean"), "nothing is close, so nothing is offered: {unrelated}");
}

/// The file was read whole to return two thousand lines of it, so its size was
/// the caller's problem in memory as well as in context.
#[tokio::test]
async fn a_large_file_is_paged_without_being_held() {
    let dir = tempfile::tempdir().unwrap();
    let mut text = String::with_capacity(16 << 20);
    for i in 0..300_000 {
        text.push_str(&format!("line {i} of something long\n"));
    }
    std::fs::write(dir.path().join("huge.log"), &text).unwrap();
    let ctx = ToolContext::new(dir.path().to_path_buf());

    let out = files::ReadFile
        .call(&ctx, &serde_json::json!({ "path": "huge.log", "offset": 299_990, "limit": 3 }))
        .await
        .unwrap();

    assert!(out.content.contains("line 299990 of something long"), "{}", out.content);
    assert!(!out.content.contains("line 299993"), "the window is the window: {}", out.content);
    assert_eq!(
        out.meta.get("total_lines").map(|v| v.to_string()),
        Some("300000".into()),
        "counting every line does not mean holding them: {:?}",
        out.meta
    );
}

/// A file that is not there is answered in the words of what was asked for.
///
/// The smoke job read this one out of a real transcript: `tool error: io error
/// at /tmp/.tmpf6N7wt/status.txt: No such file or directory (os error 2)` — one
/// fact said three times, in the kernel's sentence, naming nothing to do. The
/// caller had passed `status.txt` and the tool resolved it somewhere the caller
/// could not see, and which directory that was is the half worth having.
#[tokio::test]
async fn a_file_that_is_not_there_says_where_it_looked_and_what_to_do() {
    let w = Workspace::new();
    w.file("status-ok.txt", "done\n");

    let out = files::ReadFile
        .call(&w.ctx, &serde_json::json!({ "path": "status.txt" }))
        .await
        .expect_err("a missing file is an error");
    let said = out.to_string();

    assert!(said.contains("there is no \"status.txt\""), "it names what was asked for: {said}");
    assert!(said.contains("list_dir"), "and what reaches the answer: {said}");
    // The precondition and the fix in one: the kernel's phrasing is what this
    // replaced, so its presence would mean nothing had changed.
    assert!(!said.contains("os error"), "and not the operating system's sentence: {said}");
    assert!(!said.contains("io error at"), "{said}");
}

/// A tool that is handed a directory says what to use instead, and names a
/// tool that exists.
///
/// `read_file` said "`list_files` shows what is in it" and the tool is called
/// `list_dir`. A model reading that calls `list_files`, is told there is no
/// such tool, and spends a step finding its way back from a sentence that was
/// there to save it one. Every file tool answers a directory this way, so the
/// check is of all of them rather than of the one that was wrong.
#[tokio::test]
async fn a_tool_handed_a_directory_names_a_tool_that_exists() {
    let w = Workspace::new();
    std::fs::create_dir_all(w.dir.path().join("somewhere")).unwrap();
    let known = rook_tools::ToolBox::standard().names().iter().map(|n| n.to_string()).collect::<Vec<_>>();
    // The precondition: the name that was wrong is not quietly a tool now, or
    // this passes by having nothing to catch.
    assert!(!known.contains(&"list_files".to_string()), "there is no such tool: {known:?}");

    let dir = serde_json::json!("somewhere");
    let asked: Vec<(&str, serde_json::Value)> = vec![
        ("read_file", serde_json::json!({ "path": dir })),
        ("write_file", serde_json::json!({ "path": dir, "contents": "x" })),
        ("delete_file", serde_json::json!({ "path": dir })),
        ("move_file", serde_json::json!({ "from": dir, "to": "elsewhere.txt" })),
        ("edit_file", serde_json::json!({ "path": dir, "edits": [{ "from": "a", "to": "b" }] })),
    ];

    let mut seen = 0;
    for (name, args) in asked {
        let tool = rook_tools::ToolBox::standard().get(name).expect("a registered tool").clone();
        let said = match tool.call(&w.ctx, &args).await {
            Ok(out) => out.content,
            Err(e) => e.to_string(),
        };
        if !said.contains("is a directory") {
            continue;
        }
        seen += 1;
        for quoted in said.split('`').skip(1).step_by(2) {
            assert!(
                !quoted.contains('_') || known.contains(&quoted.to_string()),
                "{name} sends the model to `{quoted}`, which is not a tool: {said}"
            );
        }
    }
    // Or the loop proved nothing: every arm may have skipped.
    assert!(seen >= 4, "the directory message was reached by {seen} tools, which is too few");
}

#[tokio::test]
async fn log_summary_never_falls_back_to_raw_lines_or_partial_pages() {
    let w = Workspace::new();
    let time = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339();
    w.file("service.log", &format!("{time} ERROR E_42 token=canary\n{time} ERROR E_42 user=test"));
    let args = serde_json::json!({"path":"service.log","summary":"errors_24h"});
    let out = w.read(args.clone()).await;
    assert!(!out.is_error);
    assert_eq!(out.content, format!("E_42 — случаев: 2, последний: {time}"));
    for bad in [
        serde_json::json!({"path":"service.log","summary":"unknown"}),
        serde_json::json!({"path":"service.log","summary":"errors_24h","offset":1}),
    ] {
        let out = w.read(bad).await;
        assert!(out.is_error);
        assert!(!out.content.contains("canary"));
    }
    w.file("service.log", "canary");
    let out = w.read(args).await;
    assert!(out.is_error);
    assert!(!out.content.contains("canary"));
}
