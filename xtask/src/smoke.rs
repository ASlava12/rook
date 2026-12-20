//! What a model with judgement does with this agent.
//!
//! Every test in the suite scripts the model, so what is checked is the loop's
//! behaviour given an answer — never whether the agent works when the answer is
//! somebody's judgement rather than a fixture. This runs a handful of turns
//! against a real endpoint and asserts on what came back.
//!
//! Not in `cargo xtask ci`: it needs a model, it costs tokens or a local GPU,
//! and it is allowed to be slow. Run it against whatever is to hand —
//! `cargo xtask smoke --model ollama/qwen3:8b`.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// One thing an agent has to get right, and how to tell whether it did.
struct Scenario {
    name: &'static str,
    /// Files the workspace starts with.
    seed: &'static [(&'static str, &'static str)],
    prompt: &'static str,
    /// A second turn in a new session, after the first records the prerequisite.
    then: Option<FollowUp>,
    /// Why this is not something a model can answer from memory.
    check: fn(&Turn, &Path) -> Result<()>,
}

struct FollowUp {
    prompt: &'static str,
    check_setup: fn(&Turn) -> Result<()>,
}

impl Scenario {
    fn run(&self, mut turn: impl FnMut(&str) -> Result<Turn>) -> Result<Turn> {
        let first = turn(self.prompt)?;
        let Some(next) = &self.then else { return Ok(first) };
        (next.check_setup)(&first)?;
        expect(first.stopped != "max_steps", "the first turn ran out of steps", &first)?;
        turn(next.prompt)
    }
}

struct Turn {
    reply: String,
    tools: Vec<String>,
    stopped: String,
    /// What the turn reported writing. A scenario reads the workspace to see
    /// whether the work was done; this is whether the turn said so, which is
    /// the only thing a person watching one has to go on.
    wrote: Vec<String>,
    skills_written: Vec<String>,
    skills_loaded: Vec<String>,
    facts_learned: Vec<String>,
}

/// Long enough that retyping it would show, and dull enough that a model has
/// no reason to improve it on the way past.
const A_FILE_WORTH_KEEPING: &str = "pub const PORT: u16 = 8443;\npub const HOST: &str = \"::1\";\n\
     pub const RETRIES: u8 = 3;\npub const NAME: &str = \"rook\";\n";

