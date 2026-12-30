use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rook_tools::project_graph::{Cache, ProjectGraph, Settings};
use rook_tools::{Tool, ToolContext, ToolOutcome};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn put(root: &Path, path: &str, body: &str) {
    std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
    std::fs::File::create(root.join(path)).unwrap().write_all(body.as_bytes()).unwrap();
}

async fn answer(tool: &ProjectGraph, context: &ToolContext, args: Value) -> ToolOutcome {
    tool.call(context, &args).await.unwrap()
}

#[tokio::test]
async fn local_graph_finds_declarations_follows_links_and_respects_the_scope() {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    put(root, ".gitignore", "excluded.rs\n");
    put(root, "excluded.rs", "fn private_marker() {}");
    put(root, "src/lib.rs", "// root\nmod reader;\nmod wire;\n");
    put(root, "src/reader.rs", "use crate::wire::Packet;\n\npub fn decode_packet() {}\n");
    put(root, "src/wire.rs", "pub struct Packet;\n");
    put(root, "web/index.ts", "import { enable } from './other.js';\n");
    put(root, "web/other.ts", "export const enable = true;\n");
    put(root, "python/runner.py", "from formatter import format_line\n");
    put(root, "python/formatter.py", "def format_line():\n    pass\n");

    let context = ToolContext::new(root.to_path_buf());
    let tool = ProjectGraph::default();
    let search = answer(&tool, &context, json!({"action":"search","query":"decode_packet","limit":1})).await;
    assert!(search.content.contains("src/reader.rs:3 [declaration] decode_packet"), "{search:?}");

    let incoming =
        answer(&tool, &context, json!({"action":"neighbors","node":"src/wire.rs","direction":"dependents"}))
            .await;
    assert!(incoming.content.contains("src/reader.rs:1 -> src/wire.rs [use]"), "{incoming:?}");
    let route = answer(
        &tool,
        &context,
        json!({"action":"path","node":"src/lib.rs","to":"src/reader.rs","direction":"imports"}),
    )
    .await;
    assert!(route.content.contains("src/lib.rs:2 -> src/reader.rs [mod]"), "{route:?}");
    let imports =
        answer(&tool, &context, json!({"action":"neighbors","node":"web/index.ts","direction":"imports"}))
            .await;
    assert!(imports.content.contains("web/index.ts:1 -> web/other.ts [import]"), "{imports:?}");
    let python =
        answer(&tool, &context, json!({"action":"neighbors","path":"python","node":"python/runner.py"}))
            .await;
    assert!(python.content.contains("python/runner.py:1 -> python/formatter.py [import]"), "{python:?}");

    let excluded =
        answer(&tool, &context, json!({"action":"search","path":"excluded.rs","query":"private_marker"}))
            .await;
    assert!(!excluded.content.contains("excluded.rs:1"), "{excluded:?}");
    assert!(tool.call(&context, &json!({"action":"overview","path":"../"})).await.is_err());
}

#[tokio::test]
async fn a_local_graph_pages_results_and_rebuilds_after_invalidation() {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    let mut context = ToolContext::new(root.to_path_buf());
    context.max_output_bytes = 180;
    let cache = Arc::new(Cache::default());
    let tool = ProjectGraph::configured(cache.clone(), &Settings::default(), &rook_llm::Proxy::Direct, true);
    for filename in ["a.rs", "b.rs", "c.rs"] {
        put(root, filename, "pub fn example() {}\n");
    }

    let first = answer(&tool, &context, json!({"action":"search","query":"example","limit":1})).await;
    assert!(first.content.len() <= context.max_output_bytes && first.truncated, "{first:?}");
    assert!(first.content.contains("a.rs:1") && first.content.contains("offset 1"), "{first:?}");
    let next =
        answer(&tool, &context, json!({"action":"search","query":"example","limit":1,"offset":1})).await;
    assert!(next.content.contains("b.rs:1"), "{next:?}");

    put(root, "d.rs", "// new\npub fn new_record() {}\n");
    cache.invalidate();
    let fresh = answer(&tool, &context, json!({"action":"semantic_search","query":"new_record"})).await;
    assert!(fresh.content.contains("lexical fallback") && fresh.content.contains("d.rs:2"), "{fresh:?}");

    std::fs::remove_file(root.join("d.rs")).unwrap();
    let refreshed = answer(&tool, &context, json!({"action":"refresh","limit":1})).await;
    assert_eq!(refreshed.meta["files_indexed"], 3);
}

