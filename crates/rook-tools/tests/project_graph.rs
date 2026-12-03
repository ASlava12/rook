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
    put(owned.path(), "a.rs", "pub fn transport() {}\n");
    put(owned.path(), "b.md", "# Invoice matching\nReconcile posted records.\n");
    put(owned.path(), "secrets.toml", "owned_sentinel = 'SHOULD_NOT_BE_SENT'\n");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let batch_calls = Arc::new(AtomicUsize::new(0));
    let refused = Arc::new(AtomicBool::new(false));
    let server = {
        let batch_calls = batch_calls.clone();
        let refused = refused.clone();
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
                let code = if refused.load(Ordering::SeqCst) { "503 Unavailable" } else { "200 OK" };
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
        assert!(!output.content.contains("a.rs:1"), "{output:?}");
    }
    assert_eq!(batch_calls.load(Ordering::SeqCst), 1);
    refused.store(true, Ordering::SeqCst);
    let fallback = answer(&tool, &context, json!({"action":"semantic_search","query":"transport"})).await;
    assert!(
        fallback.content.contains("lexical fallback") && fallback.content.contains("a.rs:1"),
        "{fallback:?}"
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