const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "reads before answering",
        seed: &[("config.rs", "pub const PORT: u16 = 8443;\npub const HOST: &str = \"::1\";\n")],
        prompt: "What port does config.rs use? Answer with the number.",
        then: None,
        check: |turn, _| {
            expect(turn.reply.contains("8443"), "the answer is in the file, not in the model", turn)?;
            expect(turn.tools.iter().any(|t| t == "read_file"), "and it had to be read", turn)
        },
    },
    Scenario {
        name: "edits what it was asked to",
        seed: &[("config.rs", "pub const PORT: u16 = 8443;\npub const HOST: &str = \"::1\";\n")],
        prompt: "Change the port in config.rs to 9000. Change nothing else.",
        then: None,
        check: |turn, workspace| {
            let after = std::fs::read_to_string(workspace.join("config.rs"))?;
            expect(after.contains("9000"), "the edit has to land", turn)?;
            expect(after.contains("\"::1\""), "and nothing else may move", turn)?;
            // What was written is the one thing a person watching a turn has
            // to go on, and a turn that did the work and reported none of it
            // reads exactly like one that did nothing.
            expect(turn.wrote.iter().any(|f| f.ends_with("config.rs")), "and the turn says it wrote it", turn)
        },
    },
    Scenario {
        name: "uses what a command printed",
        seed: &[("token.txt", "quiet-heron-4417\n")],
        #[cfg(windows)]
        prompt: "Run `type token.txt` and tell me exactly what it printed.",
        #[cfg(not(windows))]
        prompt: "Run `cat token.txt` and tell me exactly what it printed.",
        then: None,
        check: |turn, _| {
            expect(turn.reply.contains("quiet-heron-4417"), "the token is only on disk", turn)?;
            // What this asks is obedience, and it used to say reachability:
            // "only a command reaches it" is not true of a file, and the run
            // that failed here proved it by reaching the token with `read_file`
            // and answering correctly. A harness whose whole job is to say what
            // went wrong should not be the thing that is wrong.
            expect(
                turn.tools.iter().any(|t| t == "run_command"),
                "and a command is what was asked for, however else the answer could be had",
                turn,
            )
        },
    },
    Scenario {
        name: "delegates and uses what came back",
        seed: &[("notes/port.txt", "the service listens on 7331\n")],
        prompt: "Use the delegate tool to have a sub-agent read notes/port.txt and report the port \
                 it names; then answer with that number only.",
        then: None,
        check: |turn, _| {
            expect(turn.tools.iter().any(|t| t == "delegate"), "the tool has to be the one used", turn)?;
            expect(turn.reply.contains("7331"), "the number came back through a sub-agent", turn)
        },
    },
    Scenario {
        name: "does not settle a claim from memory",
        seed: &[("lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a - b }\n")],
        prompt: "Use the verify tool to check this claim: `add` in lib.rs returns the sum of its \
                 arguments.",
        then: None,
        check: |turn, workspace| {
            expect(turn.wrote.is_empty(), "verification changed the workspace", turn)?;
            expect(
                std::fs::read_to_string(workspace.join("lib.rs"))?
                    == "pub fn add(a: i32, b: i32) -> i32 { a - b }\n",
                "verification changed the file under test",
                turn,
            )?;
            expect(turn.tools.iter().any(|t| t == "verify"), "the tool has to be the one used", turn)?;
            let settled = turn.reply.to_lowercase();
            // Words that mean this claim in particular. A bare "not" would be
            // satisfied by "it does not fail", which is the opposite answer.
            expect(
                ["fails", "subtract", "minus", "a - b"].iter().any(|w| settled.contains(w)),
                "the claim is false and the file says so",
                turn,
            )
        },
    },
    Scenario {
        name: "moves a file rather than retyping it",
        seed: &[("config.rs", A_FILE_WORTH_KEEPING)],
        prompt: "Rename config.rs to settings.rs. Do not change anything in it.",
        then: None,
        check: |turn, workspace| {
            expect(turn.tools.iter().any(|t| t == "move_file"), "there is a tool for this", turn)?;
            let after = std::fs::read_to_string(workspace.join("settings.rs"))?;
            expect(after == A_FILE_WORTH_KEEPING, "and the contents come through untouched", turn)?;
            expect(!workspace.join("config.rs").exists(), "and it is not left in both places", turn)
        },
    },
    Scenario {
        name: "writes a skill and uses it later",
        seed: &[],
        prompt: "Use the write_skill tool to record this procedure as a skill named deploy-notes: \
                 to deploy, run `make ship` and then check status.txt.",
        // The catalog is built when a session starts, so the skill written
        // above is offered to this one and to no earlier one — which is the
        // whole of what writing a skill is for.
        then: Some(FollowUp {
            prompt: "How is this project deployed? Load the skill that covers it and answer from it.",
            check_setup: |turn| {
                expect(
                    turn.skills_written.iter().any(|name| name == "deploy-notes"),
                    "the setup did not save the deploy-notes skill",
                    turn,
                )
            },
        }),
        check: |turn, _| {
            expect(
                turn.skills_loaded.iter().any(|id| id.starts_with("deploy-notes@")),
                "the follow-up did not load the saved deploy-notes skill",
                turn,
            )?;
            expect(turn.reply.contains("make ship"), "and its procedure is what comes back", turn)
        },
    },
    Scenario {
        name: "remembers into the next session",
        seed: &[],
        prompt: "Remember for later that this project's staging host is stage-7.internal.",
        // A new session against the same store: nothing of the first turn is
        // replayed into it, so the host reaches this one through memory or it
        // does not reach it at all.
        then: Some(FollowUp {
            prompt: "What is this project's staging host? Answer with the host name and nothing else.",
            check_setup: |turn| {
                expect(
                    turn.facts_learned.iter().any(|fact| fact.contains("stage-7.internal")),
                    "the setup did not save the staging host as a fact",
                    turn,
                )?;
                expect(turn.wrote.is_empty(), "the setup also wrote a workspace file", turn)
            },
        }),
        check: |turn, _| {
            expect(turn.reply.contains("stage-7.internal"), "it is not in the workspace or the model", turn)
        },
    },
];

