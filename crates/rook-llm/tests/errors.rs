//! What a failure tells the user to do. The first command a new user runs is
//! the one most likely to fail, and "transport error: error sending request for
//! url (…)" told them nothing they could act on.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rook_llm::LlmError;

fn message(endpoint: &str) -> String {
    LlmError::unreachable(endpoint, std::io::Error::other("connection refused")).to_string()
}

/// What a client actually hands over: its own message names the url and never
/// the reason, and the reason is at the bottom of the chain.
#[derive(Debug)]
struct Wrapped(std::io::Error);

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "error sending request for url (http://127.0.0.1:11434/v1/models)")
    }
}

impl std::error::Error for Wrapped {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[test]
fn the_reason_is_reported_rather_than_the_url_a_second_time() {
    let said = LlmError::unreachable(
        "http://127.0.0.1:11434/v1",
        Wrapped(std::io::Error::other("Connection refused (os error 61)")),
    )
    .to_string();

    assert!(said.contains("Connection refused"), "the cause is what distinguishes the fixes: {said}");
    assert!(
        !said.contains("/v1/models"),
        "the path is stripped and must not come back in the detail: {said}"
    );
    assert!(!said.contains("error sending request"), "and the client's own wrapper says nothing: {said}");
}

#[test]
fn an_endpoint_that_is_not_running_says_to_start_it() {
    let said = message("http://127.0.0.1:11434/v1/models");

    assert!(said.contains("http://127.0.0.1:11434"), "{said}");
    assert!(!said.contains("/v1/models"), "the path a request used is noise: {said}");
    assert!(said.contains("Start the server"), "{said}");
    assert!(said.contains("rook models"), "and name the command that lists them: {said}");
}

#[test]
fn connection_resets_and_short_bodies_report_an_interrupted_exchange() {
    for (endpoint, reason) in [
        ("http://127.0.0.1:11434/v1", "Connection reset by peer (os error 54)"),
        ("http://127.0.0.1:11434/v1", "end of file before message length reached"),
        (
            "https://example.test/v1",
            "An existing connection was forcibly closed by the remote host. (os error 10054)",
        ),
    ] {
        let said = LlmError::unreachable(endpoint, Wrapped(std::io::Error::other(reason))).to_string();
        assert!(said.contains(reason), "{said}");
        assert!(said.contains("connection closed before the request finished"), "{said}");
        assert!(!said.contains("Nothing is listening"), "{said}");
        assert!(!said.contains("API key"), "{said}");
    }
}

#[test]
fn a_local_server_moved_off_the_usual_address_still_reads_as_local() {
    for endpoint in ["http://127.0.0.2:11434", "http://localhost:1234/v1", "http://[::1]:8080"] {
        assert!(message(endpoint).contains("Start the server"), "{endpoint} read as remote");
    }
}

#[test]
fn a_hosted_endpoint_is_told_to_check_the_network_and_the_key() {
    let said = message("https://api.anthropic.com/v1/messages");

    assert!(said.contains("https://api.anthropic.com"), "{said}");
    assert!(said.contains("API key"), "{said}");
    assert!(!said.contains("Start the server"), "nobody can start api.anthropic.com: {said}");
}

#[test]
fn an_empty_api_key_is_reported_as_unset_rather_than_sent() {
    unsafe { std::env::set_var("ANTHROPIC_API_KEY", "  ") };
    let Err(err) =
        rook_llm::from_spec_with("anthropic/claude-opus-5", std::time::Duration::from_secs(1), None)
    else {
        panic!("a blank key must not build a provider")
    };
    let err = err.to_string();
    unsafe { std::env::remove_var("ANTHROPIC_API_KEY") };

    assert!(err.contains("ANTHROPIC_API_KEY is not set"), "an exported blank is the usual slip: {err}");
    assert!(err.contains("ollama"), "and it should name a way out: {err}");
}

/// A server that answers by path and keeps answering, because finding out what
/// a refusal meant takes a second request to the same server.
async fn serve(routes: &'static [(&'static str, &'static str, &'static str)]) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let catalog_reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&catalog_reads);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut scratch = [0u8; 8192];
            let read = socket.read(&mut scratch).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&scratch[..read]).to_string();
            if head.starts_with("GET /v1/models ") {
                observed.fetch_add(1, Ordering::Relaxed);
            }
            let (status, body) = routes
                .iter()
                .find(|(path, _, _)| head.contains(path))
                .map(|(_, status, body)| (*status, *body))
                .unwrap_or(("404 Not Found", "{}"));
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (format!("http://{addr}/v1"), catalog_reads)
}

