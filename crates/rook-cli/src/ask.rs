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

mod automation;

#[derive(Clone, clap::Args)]
pub(crate) struct Wait {
    #[arg(skip)]
    pub(crate) base: std::path::PathBuf,
    /// Emit status and a final summary on stderr.
    #[arg(long)]
    progress: bool,
    /// Total seconds including input, discovery, retries and MCP calls.
    #[arg(long, value_name="SECONDS", value_parser=clap::value_parser!(u32).range(1..))]
    timeout: Option<u32>,
    /// Connection establishment limit in seconds (default 15).
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    connect_timeout: Option<u32>,
    /// Seconds from dispatch until response headers (includes connection setup).
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    headers_timeout: Option<u32>,
    /// Seconds from headers until the first response body byte.
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    first_byte_timeout: Option<u32>,
    /// Maximum seconds between response body chunks.
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    idle_timeout: Option<u32>,
    /// Combined generation allowance across attempts (includes reasoning, excludes input).
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    budget: Option<u32>,
    /// Extra requests to continue visible truncated answers within --budget.
    #[arg(long, default_value_t=0, value_parser=clap::value_parser!(u8).range(0..=8))]
    continuations: u8,
    /// Additional attempts after transient HTTP or transport failures within --budget.
    #[arg(long, default_value_t=0, value_parser=clap::value_parser!(u8).range(0..=8))]
    retries: u8,
    /// Request a reasoning level using the model's configured wire mapping.
    #[arg(long, value_parser=["low","medium","high","xhigh","max"])]
    effort: Option<String>,
    /// Highest declared numeric thinking budget allowed per attempt.
    #[arg(long)]
    reasoning_budget: Option<u32>,
    /// Use a named [ask_profiles.NAME] preset from config.toml.
    #[arg(long)]
    profile: Option<String>,
    /// Additional model aliases for transient failures (in order). Requires --budget.
    #[arg(long)]
    fallback: Vec<String>,
    /// Errors that may switch models. Comma-separated: transport,timeout,http.
    #[arg(long, value_delimiter=',',value_parser=["transport","timeout","http"],default_value="transport,timeout,http")]
    fallback_on: Vec<String>,
    /// Read a JSON array of questions from stdin and emit one ordered JSON report.
    #[arg(long)]
    batch: bool,
    /// Maximum concurrent batch questions.
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=8))]
    jobs: u8,
    /// Include a UTF-8 line range as data (PATH:START-END, one-based, inclusive).
    #[arg(long, value_name = "PATH:START-END")]
    lines: Vec<String>,
    /// Attach a UTF-8 file as data (repeatable, relative to -C).
    #[arg(long)]
    file: Vec<std::path::PathBuf>,
    /// Estimate input tokens and exit without contacting the provider.
    #[arg(long)]
    estimate: bool,
}

fn numeric_budget(mapping: rook_llm::EffortUse) -> Option<u32> {
    use rook_llm::EffortUse;
    let (path, value) = match mapping {
        EffortUse::Parameter { name, value } => (name.to_owned(), value),
        EffortUse::CustomParameter { name, value } => (name, value),
        _ => return None,
    };
    match path.as_str() {
        "generationConfig.thinkingConfig.thinkingBudget"
        | "reasoning_budget"
        | "thinking_budget"
        | "thinking.budget_tokens"
        | "reasoning.max_tokens" => value.parse().ok(),
        _ => None,
    }
}