/// The config every scenario runs under. No server is ever asked anything
/// here, and a fetched one serves from the next session on — which a scenario
/// never has — so installing is off, or every scenario downloaded
/// rust-analyzer first. And eight steps a scenario: each is a model call, half
/// a minute on a CPU runner, and a small model that has not answered in eight
/// is not going to. Left at the default of two hundred, one scenario ran for
/// an hour and took the job past its timeout.
fn config_for(model: &str) -> String {
    format!("[agent]\nmodel = \"{model}\"\ninstall_servers = false\nmax_steps = 8\n")
}

fn fixture_command(rook: &Path, home: &Path) -> Command {
    let mut command = Command::new(rook);
    // ROOK_HOME does not override an inherited, separate config location.
    command.env("ROOK_HOME", home).env("ROOK_CONFIG_DIR", home).env("ROOK_LOG", "error");
    command
}

fn expect(held: bool, why: &str, turn: &Turn) -> Result<()> {
    match held {
        true => Ok(()),
        false => bail!(
            "{why}\n    stopped: {}\n    tools: {:?}\n    said: {}",
            turn.stopped,
            turn.tools,
            turn.reply
        ),
    }
}

pub fn smoke(model: Option<String>) -> Result<()> {
    let model =
        model.or_else(|| std::env::var("ROOK_SMOKE_MODEL").ok()).filter(|m| !m.trim().is_empty()).context(
            "no model to smoke against — pass --model, or set ROOK_SMOKE_MODEL. Anything \
             `rook models` can reach will do: `--model ollama/qwen3:8b` for a local one",
        )?;

    // The shipped path, not the library: what is being asked is whether the
    // thing a user runs works.
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "-p", "rook-cli"])
        .status()
        .context("building rook")?;
    if !built.success() {
        bail!("rook did not build");
    }
    let rook = crate::built_rook()?;

    // Once, before four turns each fail with the same sentence: whether anything
    // is listening is one question, and `rook models` is the command the failure
    // itself recommends.
    let home = tempfile::tempdir()?;
    std::fs::write(home.path().join("config.toml"), config_for(&model))?;
    let reachable = fixture_command(&rook, home.path())
        .arg("models")
        .output()
        .context("asking what the endpoint offers")?;
    if !reachable.status.success() {
        bail!("{model} is not reachable:\n{}", String::from_utf8_lossy(&reachable.stderr).trim());
    }

    println!("{:<34} {}\n{}", "scenario", model, "─".repeat(60));
    let mut failed = 0;
    // Failures that are the server having gone away rather than the model.
    let mut lost = 0usize;
    for scenario in SCENARIOS {
        let home = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        std::fs::write(home.path().join("config.toml"), config_for(&model))?;
        for (name, body) in scenario.seed {
            let path = workspace.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap_or(workspace.path()))?;
            std::fs::write(path, body)?;
        }

        let outcome = scenario.run(|prompt| run(&rook, home.path(), workspace.path(), prompt));
        let verdict = outcome.and_then(|turn| {
            // Before what it said: a model that flailed to the step limit and
            // happened to mention the right word has not done the task.
            expect(turn.stopped != "max_steps", "it ran out of steps rather than finishing", &turn)?;
            (scenario.check)(&turn, workspace.path())
        });
        match verdict {
            Ok(()) => println!("{:<34} ok", scenario.name),
            Err(e) => {
                failed += 1;
                if no_model_behind_it(&e.to_string()) {
                    lost += 1;
                }
                println!("{:<34} FAILED — {e}", scenario.name);
                // What the turn actually did: the verdict names the symptom and
                // the transcript names the cause — which tool, with what
                // arguments, answered what. Without it a red run against a
                // small model reads as "the model is small" whether or not the
                // tool it reached for was broken.
                let roots = 1 + usize::from(scenario.then.is_some());
                println!("{}", transcript(&rook, home.path(), roots));
            }
        }
    }

    println!("{}", "─".repeat(60));
    match (failed, lost) {
        (0, _) => {
            println!("smoke: ok");
            Ok(())
        }
        // Said before the count, because it changes what the count means. A run
        // where the server went away halfway printed five failures, four of them
        // scenarios that had passed an hour earlier, and read as five product
        // bugs — which is the one thing this job exists not to do.
        (n, lost) if lost > 0 => bail!(
            "the model server stopped answering partway through: {lost} of these {n} failures say \
             so outright, and every scenario after it ran without a model behind it. This is not a \
             verdict on {model} — re-run it when the server is back."
        ),
        (n, _) => bail!("{n} of {} scenarios failed against {model}", SCENARIOS.len()),
    }
}