async fn ask(url: String, model: &str, provider_id: &str) -> LlmError {
    use rook_llm::openai::{Config, OpenAiCompatible};
    use rook_llm::{Provider, Request};

    let provider = OpenAiCompatible::new(provider_id, model, Config::new(url, None, 8192)).unwrap();
    provider.complete(Request::new(Vec::new())).await.unwrap_err()
}

/// The default spec names a model that has to be pulled first, so this is the
/// failure a new user with Ollama running actually hits.
#[tokio::test]
async fn a_model_the_server_does_not_have_is_told_what_it_does_have() {
    const ORIGINAL: &str =
        r#"{"error":{"message":"model 'qwen3-coder:30b' not found","type":"invalid_request_error"}}"#;
    let (url, catalog_reads) = serve(&[
        ("/chat/completions", "404 Not Found", ORIGINAL),
        ("/models", "200 OK", r#"{"data":[{"id":"llama3.2"},{"id":"qwen2.5-coder:7b"}]}"#),
    ])
    .await;

    let error = ask(url, "qwen3-coder:30b", "ollama/qwen3-coder:30b").await;
    assert!(matches!(error.terminal_cause(), LlmError::Status { status: 404, body, .. } if body == ORIGINAL));
    let said = error.to_string();
    assert!(said.contains("qwen3-coder:30b"), "names the one that is missing: {said}");
    assert!(said.contains("llama3.2") && said.contains("qwen2.5-coder:7b"), "and the ones present: {said}");
    assert!(said.contains("`[agent] model`"), "and what to change: {said}");
    assert!(said.contains(ORIGINAL), "the original provider error survives the diagnosis: {said}");
    assert_eq!(catalog_reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_server_with_nothing_pulled_says_so_rather_than_listing_nothing() {
    let (url, _) = serve(&[
        ("/chat/completions", "404 Not Found", r#"{"error":"model not found"}"#),
        ("/models", "200 OK", r#"{"data":[]}"#),
    ])
    .await;

    let said = ask(url, "qwen3-coder:30b", "test/model").await.to_string();
    assert!(said.contains("it has none"), "{said}");
}

#[tokio::test]
async fn a_base_url_that_serves_nothing_is_not_reported_as_a_missing_model() {
    let (url, catalog_reads) = serve(&[]).await;

    let said = ask(url, "qwen3-coder:30b", "test/model").await.to_string();
    assert!(!said.contains("no model"), "a guess dressed as a diagnosis: {said}");
    assert!(said.contains("404"), "{said}");
    assert_eq!(catalog_reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_failed_catalog_read_leaves_the_original_model_error_intact() {
    const ORIGINAL: &str = r#"{"error":{"code":"model_not_found","message":"Model not available."}}"#;
    let (url, catalog_reads) = serve(&[
        ("/chat/completions", "404 Not Found", ORIGINAL),
        ("/models", "403 Forbidden", r#"{"error":"Listing models is forbidden."}"#),
    ])
    .await;

    let error = ask(url, "one", "test/model").await;
    assert!(matches!(error, LlmError::Status { status: 404, body, .. } if body == ORIGINAL));
    assert_eq!(catalog_reads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_missing_chat_route_preserves_the_original_error_without_querying_models() {
    const ORIGINAL: &str = r#"{"error":{"code":"route_not_found","message":"Chat is disabled. See model_not_found troubleshooting."}}"#;
    let (url, catalog_reads) = serve(&[
        ("/chat/completions", "404 Not Found", ORIGINAL),
        ("/models", "200 OK", r#"{"data":[{"id":"other"}]}"#),
    ])
    .await;

    let error = ask(url, "one", "test/model").await;
    assert!(matches!(error, LlmError::Status { status: 404, body, .. } if body == ORIGINAL));
    assert_eq!(catalog_reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn an_advertised_ollama_alias_keeps_the_providers_model_error() {
    const ORIGINAL: &str =
        r#"{"error":{"code":"model_not_found","message":"Model temporarily unavailable to this route."}}"#;
    let (url, catalog_reads) = serve(&[
        ("/chat/completions", "404 Not Found", ORIGINAL),
        ("/models", "200 OK", r#"{"data":[{"id":"one:latest"}]}"#),
    ])
    .await;

    let error = ask(url, "one", "ollama/one").await;
    assert!(matches!(error, LlmError::Status { status: 404, body, .. } if body == ORIGINAL));
    assert_eq!(catalog_reads.load(Ordering::Relaxed), 1);
}

#[test]
fn an_unknown_provider_names_the_ones_that_exist() {
    let Err(err) = rook_llm::from_spec_with("googl/gemini-2.5-pro", std::time::Duration::from_secs(1), None)
    else {
        panic!("a typo must not resolve")
    };
    let said = err.to_string();
    assert!(said.contains("googl"), "{said}");
    for known in rook_llm::PROVIDERS {
        assert!(said.contains(known), "{known} is missing from the list: {said}");
    }
}

/// The list is prose about a `match`, so it drifts unless something checks.
#[test]
fn every_listed_provider_is_one_the_code_actually_dispatches() {
    for name in rook_llm::PROVIDERS {
        let spec = format!("{name}/some-model");
        // A missing key or endpoint is the environment's business, not the
        // question being asked here.
        let built = rook_llm::from_spec_with(&spec, std::time::Duration::from_secs(1), None);
        assert!(!matches!(built, Err(LlmError::UnknownProvider { .. })), "{name} is listed and not handled");
    }
}

/// The body here is LM Studio's, verbatim from a turn that ended on it. A 9B
/// would not load on a machine that had just loaded a 27B, so neither the name
/// nor the memory was at fault — and what rook printed was the provider's JSON
/// and nothing else, which points at none of the three.
#[test]
fn a_model_the_server_cannot_load_is_told_from_a_request_it_will_not_take() {
    let refused = |status: u16, body: &str| {
        LlmError::Status { status, body: body.to_string(), retry_after: None }.to_string()
    };

    let load = refused(
        400,
        r#"{"error":{"message":"Failed to load model \"qwen3.8-9b-heretic-uncensored\". Error: Failed to load model.","type":"invalid_request_error","param":"model","code":null}}"#,
    );
    assert!(load.contains("could not load it"), "it says what happened: {load}");
    assert!(load.contains("log"), "and where the reason is, which is not this reply: {load}");
    assert!(!load.contains("native_tools"), "and not the advice for a different 400: {load}");

    // The same words at the status llama.cpp's own server answers with, because
    // what they mean does not depend on which one said it.
    assert!(refused(500, "failed to load model").contains("could not load it"));

    // The case that was already here, unchanged by the one in front of it.
    let tools = refused(400, r#"{"error":{"message":"tools are not supported by this endpoint"}}"#);
    assert!(tools.contains("native_tools"), "a refused tool definition still names the setting: {tools}");

    // And a 400 that is neither gets no guess dressed up as advice.
    let neither = refused(400, r#"{"error":{"message":"context length exceeded"}}"#);
    assert!(!neither.contains("native_tools"), "nothing to offer here: {neither}");
    assert!(!neither.contains("could not load"), "nor here: {neither}");
}
