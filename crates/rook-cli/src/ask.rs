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
    let mut request = Request::new(messages);
    request.max_output_tokens = 4096;
    Ok(request)
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(
    instruction: Option<String>,
    prompt: Vec<String>,
    json: bool,
    mcp_stdio: bool,
    model: Option<String>,
) -> Result<()> {
    let mut text = prompt.join(" ");
    let mut remaining = 4;
    if mcp_stdio {
        ensure!(prompt.is_empty(), "MCP mode reads a framed question on stdin");
        let mut first = frame()?;
        if let Some(limit) = first.get("maxCalls") {
            remaining = limit
                .as_u64()
                .filter(|v| (1..=4).contains(v))
                .ok_or_else(|| anyhow::anyhow!("maxCalls must be between 1 and 4"))?;
        }
        text = serde_json::from_value(first["prompt"].take())?;
    } else if prompt.is_empty() {
        std::io::stdin().take(LIMIT as u64 + 1).read_to_string(&mut text)?;
    }
    let mut req = request(instruction, text)?;
    if mcp_stdio {
        req.tools = discover()?;
    }
    let config = rook_core::Config::load()?;
    let vault = rook_core::Vault::load()?;
    let name = model.as_deref().unwrap_or(&config.agent.model).trim();
    ensure!(!name.is_empty(), "empty model name");
    let endpoint = config.models.get(name).map(|m| m.endpoint.trim()).unwrap_or("");
    let diagnostic = |error: rook_llm::LlmError| {
        let route = if endpoint.is_empty() {
            format!("selected model {name:?}")
        } else {
            format!("selected model {name:?}, endpoint {endpoint:?}")
        };
        anyhow::anyhow!("{}", vault.redact(&format!("rook ask ({route}): {error}")))
    };
    let provider = rook_core::models::provider_for(&config, &vault, name).map_err(diagnostic)?;
    let mut next = 3;
    // Count all rounds, including calls preceding the final answer. A provider
    // that omits its counters must not look like a free completion.
    let mut usage = Some((0u64, 0u64));
    let response = loop {
        let completion = provider.complete_with_metadata(req.clone()).await.map_err(diagnostic)?;
        let response = completion.response;
        usage = usage.and_then(|(input, output)| {
            if !completion.usage_reported {
                return None;
            }
            let u = &response.usage;
            let cached = u64::from(u.cache_read_tokens) + u64::from(u.cache_write_tokens);
            let extra =
                if cached == 0 || completion.dispatch.as_ref()?.input_includes_cache { 0 } else { cached };
            Some((input + u64::from(u.input_tokens) + extra, output + u64::from(u.output_tokens)))
        });
        if !mcp_stdio || response.message.tool_calls.is_empty() {
            break response;
        }
        ensure!(remaining > 0, "model requested tools during final answer");
        ensure!(response.stop_reason.allows_tool_calls(), "incomplete tool call");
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
            let result: rook_mcp::ToolResult = serde_json::from_value(rpc(
                next,
                "tools/call",
                json!({"name":call.name,"arguments":call.arguments}),
            )?)?;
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
    ensure!(
        response.stop_reason == StopReason::EndTurn && response.message.tool_calls.is_empty(),
        "incomplete response"
    );
    let answer = vault.redact(&response.message.content);
    if json || mcp_stdio {
        let usage = usage.map(|(input, output)| json!({"input":input,"output":output}));
        println!("{}", json!({"answer":answer,"usage":usage}));
    } else {
        println!("{answer}");
    }
    Ok(())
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