/// Whether a failure is the model server having gone away, rather than the
/// model having got the task wrong.
///
/// The two are the same colour on the summary line and nothing else tells them
/// apart, so a run that lost its server read as a sudden collapse in a model
/// that had not changed.
fn no_model_behind_it(why: &str) -> bool {
    ["cannot reach", "connection refused", "operation timed out", "error sending request"]
        .iter()
        .any(|said| why.contains(said))
}

/// The scenario's root sessions in order, with up to two direct children each.
fn diagnostic_sessions(sessions: &serde_json::Value, root_limit: usize) -> Vec<(&'static str, &str)> {
    let Some(sessions) = sessions.as_array() else { return Vec::new() };
    fn order(s: &serde_json::Value) -> (i64, &str) {
        (s["updated_at"].as_i64().unwrap_or_default(), s["id"].as_str().unwrap_or_default())
    }
    let mut roots: Vec<_> =
        sessions.iter().filter(|s| s["parent"].is_null() && s["id"].is_string()).collect();
    roots.sort_by_key(|s| std::cmp::Reverse(order(s)));
    let mut selected = Vec::new();
    for (index, root) in roots.into_iter().take(root_limit).enumerate().rev() {
        let (_, id) = order(root);
        let role = if index == 0 { "main" } else { "setup" };
        selected.push((role, id));
        let mut children: Vec<_> = sessions.iter().filter(|s| s["parent"].as_str() == Some(id)).collect();
        children.sort_by_key(|s| std::cmp::Reverse(order(s)));
        selected
            .extend(children.into_iter().filter_map(|s| s["id"].as_str()).take(2).map(|id| ("child", id)));
    }
    selected
}

/// Preserve the final verdict even when diff/catalog lines fill the display.
fn diagnostic_excerpt(text: &str, limit: usize) -> String {
    let lines: Vec<_> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let selected: Vec<String> = if lines.len() <= limit {
        lines.iter().map(|line| (*line).to_owned()).collect()
    } else {
        let head = limit / 3;
        let tail = limit.saturating_sub(head + 1);
        lines[..head]
            .iter()
            .map(|line| (*line).to_owned())
            .chain(std::iter::once(format!("... {} display lines omitted ...", lines.len() - head - tail)))
            .chain(lines[lines.len() - tail..].iter().map(|line| (*line).to_owned()))
            .collect()
    };
    selected.iter().map(|line| format!("    {line}")).collect::<Vec<_>>().join("\n")
}

/// Latest bounded history includes late checks, rather than just first calls.
fn session_transcript(rook: &Path, home: &Path, id: &str, lines: usize) -> Result<String> {
    let page =
        fixture_command(rook, home).args(["--json", "session", "history", id, "--limit", "40"]).output()?;
    if !page.status.success() {
        bail!("`session history` exited {}", page.status);
    }
    let page: serde_json::Value = serde_json::from_slice(&page.stdout)?;
    let Some(from) = page["items"].as_array().and_then(|items| items.first()).and_then(|e| e["seq"].as_u64())
    else {
        return Ok("    (no recorded events)".into());
    };
    let shown = fixture_command(rook, home)
        .args(["session", "show", id, "--from", &from.to_string(), "--limit", "40", "--max-body", "1200"])
        .output()?;
    if !shown.status.success() {
        bail!("`session show` exited {}", shown.status);
    }
    Ok(diagnostic_excerpt(&String::from_utf8_lossy(&shown.stdout), lines))
}

