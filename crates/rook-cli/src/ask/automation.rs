use super::{LIMIT, Wait, one, pipe};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::io::{BufRead, Read};
use std::time::Duration;

pub(super) fn classify(
    error: &rook_llm::LlmError,
    obs: rook_llm::meter::Observation,
) -> (&'static str, Option<&'static str>, Option<Duration>) {
    use rook_llm::LlmError::*;
    match error {
        Status { status: 502..=504, retry_after, .. } => ("http", Some("http"), *retry_after),
        Status { .. } => ("http", None, None),
        NeverAnswered { .. } | Stalled { .. } => ("timeout", Some("timeout"), None),
        Unreachable { .. } => match obs.failure {
            Some("timeout") => ("timeout", Some("timeout"), None),
            Some(code @ ("connection_reset" | "connection_refused" | "unexpected_eof")) => {
                (code, Some("transport"), None)
            }
            code => (code.unwrap_or("transport"), None, None),
        },
        _ => ("provider", None, None),
    }
}

pub(super) fn read_range(spec: &str, base: &std::path::Path, budget: usize) -> Result<Value> {
    let (path, range) = spec.rsplit_once(':').context("--lines needs PATH:START-END")?;
    let (start, end) = range.split_once('-').context("--lines needs START-END")?;
    let start = start.parse::<usize>().context("invalid first line")?;
    let end = end.parse::<usize>().context("invalid last line")?;
    ensure!(start > 0 && end >= start, "invalid --lines range");
    let file = std::fs::File::open(base.join(path)).with_context(|| format!("--lines {spec}"))?;
    let mut reader = std::io::BufReader::new(file);
    let mut data = Vec::new();
    let mut line = 1;
    loop {
        let block = reader.fill_buf()?;
        if block.is_empty() {
            ensure!(
                line == end && !data.is_empty() && !data.ends_with(b"\n"),
                "--lines {spec} exceeds file length"
            );
            break;
        }
        let count = block.iter().position(|&b| b == b'\n').map_or(block.len(), |i| i + 1);
        if line >= start {
            ensure!(count <= budget - data.len(), "question and files exceed 128 KiB");
            data.extend_from_slice(&block[..count]);
        }
        if block[count - 1] == b'\n' {
            if line == end {
                break;
            }
            line += 1;
        }
        reader.consume(count);
    }
    let content = std::str::from_utf8(&data).context("--lines requires UTF-8")?;
    Ok(json!({"path":path,"start":start,"end":end,"content":content}))
}

#[derive(Default)]
struct Stats {
    times: Vec<u64>,
    ok: u64,
    timeouts: u64,
    retries: u64,
    input: u64,
    output: u64,
    unknown: u64,
}

fn statistics(rows: &[Value]) -> Value {
    let mut stats = std::collections::BTreeMap::<String, Stats>::new();
    for row in rows {
        let Some(attempts) = row["attempts"].as_array() else { continue };
        for a in attempts {
            let item = stats.entry(a["model"].as_str().unwrap_or_default().into()).or_default();
            item.times.push(a["elapsed_ms"].as_u64().unwrap_or_default());
            item.ok += u64::from(a["finish_reason"] == "end_turn" && row["ok"] == true);
            item.timeouts += u64::from(a["error"] == "timeout");
            item.retries += u64::from(a["retry"] == true);
            item.input += a["input"].as_u64().unwrap_or_default();
            item.output += a["output"].as_u64().unwrap_or_default();
            item.unknown += u64::from(a["output"].is_null());
        }
    }
    let mut result = json!({});
    for (model, mut item) in stats {
        item.times.sort_unstable();
        let n = item.times.len();
        let median = (item.times[(n - 1) / 2] as f64 + item.times[n / 2] as f64) / 2.0;
        result[model] = json!({"attempts":n,"successful":item.ok,"median_ms":median,
            "timeouts":item.timeouts,"retries":item.retries,"reported_input":item.input,
            "reported_output":item.output,"unknown_usage":item.unknown});
    }
    result
}