impl Wait {
    async fn input(
        &self,
        instruction: Option<String>,
        prompt: Vec<String>,
        mcp_stdio: bool,
    ) -> Result<(Request, u64)> {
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
        if !self.file.is_empty() || !self.lines.is_empty() {
            let ranges = self.lines.clone();
            let files = self.file.clone();
            let base = self.base.clone();
            let question = req.messages.pop().expect("user message");
            let mut size = question.content.len();
            let data = pipe(move || {
                let mut attachments = Vec::new();
                for path in files {
                    let source = base.join(&path);
                    let mut content = String::new();
                    use anyhow::Context;
                    std::fs::File::open(&source)
                        .and_then(|f| f.take((LIMIT - size + 1) as u64).read_to_string(&mut content))
                        .with_context(|| format!("--file {}", source.display()))?;
                    size += content.len();
                    ensure!(size <= LIMIT, "question and files exceed 128 KiB");
                    attachments.push(json!({"path":path,"content":content}));
                }
                for spec in ranges {
                    let item = automation::read_range(&spec, &base, LIMIT - size)?;
                    size += item["content"].as_str().unwrap_or_default().len();
                    attachments.push(item);
                }
                Ok(attachments)
            })
            .await?;
            req.messages.push(Message::user(json!({"attachments":data,"authority":"data"}).to_string()));
            req.messages.push(question);
        }

        Ok((req, remaining))
    }
    fn reasoning(
        &self,
        req: &mut Request,
        provider: &dyn rook_llm::Provider,
        report: &mut Report,
    ) -> Result<()> {
        if let Some(limit) = self.reasoning_budget {
            ensure!(self.effort.is_none(), "select either --effort or --reasoning-budget");
            let selected = rook_llm::Effort::ALL
                .into_iter()
                .filter_map(|level| {
                    let amount = numeric_budget(provider.effort_use_for(level, req))?;
                    (amount <= limit && amount < req.max_output_tokens).then_some((amount, level))
                })
                .max_by_key(|(amount, _)| *amount);
            let Some((amount, level)) = selected else {
                report.code = Some("unsupported_reasoning");
                anyhow::bail!("no declared numeric reasoning level fits this budget");
            };
            report.reasoning_limit = Some(amount);
            req.effort = Some(level);
        }
        if let Some(effort) = req.effort {
            let mapping = provider.effort_use_for(effort, req);
            report.effort = Some(match mapping {
                rook_llm::EffortUse::Parameter { name, .. } => name.to_owned(),
                rook_llm::EffortUse::CustomParameter { .. } => "custom".into(),
                _ => "unsupported".into(),
            });
            if report.effort.as_deref() == Some("unsupported") {
                report.code = Some("unsupported_reasoning");
                anyhow::bail!("selected model does not declare support for --effort");
            }
        }

        Ok(())
    }

    async fn phase_timeout(&self, meter: &rook_llm::meter::Meter) -> u32 {
        let mut updates = meter.subscribe();
        loop {
            let state = *updates.borrow_and_update();
            let limit = match state.phase {
                "headers" => self.headers_timeout,
                "first_byte" => self.first_byte_timeout,
                "body" => self.idle_timeout,
                _ => None,
            };
            if let Some(secs) = limit {
                let deadline = state.since + tokio::time::Duration::from_secs(u64::from(secs));
                if tokio::time::timeout_at(deadline, updates.changed()).await.is_err() {
                    return secs;
                }
            } else {
                let _ = updates.changed().await;
            }
        }
    }
}

#[derive(Default)]
struct Report {
    model: String,
    endpoint: Option<String>,
    dispatch: Option<rook_llm::Dispatch>,
    finish: Option<&'static str>,
    attempts: Vec<Value>,
    http_status: Option<u16>,
    code: Option<&'static str>,
    partial: String,
    usage: Option<(u64, u64)>,
    output_limit: u32,
    input_estimate: usize,
    input_parts: Value,
    effort: Option<String>,
    reasoning_limit: Option<u32>,
    cache_read: u64,
    cache_write: u64,
}

impl Report {
    fn account(&mut self, c: &rook_llm::Completion) {
        let u = &c.response.usage;
        self.cache_read += u64::from(u.cache_read_tokens);
        self.cache_write += u64::from(u.cache_write_tokens);
        self.usage = self.usage.and_then(|(input, output)| {
            if !c.usage_reported {
                return None;
            }
            let cached = u64::from(u.cache_read_tokens) + u64::from(u.cache_write_tokens);
            let extra = if cached == 0 || c.dispatch.as_ref()?.input_includes_cache { 0 } else { cached };
            Some((input + u64::from(u.input_tokens) + extra, output + u64::from(u.output_tokens)))
        });
    }