#[tokio::test]
async fn embeddings_are_ranked_after_a_batched_request_and_fail_back_to_lexical() {
    let owned = tempfile::tempdir().unwrap();
    put(owned.path(), "a.c", "int transport; // posted records\n");
    put(owned.path(), "b.md", "# Invoice matching\nReconcile posted records.\n");
    put(owned.path(), "secrets.toml", "owned_sentinel = 'SHOULD_NOT_BE_SENT'\n");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let refused = Arc::new(AtomicBool::new(false));
    let bad_calls = Arc::new(AtomicUsize::new(0));
    let server = {
        let batch_calls = batch_calls.clone();
        let refused = refused.clone();
        let bad_calls = bad_calls.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = tokio::io::BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("POST /v1/embeddings "), "{line:?}");
                let mut size = 0;
                loop {
                    line.clear();
                    stream.read_line(&mut line).await.unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = value.trim().parse::<usize>().unwrap();
                    }
                }
                assert!((1..=64 * 1024).contains(&size));
                let mut body = vec![0; size];
                stream.read_exact(&mut body).await.unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["model"], "bge-m3");
                let input = body["input"].as_array().unwrap();
                if input.len() > 1 {
                    batch_calls.fetch_add(1, Ordering::SeqCst);
                }
                let data: Vec<_> = input
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, source)| {
                        let source = source.as_str().unwrap();
                        assert!(!source.contains("SHOULD_NOT_BE_SENT"));
                        let embedding = if source.contains("transport") { [0, 1] } else { [1, 0] };
                        json!({"index":index,"embedding":embedding})
                    })
                    .collect();
                let code = if refused.load(Ordering::SeqCst) {
                    "503 Unavailable"
                } else if input.iter().any(|v| v.as_str().unwrap().contains("bad_marker")) {
                    bad_calls.fetch_add(1, Ordering::SeqCst);
                    "500 Internal Server Error"
                } else {
                    "200 OK"
                };
                let body = json!({"data":data}).to_string();
                let reply = format!(
                    "HTTP/1.1 {code}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
        })
    };
    let mut context = ToolContext::new(owned.path().to_path_buf());
    context.isolation.network = true;
    let tool = ProjectGraph::configured(
        Arc::new(Cache::default()),
        &Settings { embedding_url: url, ..Settings::default() },
        &rook_llm::Proxy::Direct,
        true,
    );
    let query = json!({"action":"semantic_search","query":"сверка платежей"});
    for _ in 0..2 {
        let output = answer(&tool, &context, query.clone()).await;
        assert!(output.content.contains("b.md:1 [semantic passage]"), "{output:?}");
        assert!(!output.content.contains("a.c:1"), "{output:?}");
    }
    // Two files match the same phrase. The semantic agreement with the manual
    // should outrank the unrelated C comment, while exact names always win.
    for (action, query, expected) in [
        ("search", "posted records", "a.c:1"),
        ("semantic_search", "posted records", "b.md:2"),
        ("semantic_search", "a.c", "a.c:1"),
    ] {
        let out = answer(&tool, &context, json!({"action":action,"query":query,"limit":1})).await;
        assert!(out.content.contains(expected), "{action} {query}: {out:?}");
    }
    assert_eq!(batch_calls.load(Ordering::SeqCst), 1);
    put(owned.path(), "c.md", "bad_marker");
    put(owned.path(), "d.md", "valid_document");
    answer(&tool, &context, json!({"action":"refresh"})).await;
    for _ in 0..2 {
        let partial = answer(&tool, &context, query.clone()).await;
        assert!(
            partial.content.contains("some embeddings failed") && partial.content.contains("d.md:1"),
            "{partial:?}"
        );
        assert_eq!(partial.meta["failed_passages"], 1);
    }
    assert_eq!(batch_calls.load(Ordering::SeqCst), 2);
    assert_eq!(bad_calls.load(Ordering::SeqCst), 2, "one batch, one isolated failure");
    put(owned.path(), "c.md", "corrected");
    answer(&tool, &context, json!({"action":"refresh"})).await;
    let repaired = answer(&tool, &context, query.clone()).await;
    assert_eq!(repaired.meta["failed_passages"], 0);
    assert!(repaired.content.contains("c.md:1"));
    refused.store(true, Ordering::SeqCst);
    let fallback = answer(&tool, &context, json!({"action":"semantic_search","query":"transport"})).await;
    assert!(
        fallback.content.contains("lexical fallback") && fallback.content.contains("a.c:1"),
        "{fallback:?}"
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn bm25_prioritizes_rare_cross_line_matches_without_embeddings() {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    for i in 0..8 {
        put(root, &format!("common{i}.md"), "packet buffer packet buffer packet buffer");
    }
    put(root, "manual.md", "# Packet decoder\nThe buffer uses a sentinel.\n");
    put(root, "reader.c", "int packet_buffer(void) {\n return sentinel;\n}\n");
    put(root, "intro.md", "This sentinel is unrelated.");
    let ctx = ToolContext::new(root.to_path_buf());
    let tool = ProjectGraph::default();
    for action in ["search", "semantic_search"] {
        let out =
            answer(&tool, &ctx, json!({"action":action,"query":"packet buffer sentinel","limit":2})).await;
        assert!(out.content.contains("manual.md:") && out.content.contains("reader.c:"), "{out:?}");
        assert!(out.content.len() <= 4096);
    }
    let out = answer(&tool, &ctx, json!({"action":"search","query":"packet_buffer","limit":1})).await;
    assert!(out.content.contains("reader.c:1 [declaration]"), "{out:?}");
}

#[tokio::test]
async fn markdown_reaches_real_c_includes_and_multiline_declarations() {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    put(root, "docs/guide.md", "# Wire\n[implementation](../src/reader.c#decode)\n");
    put(
        root,
        "src/reader.c",
        "/*\n#include \"fake.h\"\n*/\n#include \"../include/wire.h\"\nstatic const char *\ndecode_wire(\n int input) { return 0; }\n",
    );
    put(root, "src/fake.h", "void fake(void);");
    put(root, "include/wire.h", "int\nwire_length(void);\n");
    let ctx = ToolContext::new(root.to_path_buf());
    let tool = ProjectGraph::default();
    let out =
        answer(&tool, &ctx, json!({"action":"path","node":"docs/guide.md","to":"include/wire.h","depth":3}))
            .await;
    assert!(
        out.content.contains("docs/guide.md:2 -> src/reader.c [link]")
            && out.content.contains("src/reader.c:4 -> include/wire.h [include]"),
        "{out:?}"
    );
    assert_eq!(out.meta["links_indexed"], 2);
    for (name, location) in [("decode_wire", "src/reader.c:6"), ("wire_length", "include/wire.h:2")] {
        let out = answer(&tool, &ctx, json!({"query":name,"limit":1})).await;
        assert!(out.content.contains(&format!("{location} [declaration] {name}")), "{out:?}");
    }
}

// Only sends the synthetic corpus below, and only when a local port is supplied.
#[tokio::test]
async fn retrieval_quality_and_context_cost() {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    for (name, body) in [
        ("wire.c", "int decode_frame(void) { return verify_checksum(); }\n"),
        ("billing.c", "int settle_invoice(void) { return post_payment(); }\n"),
        ("login.c", "void rotate_session(void) { expire_cookie(); }\n"),
        ("wire.md", "# Network protocol\nThe packet is rejected on checksum mismatch.\n"),
        ("billing.md", "# Reconciliation\nMatch incoming payments to outstanding invoices.\n"),
        ("login.md", "# Sign out\nRemove the authentication cookie when a session ends.\n"),
    ] {
        put(root, name, body);
    }
    let ctx = ToolContext::new(root.to_path_buf());
    let mut modes = vec![("search", ProjectGraph::default())];
    if let Ok(value) = std::env::var("ROOK_TEST_BGE_PORT") {
        let port = value.parse::<u16>().expect("local embeddings port");
        let settings =
            Settings { embedding_url: format!("http://127.0.0.1:{port}/v1"), ..Settings::default() };
        modes.push((
            "semantic_search",
            ProjectGraph::configured(Arc::new(Cache::default()), &settings, &rook_llm::Proxy::Direct, true),
        ));
    }
    let tasks = [
        ("decode_frame", "wire.c"),
        ("settle_invoice", "billing.c"),
        ("rotate_session", "login.c"),
        ("packet checksum", "wire.md"),
        ("payments invoices", "billing.md"),
        ("authentication cookie", "login.md"),
        ("ошибка контрольной суммы пакета", "wire.md"),
        ("сверка платежей по счетам", "billing.md"),
        ("выход из учётной записи", "login.md"),
    ];
    for (action, tool) in modes {
        for budget in [1024, 32] {
            let mut first = 0;
            let mut any = 0;
            let mut tokens = 0;
            for (query, expected) in tasks {
                let out = answer(
                    &tool,
                    &ctx,
                    json!({"action":action,"query":query,"limit":3,"budget_tokens":budget}),
                )
                .await;
                assert!(out.content.len() <= budget * 4);
                assert_eq!(out.meta["estimated_tokens"], out.content.len().div_ceil(4));
                if action == "semantic_search" {
                    assert!(out.content.lines().next().unwrap().contains("hybrid"), "{out:?}");
                }
                let rank =
                    out.content.lines().skip(1).position(|line| line.starts_with(&format!("{expected}:")));
                first += usize::from(rank == Some(0));
                any += usize::from(rank.is_some());
                tokens += out.content.len().div_ceil(4);
                println!(
                    "{action} {query} rank={:?} estimated_tokens={}",
                    rank.map(|i| i + 1),
                    out.content.len().div_ceil(4)
                );
            }
            println!(
                "{action} budget={budget} top1={first}/{} top3={any}/{} estimated_tokens={tokens}",
                tasks.len(),
                tasks.len()
            );
            assert!(first >= 6 && tokens <= 900);
        }
    }
}

#[tokio::test]
async fn compact_pages_keep_utf8_locations_and_do_not_advance_past_hidden_rows() {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    for i in 0..8 {
        put(root, &format!("данные {i}.md"), &format!("header\nneedle {}\n", "ф".repeat(90)));
    }
    let ctx = ToolContext::new(root.to_path_buf());
    let tool = ProjectGraph::default();
    let mut offset = 0;
    while offset < 8 {
        let out = answer(&tool, &ctx, json!({"query":"needle","budget_tokens":32,"offset":offset})).await;
        assert!(out.content.len() <= 128);
        assert_eq!(out.meta["locations_only"], true);
        let count = out.meta["returned"].as_u64().unwrap() as usize;
        assert!(count > 0);
        for i in offset..offset + count {
            assert!(out.content.contains(&format!("данные {i}.md:2")), "{out:?}");
        }
        offset += count;
        if offset < 8 {
            assert!(out.content.contains(&format!("offset {offset}.")));
        }
    }
    assert_eq!(offset, 8);
    for invalid in [0, 31, 1025] {
        assert!(tool.call(&ctx, &json!({"query":"needle","budget_tokens":invalid})).await.is_err());
    }
}

// Pin the corpus to committed, regular source files. Never read uncommitted
// work, private configuration, references, or the test's own answer key.
#[tokio::test]
#[ignore = "requires git history and an explicitly selected local BGE-M3 port"]
async fn rook_corpus() {
    use std::io::{BufRead, Read};
    use std::process::{Command, Stdio};
    let port = std::env::var("ROOK_TEST_BGE_PORT").unwrap().parse::<u16>().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let target = repo.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let owned = tempfile::tempdir_in(target).unwrap();
    let list = Command::new("git")
        .current_dir(&repo)
        .args(["ls-tree", "-r", "8fcb2db395828516f76a97c88a3002e3f65f13ba", "--", "crates", "docs"])
        .output()
        .unwrap();
    assert!(list.status.success());
    let mut child = Command::new("git")
        .current_dir(&repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    for line in std::str::from_utf8(&list.stdout).unwrap().lines() {
        let Some((hash, name)) = line.strip_prefix("100644 blob ").and_then(|row| row.split_once('\t'))
        else {
            continue;
        };
        if !(name.starts_with("docs/") && name.ends_with(".md")
            || name.starts_with("crates/") && name.contains("/src/") && name.ends_with(".rs"))
        {
            continue;
        }
        assert!(Path::new(name).components().all(|c| matches!(c, std::path::Component::Normal(_))));
        writeln!(input, "{hash}").unwrap();
        let mut header = String::new();
        output.read_line(&mut header).unwrap();
        let size = header.split_whitespace().last().unwrap().parse::<usize>().unwrap();
        let mut body = vec![0; size + 1];
        output.read_exact(&mut body).unwrap();
        put(owned.path(), name, std::str::from_utf8(&body[..size]).unwrap());
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    let ctx = ToolContext::new(owned.path().to_path_buf());
    let settings = Settings { embedding_url: format!("http://127.0.0.1:{port}/v1"), ..Settings::default() };
    let tool =
        ProjectGraph::configured(Arc::new(Cache::default()), &settings, &rook_llm::Proxy::Direct, true);
    let tasks = [
        ("shorten_thinking", "crates/rook-core/src/context.rs"),
        ("cap_output", "crates/rook-core/src/agent/budget.rs"),
        ("merge_hits", "crates/rook-tools/src/project_graph.rs"),
        ("Unicode history search", "docs/history-search.md"),
        ("domain network policy", "docs/domain-network-policy.md"),
        ("Conversation branches", "docs/conversation-branches.md"),
        ("горячие клавиши терминального интерфейса", "docs/tui-keybindings.md"),
        ("восстановление рабочего дерева git после сбоя", "docs/worktree-recovery.md"),
        ("рабочие каталоги по SSH", "docs/ssh-native-workspaces.md"),
        ("как подключить бота Telegram", "docs/telegram.md"),
        ("поиск по истории диалогов с юникодом", "docs/history-search.md"),
        ("долгие задачи и сжатие контекста", "docs/long-task-compaction.md"),
    ];
    for (action, scope) in [("search", "."), ("semantic_search", "."), ("semantic_search", "docs")] {
        let mut first = 0;
        let mut any = 0;
        let mut tokens = 0;
        let mut total = 0;
        let mut fallbacks = 0;
        let mut failed = 0;
        for (query, expected) in tasks {
            if scope == "docs" && !expected.starts_with("docs/") {
                continue;
            }
            let out = answer(
                &tool,
                &ctx,
                json!({"action":action,"query":query,"path":scope,"limit":3,"budget_tokens":64}),
            )
            .await;
            failed += out.meta["failed_passages"].as_u64().unwrap();
            if total == 0 {
                println!("{action} {scope} {}", out.content.lines().next().unwrap());
            }
            if action == "semantic_search" && !out.content.lines().next().unwrap().contains("hybrid") {
                fallbacks += 1;
            }
            let rank = out.content.lines().skip(1).position(|line| line.starts_with(&format!("{expected}:")));
            first += usize::from(rank == Some(0));
            any += usize::from(rank.is_some());
            tokens += out.content.len().div_ceil(4);
            total += 1;
            println!(
                "{expected} rank={:?} first={}",
                rank.map(|i| i + 1),
                out.content.lines().nth(1).unwrap_or_default().split(':').next().unwrap()
            );
        }
        println!(
            "{action} {scope} top1={first}/{total} top3={any}/{total} estimated_tokens={tokens} fallbacks={fallbacks} failed={failed}"
        );

        assert_eq!(fallbacks, 0, "BGE-M3 must participate in each hybrid query");
        assert!(tokens <= total * 64);
        assert!(first >= if scope == "docs" { 3 } else { 6 });
        if action == "semantic_search" {
            assert!(
                any >= if scope == "docs" { 6 } else { 8 },
                "hybrid search must improve on the lexical baseline"
            );
        }
    }
}