async fn prepare(
    wait: &mut Wait,
    model: &mut Option<String>,
    max: Option<u32>,
    prompt: &[String],
    mcp: bool,
) -> Result<(u32, Vec<String>)> {
    let mut limit = max;
    if let Some(name) = &wait.profile {
        let config = rook_core::Config::load()?;
        let p = config.ask_profiles.get(name).context("unknown --profile")?;
        if model.is_none() {
            *model = p.model.clone();
        }
        if wait.reasoning_budget.is_none() && wait.effort.is_none() {
            wait.effort = p.effort.map(|v| v.as_str().into());
        }
        wait.timeout = wait.timeout.or(p.timeout);
        wait.budget = wait.budget.or(p.budget);
        limit = limit.or(p.max_output_tokens);
    }
    let limit = limit.unwrap_or(4096);
    ensure!(
        limit > 0 && wait.budget != Some(0) && wait.timeout != Some(0),
        "profile limits must be positive"
    );
    ensure!(wait.batch || wait.jobs == 1, "--jobs requires --batch");
    if !wait.batch {
        return Ok((limit, vec![]));
    }
    ensure!(prompt.is_empty() && !mcp, "--batch reads a JSON array from stdin without MCP");
    let read = pipe(|| {
        let mut bytes = Vec::new();
        std::io::stdin().take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= LIMIT, "batch exceeds 128 KiB");
        let questions: Vec<String> = serde_json::from_slice(&bytes)?;
        ensure!(
            (1..=64).contains(&questions.len()) && questions.iter().all(|q| !q.trim().is_empty()),
            "batch requires 1 to 64 nonempty questions"
        );
        Ok(questions)
    });
    let questions = if let Some(t) = wait.timeout {
        tokio::time::timeout(Duration::from_secs(t.into()), read).await.context("batch input timeout")??
    } else {
        read.await?
    };
    ensure!(
        wait.budget.is_none_or(|n| n >= questions.len() as u32),
        "batch budget is smaller than the question count"
    );
    Ok((limit, questions))
}

pub(super) async fn run(
    instruction: Option<String>,
    prompt: Vec<String>,
    json: bool,
    mcp: bool,
    mut model: Option<String>,
    max: Option<u32>,
    mut wait: Wait,
) -> Result<()> {
    let started = std::time::Instant::now();
    let (limit, questions) = match prepare(&mut wait, &mut model, max, &prompt, mcp).await {
        Ok(v) => v,
        Err(e) => {
            let id = rook_store::format_session_id(rook_store::new_session_id());
            let code =
                if e.downcast_ref::<tokio::time::error::Elapsed>().is_some() { "timeout" } else { "input" };
            let elapsed = started.elapsed().as_millis();
            let outcome = if code == "timeout" { "timeout" } else { "failed" };
            if wait.progress {
                eprintln!(
                    "rook ask request_id={id}, stage=input, round=0, elapsed_ms={elapsed}, received_bytes=0 event=final ok=false error={code} outcome={outcome}"
                );
            }
            if (json || wait.batch) && !mcp {
                println!(
                    "{}",
                    json!({
                        "schema_version":1,"request_id":id,"stage":"input","complete":false,"ok":false,
                        "elapsed_ms":elapsed,"received_bytes":0,"round":0,"attempts":[],
                        "model":model,"endpoint":null,"answer":null,"partial_answer":null,
                        "finish_reason":null,"usage":null,"transport":null,
                        "error":{"code":code,"message":e.to_string(),"http_status":null}
                    })
                );
            }
            return Err(e);
        }
    };
    if wait.batch {
        let n = questions.len() as u32;
        let results = stream::iter(questions.into_iter().enumerate())
            .map(|(i, q)| {
                let mut item = wait.clone();
                item.budget = item.budget.map(|b| b / n + u32::from((i as u32) < b % n));
                one(instruction.clone(), vec![q], false, model.clone(), limit, item)
            })
            .buffered(wait.jobs as usize)
            .map(|(v, _)| v)
            .collect::<Vec<_>>()
            .await;
        let success = results.iter().all(|v| v["ok"] == true);
        println!(
            "{}",
            json!({"schema_version":1,"ok":success,"models":statistics(&results),"results":results})
        );
        ensure!(success, "one or more batch requests failed");
        return Ok(());
    }
    let (value, result) = one(instruction, prompt, mcp, model, limit, wait).await;
    if json && !mcp {
        println!("{value}");
    }
    let answer = result?;
    if mcp {
        println!("{}", json!({"answer":answer,"usage":value["usage"]}));
    } else if !json {
        println!("{answer}");
    }
    Ok(())
}