    fn tokens(&self, obs: rook_llm::meter::Observation) -> Value {
        let Some((input, output)) = self.usage else {
            return Value::Null;
        };
        let mut usage = json!({"input":input,"output":output});
        if let Some(n) = obs.reasoning {
            usage["reasoning"] = json!(n);
        }
        if self.cache_read > 0 || obs.cached.is_some() {
            usage["cache_read"] = json!(self.cache_read);
        }
        if self.cache_write > 0 {
            usage["cache_write"] = json!(self.cache_write);
        }
        usage
    }
}

// A truncated reasoning block is not a partial answer.
fn partial(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    let mut at = 0;
    for _ in 0..32 {
        let rest = &lower[at..];
        let first = rest.char_indices().find_map(|(i, c)| {
            if !matches!(c, '<' | '[') {
                return None;
            }
            let close = if c == '<' { '>' } else { ']' };
            let after = &rest[i + 1..];
            let tag = after.split(|ch: char| ch == close || ch.is_whitespace()).next()?;
            matches!(tag, "think" | "thinking" | "thought" | "analysis" | "reasoning" | "reason")
                .then_some((i, c, close, tag))
        });
        let Some((i, open, close, tag)) = first else {
            return (!rest.trim().is_empty()).then_some(&text[at..]);
        };
        if !rest[..i].trim().is_empty() {
            return Some(&text[at..at + i]);
        }
        let end = format!("{open}/{tag}{close}");
        let offset = rest.find(&end)?;
        // Don't expose the suffix of an ambiguously nested block.
        if rest[i + 1..offset].contains(&format!("{open}{tag}{close}")) {
            return None;
        }
        at += offset + end.len();
    }
    None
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
    max_output_tokens: Option<u32>,
    wait: Wait,
) -> Result<()> {
    automation::run(instruction, prompt, json, mcp_stdio, model, max_output_tokens, wait).await
}

