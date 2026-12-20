//! Stateless completion. Only an explicitly connected parent can offer tools.
use anyhow::{Result, ensure};
use rook_llm::{Message, Request, StopReason};
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};

const LIMIT: usize = 128 * 1024;

fn request(instruction: Option<String>, prompt: String) -> Result<Request> {
    ensure!(!prompt.trim().is_empty(), "empty question");
    ensure!(prompt.len() <= LIMIT, "question exceeds 128 KiB");
    let mut messages = Vec::new();
    if let Some(text) = instruction {
        messages.push(Message::system(text));
    }
    messages.push(Message::user(prompt));
    Ok(Request::new(messages))
}

#[derive(clap::Args)]
pub(crate) struct Wait {
    /// Report stage, round, elapsed time and received HTTP body bytes on stderr.
    #[arg(long)]
    progress: bool,
    /// Total time limit for input, discovery, all model requests and MCP calls.
    #[arg(long, value_name="SECONDS", value_parser=clap::value_parser!(u32).range(1..))]
    timeout: Option<u32>,
}

// A blocking stdin read cannot be cancelled. A runtime blocking worker would
// keep the CLI alive on shutdown even after the deadline had fired.
async fn pipe<T: Send + 'static>(operation: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new().name("ask-stdio".into()).spawn(move || {
        let _ = send.send(operation());
    })?;
    receive.await?
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(
    instruction: Option<String>,
    prompt: Vec<String>,
    json: bool,
    mcp_stdio: bool,
    model: Option<String>,
    max_output_tokens: u32,
    wait: Wait,
) -> Result<()> {
    use std::cell::Cell;
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    use tokio::time::{Duration, Instant};
    let request_id = rook_store::format_session_id(rook_store::new_session_id());
    let start = Instant::now();
    let received = Arc::new(AtomicU64::default());
    let state = Cell::new(("input", 0u32));
    let status = || {
        let (stage, round) = state.get();
        format!(
            "rook ask request_id={request_id}, stage={stage}, round={round}, elapsed_ms={}, received_bytes={}",
            start.elapsed().as_millis(),
            received.load(Ordering::Relaxed)
        )
    };
    let enter = |stage, round| {
        state.set((stage, round));
        if wait.progress {
            eprintln!("{}", status());
        }
    };
    let work = async {
        let mut text = prompt.join(" ");
        let mut remaining = 4;
        if mcp_stdio {
            ensure!(prompt.is_empty(), "MCP mode reads a framed question on stdin");
            let mut first = pipe(frame).await?;
            if let Some(limit) = first.get("maxCalls") {
                remaining = limit
                    .as_u64()
                    .filter(|v| (1..=4).contains(v))
                    .ok_or_else(|| anyhow::anyhow!("maxCalls must be between 1 and 4"))?;
            }
            text = serde_json::from_value(first["prompt"].take())?;
        } else if prompt.is_empty() {
            text = pipe(|| {
                let mut input = String::new();
                std::io::stdin().take(LIMIT as u64 + 1).read_to_string(&mut input)?;
                Ok(input)
            })
            .await?;
        }
        let mut req = request(instruction, text)?;
        if mcp_stdio {
            enter("mcp_discovery", 0);
            req.tools = pipe(discover).await?;
        }
        let config = rook_core::Config::load()?;
        let vault = rook_core::Vault::load()?;
        let name = model.as_deref().unwrap_or(&config.agent.model).trim();
        ensure!(!name.is_empty(), "empty model name");
        let endpoint = config.models.get(name).map(|m| m.endpoint.trim()).unwrap_or("");
        let route = if endpoint.is_empty() {
            format!("selected model {name:?}")
        } else {
            format!("selected model {name:?}, endpoint {endpoint:?}")
        };
        enter("provider", 0);
        let diagnostic = |stage: &str, round: u32, error: &dyn std::fmt::Display| {
            anyhow::anyhow!(
                "{}",
                vault.redact(&format!(
                    "rook ask ({route}, request_id={request_id}, stage={stage}, round={round}): {error}"
                ))
            )
        };
        let provider = rook_core::models::provider_for(&config, &vault, name)
            .map_err(|error| diagnostic("provider", 0, &error))?;
        let mut round = 0;
        let mut next = 3;
        // Count all rounds, including calls preceding the final answer. A provider
        // that omits its counters must not look like a free completion.
        let mut usage = Some((0u64, 0u64));
        let response = loop {
            round += 1;
            let discovered = if provider.live_context_window() {
                enter("discovery", round);
                provider.discover_context_window(config.model_catalog.limits).await.ok().flatten()
            } else {
                None
            };
            let window = discovered
                .into_iter()
                .chain(provider.known_context_window())
                .filter(|&n| n > 0)
                .min()
                .unwrap_or_else(|| provider.context_window());
            let cap = provider.model_output_limit().map_or(max_output_tokens, |n| n.min(max_output_tokens));
            req.max_output_tokens = rook_core::agent::stateless_output_limit(&req, window, cap)
                .map_err(|error| diagnostic("budget", round, &error))?;
            enter("completion", round);
            let completion = provider
                .complete_with_metadata(req.clone())
                .await
                .map_err(|error| diagnostic("completion", round, &error))?;
            let response = completion.response;
            usage = usage.and_then(|(input, output)| {
                if !completion.usage_reported {
                    return None;
                }
                let u = &response.usage;
                let cached = u64::from(u.cache_read_tokens) + u64::from(u.cache_write_tokens);
                let extra = if cached == 0 || completion.dispatch.as_ref()?.input_includes_cache {
                    0
                } else {
                    cached
                };
                Some((input + u64::from(u.input_tokens) + extra, output + u64::from(u.output_tokens)))
            });
            let final_answer = !mcp_stdio || response.message.tool_calls.is_empty();
            let problem = if !completion.completion_confirmed {
                Some("unconfirmed response")
            } else if final_answer {
                if response.stop_reason != StopReason::EndTurn || !response.message.tool_calls.is_empty() {
                    Some("incomplete response")
                } else if !response.message.has_visible_text() {
                    Some("empty answer")
                } else {
                    None
                }
            } else if !response.stop_reason.allows_tool_calls() {
                Some("incomplete tool call")
            } else {
                None
            };
            if let Some(problem) = problem {
                let hint = if response.stop_reason == StopReason::MaxTokens {
                    ". Try --max-output-tokens with a larger value if context allows, or shorten the question"
                } else {
                    ""
                };
                return Err(diagnostic(
                    "response",
                    round,
                    &format_args!(
                        "{problem} (stop reason {:?}, tool calls {}, output limit {}){hint}",
                        response.stop_reason,
                        response.message.tool_calls.len(),
                        req.max_output_tokens
                    ),
                ));
            }
            if final_answer {
                break response;
            }
            ensure!(remaining > 0, "model requested tools during final answer");
            for call in &response.message.tool_calls {
                ensure!(req.tools.iter().any(|t| t.name == call.name), "tool was not advertised");
            }
            let calls = response.message.tool_calls.clone();
            req.messages.push(response.message);
            for call in calls {
                if remaining == 0 {
                    req.messages.push(Message::tool_result(call.id, "Skipped: no further calls available."));
                    continue;
                }
                remaining -= 1;
                enter("mcp_call", round);
                let params = json!({"name":call.name,"arguments":call.arguments});
                let result: rook_mcp::ToolResult =
                    serde_json::from_value(pipe(move || rpc(next, "tools/call", params)).await?)?;
                let text = vault.redact(&result.to_text());
                req.messages.push(Message::tool_result(
                    call.id,
                    if result.is_error { format!("Tool error: {text}") } else { text },
                ));
                next += 1;
            }
            if remaining == 0 {
                req.tools.clear();
                req.messages.push(Message::user("Tool use is complete. Use the results above and give your answer in the originally requested format. Do not request further tools."));
            }
        };
        enter("response", round);
        let answer = vault.redact(&response.message.content);
        if json || mcp_stdio {
            let usage = usage.map(|(input, output)| json!({"input":input,"output":output}));
            println!("{}", json!({"answer":answer,"usage":usage}));
        } else {
            println!("{answer}");
        }
        Ok(())
    };
    let operation = rook_llm::with_response_meter(received.clone(), work);
    tokio::pin!(operation);
    let deadline =
        tokio::time::sleep_until(start + Duration::from_secs(u64::from(wait.timeout.unwrap_or(u32::MAX))));
    tokio::pin!(deadline);
    let period = Duration::from_secs(2);
    let mut tick = tokio::time::interval_at(start + period, period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    if wait.progress {
        eprintln!("{}", status());
    }
    loop {
        tokio::select! {
            biased;
            _ = &mut deadline, if wait.timeout.is_some() => anyhow::bail!("{}: timed out after {}s",status(),wait.timeout.unwrap_or_default()),
            result = &mut operation => return result,
            _ = tick.tick(), if wait.progress => eprintln!("{}",status()),
        }
    }
}

/// A policy probe for scripts. The command never reaches a shell or the model.
pub(crate) fn check_command(stance: Option<String>, json: bool) -> Result<()> {
    use rook_tools::policy::{Decision, Policy, Risk, Stance};
    let mut line = String::new();
    std::io::stdin().take(LIMIT as u64 + 1).read_to_string(&mut line)?;
    ensure!(line.len() <= LIMIT, "command exceeds 128 KiB");
    let line = line.strip_suffix('\n').unwrap_or(&line);
    ensure!(!line.trim().is_empty() && !line.contains(['\n', '\r', '\0']), "expected one command");
    let sandbox = rook_core::Config::load()?.sandbox;
    let mut stance = match stance {
        None => sandbox.stance,
        Some(name) => Stance::parse(&name).ok_or_else(|| anyhow::anyhow!("unknown stance: {name}"))?,
    };
    if sandbox.stance == Stance::ReadOnly {
        stance = Stance::ReadOnly;
    }
    let (policy, errors) = Policy::compile(stance, &sandbox.allow, &sandbox.ask, &sandbox.deny);
    ensure!(errors.is_empty(), "invalid policy: {}", errors.join("; "));
    let (decision, reason) = match policy.decide(&Risk::Execute(line.to_owned())) {
        Decision::Allow => ("allow", None),
        Decision::Ask => ("ask", None),
        Decision::Deny(reason) => ("deny", Some(reason)),
    };
    if json {
        println!("{}", serde_json::json!({"decision":decision, "reason":reason, "stance":stance.as_str()}));
    } else {
        println!("{decision}");
    }
    Ok(())
}

// A parent can host MCP on the child's pipes without listening on a port.
// No configured servers, local tools or session state are loaded here.
fn frame() -> Result<Value> {
    let mut line = String::new();
    std::io::stdin().lock().take(4 * LIMIT as u64 + 1).read_line(&mut line)?;
    ensure!(line.ends_with('\n') && line.len() <= 4 * LIMIT, "invalid parent frame");
    Ok(serde_json::from_str(&line)?)
}
fn rpc(id: u64, method: &str, params: Value) -> Result<Value> {
    let msg = rook_mcp::protocol::Request { jsonrpc: "2.0", id, method, params: Some(params) };
    println!("{}", serde_json::to_string(&msg)?);
    std::io::stdout().flush()?;
    let mut reply = frame()?;
    ensure!(
        reply["jsonrpc"] == "2.0"
            && reply["id"] == id
            && reply.get("result").is_some()
            && reply.get("error").is_none(),
        "MCP {method} failed"
    );
    Ok(reply["result"].take())
}
fn discover() -> Result<Vec<rook_llm::ToolSpec>> {
    let info = rpc(
        1,
        "initialize",
        json!({"protocolVersion":rook_mcp::PROTOCOL_VERSION,"capabilities":{},"clientInfo":{"name":"rook","version":env!("CARGO_PKG_VERSION")}}),
    )?;
    ensure!(
        info["protocolVersion"] == rook_mcp::PROTOCOL_VERSION && info["capabilities"]["tools"].is_object(),
        "unsupported MCP parent"
    );
    println!("{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let tools: Vec<rook_mcp::ToolDescriptor> =
        serde_json::from_value(rpc(2, "tools/list", json!({}))?["tools"].take())?;
    ensure!(tools.len() <= 32, "too many MCP tools");
    Ok(tools
        .into_iter()
        .map(|t| rook_llm::ToolSpec { name: t.name, description: t.description, parameters: t.input_schema })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn question_is_bounded_and_tool_free() {
        assert!(request(None, " ".into()).is_err());
        assert!(request(None, "x".repeat(LIMIT + 1)).is_err());
        let req = request(Some("brief".into()), "why?".into()).unwrap();
        assert!(req.tools.is_empty());
        assert_eq!(req.messages.len(), 2);
    }
}