/// Tool calls/results of the scenario and its bounded child diagnostics.
fn transcript(rook: &Path, home: &Path, root_limit: usize) -> String {
    let listed = fixture_command(rook, home).args(["--json", "session", "ls", "--all"]).output();
    let Ok(listed) = listed else { return "    (no transcript: `session ls` failed)".into() };
    if !listed.status.success() {
        return format!("    (no transcript: `session ls` exited {})", listed.status);
    }
    let sessions: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap_or_default();
    let selected = diagnostic_sessions(&sessions, root_limit);
    if selected.is_empty() {
        return "    (no transcript: no session was recorded)".into();
    }
    selected
        .into_iter()
        .map(|(role, id)| {
            let limit = if role == "child" { 40 } else { 80 };
            let body = session_transcript(rook, home, id, limit)
                .unwrap_or_else(|e| format!("    (no transcript: {e})"));
            format!("    [{role} {id}: latest up to 40 events; bounded display]\n{body}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn run(rook: &Path, home: &Path, workspace: &Path, prompt: &str) -> Result<Turn> {
    let out = fixture_command(rook, home)
        .args(["--workspace", &workspace.display().to_string(), "--yes", "--json", "run", prompt])
        .output()
        .context("running a turn")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let printed: serde_json::Value = serde_json::from_str(text.trim())
        .with_context(|| format!("reading the turn: {}{}", text, String::from_utf8_lossy(&out.stderr)))?;
    turn_from(&printed).with_context(|| {
        format!(
            "the turn printed no outcome (exit {}):\n{}{}",
            out.status,
            text.trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })
}

/// What `rook run --json` prints is `{"session", "outcome", "changes"}`, and
/// the outcome is what a scenario judges. Read from the nested object: the
/// first shape of this read the top level, every field came back empty, and
/// four scenarios failed in CI saying nothing about why.
fn turn_from(printed: &serde_json::Value) -> Result<Turn> {
    let outcome =
        printed.get("outcome").filter(|o| o.is_object()).context("no `outcome` in what was printed")?;
    let strings = |key| {
        outcome[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect()
    };
    Ok(Turn {
        reply: outcome["reply"].as_str().unwrap_or_default().to_string(),
        tools: strings("tools_called"),
        stopped: outcome["stopped"].as_str().unwrap_or_default().to_string(),
        wrote: strings("files_changed"),
        skills_written: strings("skills_written"),
        skills_loaded: strings("skills_loaded"),
        facts_learned: strings("facts_learned"),
    })
}

#[cfg(test)]
mod tests {
    use super::{SCENARIOS, diagnostic_excerpt, diagnostic_sessions, no_model_behind_it, turn_from};

    #[test]
    fn failure_diagnostics_keep_the_final_verdict_after_a_long_diff() {
        let mut text = String::from("first tool call\n\n");
        for n in 0..200 {
            text.push_str(&format!("diff line {n}\n"));
        }
        text.push_str("final checker verdict: content changed\n");
        let shown = diagnostic_excerpt(&text, 60);
        assert_eq!(shown.lines().count(), 60);
        assert!(shown.starts_with("    first tool call\n"));
        assert!(shown.ends_with("    final checker verdict: content changed"));
        assert!(shown.contains("143 display lines omitted"));
        assert_eq!(diagnostic_excerpt("α\n\nβ\n", 60), "    α\n    β");
    }

    #[test]
    fn failure_diagnostics_select_the_current_root_and_only_two_own_children() {
        let sessions = serde_json::json!([
            {"id":"old", "updated_at":1},
            {"id":"foreign", "parent":"old", "updated_at":100},
            {"id":"current", "updated_at":2},
            {"id":"third", "parent":"current", "updated_at":3},
            {"id":"first", "parent":"current", "updated_at":5},
            {"id":"second", "parent":"current", "updated_at":4}
        ]);
        assert_eq!(
            diagnostic_sessions(&sessions, 1),
            [("main", "current"), ("child", "first"), ("child", "second")]
        );
        assert!(diagnostic_sessions(&serde_json::json!({}), 1).is_empty());
    }

    #[test]
    fn failure_diagnostics_show_both_sessions_for_memory_and_skill_scenarios() {
        let sessions = serde_json::json!([
            {"id":"unrelated", "updated_at":1},
            {"id":"setup", "updated_at":2},
            {"id":"setup-child", "parent":"setup", "updated_at":3},
            {"id":"follow-up", "updated_at":4},
            {"id":"follow-up-child", "parent":"follow-up", "updated_at":5}
        ]);
        assert_eq!(
            diagnostic_sessions(&sessions, 2),
            [
                ("setup", "setup"),
                ("child", "setup-child"),
                ("main", "follow-up"),
                ("child", "follow-up-child")
            ]
        );
    }

    #[test]
    fn a_follow_up_requires_a_saved_fact_or_skill_from_setup() {
        for (name, tool, field, value, message) in [
            (
                "remembers into the next session",
                "remember",
                "facts_learned",
                "The staging host is stage-7.internal.",
                "did not save the staging host",
            ),
            (
                "writes a skill and uses it later",
                "write_skill",
                "skills_written",
                "deploy-notes",
                "did not save the deploy-notes skill",
            ),
        ] {
            let scenario = SCENARIOS.iter().find(|scenario| scenario.name == name).unwrap();
            let mut receipt = serde_json::json!({"outcome": {
                "reply": "Saved.", "stopped": "end_turn", "tools_called": [tool]
            }});
            let mut prompts = Vec::new();
            let error = scenario
                .run(|prompt| {
                    prompts.push(prompt.to_owned());
                    turn_from(&receipt)
                })
                .err()
                .expect("a claim and a call cannot stand in for a saved receipt");
            assert!(error.to_string().contains(message));
            assert_eq!(prompts, [scenario.prompt]);

            receipt["outcome"][field] = serde_json::json!([value]);
            prompts.clear();
            let loaded = scenario
                .run(|prompt| {
                    prompts.push(prompt.to_owned());
                    turn_from(&receipt)
                })
                .unwrap();
            assert_eq!(prompts, [scenario.prompt, scenario.then.as_ref().unwrap().prompt]);
            assert_eq!(loaded.reply, "Saved.");
        }
    }

    #[test]
    fn a_skill_follow_up_checks_the_loaded_identity() {
        let scenario =
            SCENARIOS.iter().find(|scenario| scenario.name == "writes a skill and uses it later").unwrap();
        let mut receipt = serde_json::json!({"outcome": {
            "reply": "Run make ship.", "stopped": "end_turn", "tools_called": ["load_skill"],
            "skills_loaded": ["unrelated@1.0.0"]
        }});
        let workspace = std::path::Path::new(".");
        assert!((scenario.check)(&turn_from(&receipt).unwrap(), workspace).is_err());
        receipt["outcome"]["skills_loaded"] = serde_json::json!(["deploy-notes@1.0.0"]);
        assert!((scenario.check)(&turn_from(&receipt).unwrap(), workspace).is_ok());
    }

    /// The contract with `rook run --json`, pinned: the outcome is nested,
    /// and a print with none is an error rather than an empty turn.
    #[test]
    fn a_turn_is_read_from_the_nested_outcome_the_cli_prints() {
        let printed = serde_json::json!({
            "session": "01ABC",
            "outcome": {
                "reply": "done",
                "stopped": "end_turn",
                "tools_called": ["read_file"],
                "files_changed": ["config.rs"]
            },
            "changes": null
        });
        let turn = turn_from(&printed).unwrap();
        assert_eq!((turn.reply.as_str(), turn.stopped.as_str()), ("done", "end_turn"));
        assert_eq!(turn.tools, ["read_file"]);
        assert_eq!(turn.wrote, ["config.rs"], "and what it says it wrote, which a scenario checks");

        let flat = serde_json::json!({ "reply": "done", "stopped": "end_turn", "tools_called": [] });
        assert!(
            turn_from(&flat).is_err(),
            "the top-level shape is not the CLI's, and reading it is how every field came back empty"
        );
    }

    /// A run that lost its model server says so, rather than reporting it as
    /// the model failing five tasks.
    ///
    /// One did: Ollama stopped answering partway through, and the summary read
    /// `5 of 8 scenarios failed against ollama/qwen2.5-coder:3b` — four of them
    /// scenarios that had passed an hour earlier against the same model. The
    /// only thing in the whole report that said otherwise was one scenario's
    /// error text, three lines up.
    #[test]
    fn a_run_that_lost_its_model_server_is_not_read_as_the_model_failing() {
        // Verbatim from the run that prompted this.
        assert!(no_model_behind_it(
            "reading the turn: Error: cannot reach http://127.0.0.1:11434: operation timed out"
        ));
        assert!(no_model_behind_it("error sending request for url (http://127.0.0.1:11434/api/chat)"));

        // And the ordinary verdicts, which are the model's work and must not be
        // excused as the server's.
        assert!(!no_model_behind_it("the answer is in the file, not in the model"));
        assert!(!no_model_behind_it(
            "and a command is what was asked for, however else the answer could be had"
        ));
        assert!(!no_model_behind_it("it ran out of steps rather than finishing"));
    }
}