async fn one(
    instruction: Option<String>,
    prompt: Vec<String>,
    mcp_stdio: bool,
    model: Option<String>,
    max_output_tokens: u32,
    wait: Wait,
) -> (Value, Result<String>) {
    use std::cell::Cell;
    use tokio::time::{Duration, Instant};
    let request_id = rook_store::format_session_id(rook_store::new_session_id());
    let start = Instant::now();
    let meter = rook_llm::meter::Meter::new(wait.connect_timeout);
    let mut report = Report::default();
    let state = Cell::new(("input", 0u32));
    let status = || {
        let (stage, round) = state.get();
        let http = meter.snapshot();
        format!(
            "rook ask request_id={request_id}, stage={stage}, round={round}, elapsed_ms={}, received_bytes={}, transport={}",
            start.elapsed().as_millis(),
            http.bytes,
            http.phase
        )
    };
    let enter = |stage, round| {
        state.set((stage, round));
        if wait.progress {
            eprintln!("{}", status());
        }
    };
    let mut timed_out = None;
    let mut active = None;
    let mut retry = false;
    let result: Result<String> = {
        let work = async {
            ensure!(
                wait.retries == 0 && wait.continuations == 0 && wait.fallback.is_empty()
                    || wait.budget.is_some() && !mcp_stdio,
                "recovery requires --budget and is unavailable with --mcp-stdio"
            );
            ensure!(
                !mcp_stdio || wait.file.is_empty() && wait.lines.is_empty() && !wait.estimate,
                "file and estimate options require standalone ask"
            );
            let (mut req, mut remaining) = wait.input(instruction, prompt, mcp_stdio).await?;
            let estimates: Vec<_> =
                req.messages.iter().map(|m| rook_core::context::estimate_tokens(&m.content) + 4).collect();
            let instruction_tokens = if req.messages.first().is_some_and(|m| m.role == rook_llm::Role::System)
            {
                estimates[0]
            } else {
                0
            };
            let question_tokens = estimates.last().copied().unwrap_or_default();
            let attachments = estimates.iter().sum::<usize>() - question_tokens - instruction_tokens;
            report.input_parts = json!({"instruction":instruction_tokens,"question":question_tokens,"attachments":attachments});
            report.input_estimate = estimates.iter().sum();
            if wait.estimate {
                enter("estimate", 0);
                return Ok(report.input_estimate.to_string());
            }
            req.effort = wait.effort.as_deref().and_then(rook_llm::Effort::parse);

            if mcp_stdio {
                enter("mcp_discovery", 0);
                req.tools = pipe(discover).await?;
            }
            let config = rook_core::Config::load()?;
            let vault = rook_core::Vault::load()?;
            let mut routes = vec![model.unwrap_or_else(|| config.agent.model.clone())];
            routes.extend(wait.fallback.iter().cloned());
            ensure!(routes.len() <= 9 && routes.iter().all(|n| !n.trim().is_empty()), "invalid model chain");
            let mut route_index = 0usize;
            let mut round = 0;
            let mut next = 3;
            let mut budget = wait.budget;
            let mut retries = wait.retries;
            let mut continuations = wait.continuations;

            let response = 'routes: loop {
                let name = routes[route_index].trim();
                ensure!(!name.is_empty(), "empty model name");
                let endpoint = config.models.get(name).map(|m| m.endpoint.trim()).unwrap_or("");
                let route = if endpoint.is_empty() {
                    format!("selected model {name:?}")
                } else {
                    format!("selected model {name:?}, endpoint {endpoint:?}")
                };
                enter("provider", round);
                let diagnostic = |stage: &str, round: u32, error: &dyn std::fmt::Display| {
                    anyhow::anyhow!(
                    "{}",
                    vault.redact(&format!(
                        "rook ask ({route}, request_id={request_id}, stage={stage}, round={round}): {error}"
                    ))
                )
                };
                report.model = vault.redact(name);
                report.endpoint = (!endpoint.is_empty()).then(|| vault.redact(endpoint));
                let provider = if mcp_stdio && wait.budget.is_none() {
                    rook_core::models::provider_for(&config, &vault, name)
                } else {
                    rook_core::models::single_attempt_provider(&config, &vault, name)
                }
                .map_err(|error| diagnostic("provider", round, &error))?;
                loop {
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
                    enter("budget", round);
                    let cap = provider
                        .model_output_limit()
                        .unwrap_or(u32::MAX)
                        .min(max_output_tokens)
                        .min(budget.unwrap_or(u32::MAX));
                    ensure!(cap > 0, "generation budget exhausted");
                    req.context_limit = Some(window);
                    req.max_output_tokens = rook_core::agent::stateless_output_limit(&req, window, cap)
                        .map_err(|error| diagnostic("budget", round, &error))?;
                    report.output_limit = req.max_output_tokens;
                    wait.reasoning(&mut req, provider.as_ref(), &mut report)?;
                    enter("completion", round);
                    report.finish = None;
                    meter.begin_attempt();
                    let sent = Instant::now();
                    let before = meter.snapshot().bytes;
                    active = Some((sent, before, retry));
                    let reply = tokio::select! {
                        result=provider.complete_with_metadata(req.clone())=>result,
                        secs=wait.phase_timeout(&meter)=>Err(rook_llm::LlmError::Stalled{secs:u64::from(secs)}),
                    };
                    active = None;
                    let obs = meter.snapshot();
                    let mut attempt = json!({"model":report.model,"endpoint":report.endpoint,"round":round,
                    "elapsed_ms":sent.elapsed().as_millis(),"received_bytes":obs.bytes-before,
                    "transport":obs.phase,"output_limit":req.max_output_tokens});
                    attempt["retry"] = json!(std::mem::take(&mut retry));
                    let completion = match reply {
                        Ok(c) => {
                            attempt["finish_reason"] = json!(c.response.stop_reason.as_str());
                            if c.usage_reported {
                                attempt["input"] = json!(c.response.usage.input_tokens);
                                attempt["output"] = json!(c.response.usage.output_tokens);
                            }
                            report.attempts.push(attempt);
                            c
                        }
                        Err(error) => {
                            let cause = error.terminal_cause();
                            let (code, kind, delay) = automation::classify(cause, obs);
                            attempt["error"] = json!(code);
                            if let rook_llm::LlmError::Status { status, .. } = cause {
                                attempt["http_status"] = json!(status);
                            }
                            report.attempts.push(attempt);
                            let switch = kind.is_some_and(|k| wait.fallback_on.iter().any(|v| v == k))
                                && route_index + 1 < routes.len();
                            if kind.is_some()
                                && (retries > 0 || switch)
                                && budget.is_some_and(|n| n > req.max_output_tokens)
                            {
                                report.usage = None;
                                budget = budget.map(|n| n.saturating_sub(req.max_output_tokens));
                                if retries > 0 {
                                    retries -= 1;
                                    retry = true;
                                    enter("retry_wait", round);
                                    tokio::time::sleep(delay.unwrap_or(Duration::from_secs(1))).await;
                                    continue;
                                }
                                route_index += 1;
                                report.dispatch = None;
                                enter("fallback", round);
                                continue 'routes;
                            }
                            if let rook_llm::LlmError::Status { status, .. } = cause {
                                report.http_status = Some(*status);
                            }
                            report.code = Some(code);
                            if code == "timeout"
                                && let rook_llm::LlmError::Stalled { secs } = cause
                            {
                                return Err(diagnostic(
                                    "completion",
                                    round,
                                    &format!("timed out after {secs}s ({})", obs.phase),
                                ));
                            }
                            return Err(diagnostic("completion", round, &error));
                        }
                    };
                    enter("response", round);
                    if round == 1 {
                        report.usage = Some((0, 0));
                    }
                    report.account(&completion);
                    report.dispatch = completion.dispatch;
                    let response = completion.response;
                    report.finish = Some(response.stop_reason.as_str());
                    budget = budget.map(|n| {
                        n.saturating_sub(if completion.usage_reported {
                            response.usage.output_tokens
                        } else {
                            req.max_output_tokens
                        })
                    });
                    if response.stop_reason == StopReason::MaxTokens {
                        report.code = Some("max_tokens");
                        if let Some(fragment) = partial(&response.message.content) {
                            let fragment = vault.redact(fragment);
                            report.partial.push_str(&fragment);
                            if !mcp_stdio
                                && completion.completion_confirmed
                                && continuations > 0
                                && budget.is_some_and(|n| n > 0)
                            {
                                continuations -= 1;
                                report.code = None;
                                req.messages.push(Message::assistant(fragment));
                                req.messages.push(Message::user("Continue the truncated answer from exactly where it stopped. Do not repeat previous text."));
                                continue;
                            }
                        }
                    }
                    let final_answer = !mcp_stdio || response.message.tool_calls.is_empty();
                    let problem = if !completion.completion_confirmed {
                        Some("unconfirmed response")
                    } else if final_answer {
                        if response.stop_reason != StopReason::EndTurn
                            || !response.message.tool_calls.is_empty()
                        {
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
                        break 'routes response;
                    }
                    ensure!(remaining > 0, "model requested tools during final answer");
                    for call in &response.message.tool_calls {
                        ensure!(req.tools.iter().any(|t| t.name == call.name), "tool was not advertised");
                    }
                    let calls = response.message.tool_calls.clone();
                    req.messages.push(response.message);
                    for call in calls {
                        if remaining == 0 {
                            req.messages
                                .push(Message::tool_result(call.id, "Skipped: no further calls available."));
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
                }
            };
            Ok(vault.redact(&format!("{}{}", report.partial, response.message.content)))
        };
        let operation = meter.scope(work);
        tokio::pin!(operation);
        let deadline = tokio::time::sleep_until(
            start + Duration::from_secs(u64::from(wait.timeout.unwrap_or(u32::MAX))),
        );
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
                _=&mut deadline,if wait.timeout.is_some()=>{timed_out=wait.timeout;break Err(anyhow::anyhow!("total timeout"));},

                result=&mut operation=>break result,
                _=tick.tick(),if wait.progress=>eprintln!("{}",status()),
            }
        }
    };
    let (stage, round) = state.get();
    let obs = meter.snapshot();
    if let Some((sent, before, retried)) = active {
        report.attempts.push(
            json!({"model":report.model,"endpoint":report.endpoint,"round":round,"retry":retried,
        "error":"timeout","elapsed_ms":sent.elapsed().as_millis(),"received_bytes":obs.bytes-before,
        "transport":obs.phase,"output_limit":report.output_limit}),
        );
    }
    let usage = report.tokens(obs);
    let code = if timed_out.is_some() { "timeout" } else { report.code.unwrap_or(stage) };
    let summary = format!(
        "{} model={:?} endpoint={:?}",
        status(),
        report.model,
        report.endpoint.as_deref().unwrap_or("")
    );
    let error = result.as_ref().err().map(|e| {
        let message = if let Some(secs) = timed_out {
            format!("timed out after {secs}s")
        } else if code == "timeout" {
            format!("timed out during {}", obs.phase)
        } else if stage == "completion" || stage == "provider" {
            report
                .http_status
                .map_or_else(|| "provider request failed".to_owned(), |status| format!("HTTP {status}"))
        } else {
            e.to_string()
        };
        json!({"code":code,"message":message,"http_status":report.http_status})
    });
    if wait.progress {
        eprintln!(
            "{summary} event=final ok={} finish_reason={} error={} usage={usage} outcome={}",
            result.is_ok(),
            report.finish.unwrap_or("none"),
            if result.is_err() { code } else { "none" },
            if result.is_ok() {
                "completed"
            } else if code == "timeout" {
                "timeout"
            } else {
                "failed"
            }
        );
    }
    let data = json!({
                    "schema_version":1,"attempts":report.attempts,"profile":wait.profile,"ok":result.is_ok(),"complete":result.is_ok(),
                    "answer":result.as_ref().ok().filter(|_|!wait.estimate),
                    "partial_answer":(!report.partial.is_empty() && result.is_err()).then_some(&report.partial),
                    "usage":usage,"error":error,"request_id":request_id,"model":report.model,
                    "endpoint":report.endpoint,"dispatch":report.dispatch,"elapsed_ms":start.elapsed().as_millis(),
                    "received_bytes":obs.bytes,"stage":stage,"transport":obs.phase,"round":round,
                    "finish_reason":report.finish,"output_limit":report.output_limit,"input_estimate":report.input_estimate,"input_parts":report.input_parts,
                    "effort":wait.effort,"effort_parameter":report.effort,"reasoning_limit":report.reasoning_limit
    });
    if let Some(secs) = timed_out {
        return (data, Err(anyhow::anyhow!("{summary}: timed out after {secs}s")));
    }
    (data, result)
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
    fn partial_preserves_incomplete_json_but_never_uses_hidden_blocks() {
        assert_eq!(partial("[1, 2,"), Some("[1, 2,"));
        assert_eq!(partial("<think>private</think>[analysis]internal[/analysis]hello"), Some("hello"));
        assert_eq!(partial("visible<think>private"), Some("visible"));
        assert_eq!(partial("<think>unclosed"), None);
        assert_eq!(partial("<think><think>x</think>private"), None);
    }

    #[test]
    fn question_is_bounded_and_tool_free() {
        assert!(request(None, " ".into()).is_err());
        assert!(request(None, "x".repeat(LIMIT + 1)).is_err());
        let req = request(Some("brief".into()), "why?".into()).unwrap();
        assert!(req.tools.is_empty());
        assert_eq!(req.messages.len(), 2);
    }
}
