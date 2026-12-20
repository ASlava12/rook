//! Running commands, with the guards that keep one turn from taking down the box.

use async_trait::async_trait;
use serde_json::json;
use tokio::io::AsyncReadExt;

use rook_llm::ToolSpec;

use crate::{Result, Tool, ToolContext, ToolError, ToolOutcome, arg_str};

mod cargo_output;

pub struct RunCommand;

#[async_trait]
impl Tool for RunCommand {
    fn name(&self) -> &str {
        "run_command"
    }

    fn advertisement(&self, lazy: bool) -> ToolSpec {
        let spec = self.spec();
        if lazy { spec.stub_with_constraints(&["output"]) } else { spec }
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_command".into(),
            description: "Run a command and return output. Foreground results include exit status. \
                          Runs in the workspace with time and output limits."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string", "description": "Working directory, relative to the workspace." },
                    "timeout_secs": { "type": "integer" },
                    "output": {
                        "type": "string", "enum": ["auto", "raw"],
                        "description": "Omit for normal capture. Use raw to retain local Cargo progress."
                    },
                    "background": {
                        "type": "boolean",
                        "description": "Leave it running and answer at once with a job id."
                    },
                    "secrets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Names from `rook secrets`; inject as uppercase ROOK_SECRET_<NAME>. Values are redacted from output."
                    }
                },
                "required": ["command"]
            }),
        }
    }

    async fn call(&self, ctx: &ToolContext, args: &serde_json::Value) -> Result<ToolOutcome> {
        let command = arg_str(args, self.name(), "command")?;
        let raw_output = match args.get("output") {
            None | Some(serde_json::Value::Null) => false,
            Some(serde_json::Value::String(mode)) if mode == "auto" => false,
            Some(serde_json::Value::String(mode)) if mode == "raw" => true,
            _ => {
                return Err(ToolError::Invalid {
                    tool: self.name().into(),
                    message: "`output` must be \"auto\" or \"raw\". For normal capture, omit `output`."
                        .into(),
                });
            }
        };
        if ctx.isolation.network_policy.enabled
            && (args.get("background").and_then(|v| v.as_bool()).unwrap_or(false)
                || ctx.terminals.is_some()
                || ctx.command_transport.is_some()
                || ctx.execution.as_ref().is_some_and(|e| !e.settings.local()))
        {
            return Ok(ToolOutcome::error(
                "domain network policy currently supports only local foreground commands; editor terminals, remote/container transports and background jobs are refused before launch",
            ));
        }

        let managed;
        let ctx = if ctx.isolation.network_policy.enabled && !ctx.require_command_cleanup {
            managed = ToolContext { require_command_cleanup: true, ..ctx.clone() };
            &managed
        } else {
            ctx
        };

        // Refused rather than asked about: this is not a question of how much
        // latitude the run has, it is that the answer belongs to the turn that
        // started this one. Said as what to do instead, because a sub-agent
        // told only "no" will try the next spelling of the same thing.
        if ctx.delegated
            && let Some(sub) = crate::policy::moves_the_branch(&command)
        {
            return Ok(ToolOutcome::error(format!(
                "`git {sub}` is for the turn that started this one to run. Change the files \
                 you were asked to change and report them; the parent decides how to commit \
                 or integrate those edits. This applies to shared and isolated workspaces."
            )));
        }

        if let Some(environment) = &ctx.execution
            && !environment.settings.local()
        {
            if environment.settings.native_workspace {
                return Ok(ToolOutcome::error(
                    "native SSH workspaces use ssh_workspace; replica execution is disabled for this profile",
                ));
            }
            if ctx.terminals.is_some() || ctx.files.is_some() {
                return Ok(ToolOutcome::error(
                    "configured execution cannot override an editor's file/terminal authority",
                ));
            }
            let background = args.get("background").and_then(|v| v.as_bool()).unwrap_or(false);
            if background && ctx.jobs.is_none() {
                return Ok(ToolOutcome::error("this front end does not keep background commands"));
            }
            let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
                Some(path) => ctx.resolve(path)?,
                None => ctx.workspace.clone(),
            };
            let asked_for = args
                .get("secrets")
                .and_then(|v| v.as_array())
                .map(|names| names.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect::<Vec<_>>())
                .unwrap_or_default();
            if background && !asked_for.is_empty() {
                return Ok(ToolOutcome::error("named secrets require a foreground command"));
            }
            let secrets = match secret_env(ctx, &asked_for) {
                Ok(values) => values,
                Err(refused) => return Ok(ToolOutcome::error(refused)),
            };
            let secret_names = secrets.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
            if secret_names.iter().any(|name| !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')) {
                return Ok(ToolOutcome::error(
                    "configured execution requires ASCII environment-variable secret names",
                ));
            }
            let prepared = environment.pool.prepare(ctx, environment, &command, &cwd, &secrets).await?;
            let mut cancellation = EnvironmentCancellation { lease: prepared.lease.clone(), armed: true };
            let mut local = ctx.clone();
            local.execution = None;
            local.command_transport = Some(std::sync::Arc::new(crate::environments::Transport {
                input: prepared.input.clone(),
                lease: prepared.lease.clone(),
                description: prepared.description.clone(),
                display: command.clone(),
            }));
            if !asked_for.is_empty() {
                let mut redactions = ctx.secrets.as_ref().map(|s| s.redactions()).unwrap_or_default();
                redactions.extend(secrets.iter().map(|(_, value)| value.clone()));
                local.secrets = Some(std::sync::Arc::new(CallSecrets {
                    values: asked_for
                        .iter()
                        .zip(&secrets)
                        .map(|(name, (_, value))| (name.clone(), value.clone()))
                        .collect(),
                    redactions,
                }));
            }
            local.isolate = crate::isolate::Mode::Off;
            local.require_command_cleanup = true;
            let mut request = args.clone();
            request["command"] = serde_json::json!(prepared.command);
            request["cwd"] = serde_json::json!(cwd);
            if prepared.input.is_some() {
                request["secrets"] = serde_json::json!([]);
            }
            let outcome = Box::pin(self.call(&local, &request)).await;
            let mut outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => {
                    let stopped = prepared.lease.stop();
                    return Ok(ToolOutcome::error(error.to_string())
                        .with("execution_environment", prepared.description)
                        .with("processes_stopped", stopped)
                        .with("execution_uncertain", !stopped));
                }
            };
            if args.get("background").and_then(|v| v.as_bool()).unwrap_or(false) {
                let job =
                    outcome.meta.get("job").and_then(|v| v.as_str()).ok_or_else(|| ToolError::Invalid {
                        tool: "run_command".into(),
                        message: "configured background launch did not produce an owned job receipt".into(),
                    })?;
                let jobs = ctx.jobs.as_ref().ok_or_else(|| ToolError::Invalid {
                    tool: "job".into(),
                    message: "background job owner missing".into(),
                })?;
                let _ = (jobs, job);
            } else if outcome.meta.get("timed_out") != Some(&serde_json::json!(true)) {
                let exit = outcome.meta.get("exit_code").and_then(|v| v.as_i64()).unwrap_or(-1) as i32;
                let lease = prepared.lease.clone();
                let completion = tokio::task::spawn_blocking(move || lease.complete(exit))
                    .await
                    .map_err(|e| ToolError::ExecutionUnknown(e.to_string()))?;
                if let Err(error) = completion {
                    outcome.meta.remove("command_result_bytes");
                    outcome.is_error = true;
                    outcome.meta.insert("exit_code".into(), serde_json::json!(-1));
                    outcome.content.push_str(&format!("\n{error}"));
                    outcome.meta.insert("processes_stopped".into(), serde_json::json!(prepared.lease.stop()));
                }
            } else {
                outcome.meta.insert("processes_stopped".into(), serde_json::json!(prepared.lease.stop()));
            }
            if (outcome.meta.get("processes_stopped") == Some(&serde_json::json!(false))
                || prepared.lease.uncertain_effects())
                && !background
            {
                outcome.meta.insert("execution_uncertain".into(), serde_json::json!(true));
            }
            let mut redactions = secrets
                .iter()
                .map(|(_, value)| value.as_str())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>();
            redactions.sort_by_key(|value| std::cmp::Reverse(value.len()));
            for value in redactions {
                redact_command_result(&mut outcome, value);
            }
            cancellation.armed = false;
            return Ok(outcome.with("execution_environment", prepared.description));
        }
        let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
            Some(rel) => ctx.resolve(rel)?,
            None => ctx.workspace.clone(),
        };
        // A zero is the model asking for no time at all: it kills the command
        // before it starts and reports a timeout of zero seconds, which reads as
        // a broken tool rather than as the argument it was.
        let timeout = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .filter(|secs| *secs > 0)
            .map(std::time::Duration::from_secs)
            .unwrap_or(ctx.command_timeout);

        if args.get("background").and_then(|b| b.as_bool()).unwrap_or(false) {
            let Some(jobs) = &ctx.jobs else {
                let why = "this front end does not keep background commands — give it a                            `timeout_secs` long enough instead";
                return Ok(ToolOutcome::error(why.to_string()));
            };
            let (isolation, _) = match crate::isolate::choose(ctx.isolate, &ctx.isolation) {
                Ok(chosen) => chosen,
                Err(refused) => return Ok(ToolOutcome::error(refused)),
            };
            if args.get("secrets").and_then(|v| v.as_array()).is_some_and(|v| !v.is_empty()) {
                return Ok(ToolOutcome::error("named secrets require a foreground command"));
            }
            let redactions = ctx.secrets.as_ref().map(|s| s.redactions()).unwrap_or_default();
            let spill = ctx
                .spill_dir
                .as_deref()
                .and_then(|dir| Spill::open(dir, ctx.max_spill_bytes, redactions.clone()));
            let id = jobs.start_transport(
                &command,
                &cwd,
                isolation,
                spill,
                ctx.command_transport.clone(),
                (ctx.session, redactions),
            )?;
            return Ok(ToolOutcome::ok(format!("started {id}; `job` reads what it prints"))
                .with("job", id)
                .with("running", true));
        }

        // Resolved before anything is spawned, so a name nobody set is a
        // refusal rather than a command that runs and fails halfway through
        // with an empty password.
        let asked_for = args
            .get("secrets")
            .and_then(|s| s.as_array())
            .map(|names| names.iter().filter_map(|n| n.as_str().map(str::to_string)).collect::<Vec<_>>())
            .unwrap_or_default();
        let env = match secret_env(ctx, &asked_for) {
            Ok(env) => env,
            Err(refused) => return Ok(ToolOutcome::error(refused)),
        };

        let mut redactions = ctx.secrets.as_ref().map(|s| s.redactions()).unwrap_or_default();
        redactions.extend(env.iter().map(|(_, value)| value.clone()));
        if let Some(terminals) = &ctx.terminals {
            if !env.is_empty() {
                return Ok(ToolOutcome::error(
                    "this front end runs commands in its own terminal, whose environment is not \
                     this one's — a secret cannot be put there. Run it without `secrets`, or \
                     without the editor.",
                ));
            }
            return elsewhere(terminals.as_ref(), &command, &cwd, ctx, timeout).await;
        }

        let (isolation, contained) = match crate::isolate::choose(ctx.isolate, &ctx.isolation) {
            Ok(chosen) => chosen,
            Err(refused) => return Ok(ToolOutcome::error(refused)),
        };
        // Written for the life of the command and removed after it: `ssh` reads
        // a password from a terminal and from nowhere else, so a value in the
        // environment reaches it only through an askpass helper. The helper
        // holds no value — it prints the variable it inherits.
        let helper = (env.len() == 1).then(|| askpass(&env[0].0)).flatten();
        let mut env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        if let Some(helper) = &helper {
            env.extend(helper.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        let (mut child, _input) = spawn_shell_input(
            &command,
            &cwd,
            &env,
            isolation,
            ctx.command_transport.as_ref().and_then(|t| t.input.clone()),
        )?;
        let group = Group::holding(child.id());
        // kill_on_drop covers the shell alone. Keep the originally owned group
        // guarded across awaits so cancelling the call also ends descendants.
        let mut cleanup = CommandCleanup { group: &group, armed: true };
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();

        // One cap at each end, so a runaway command costs bounded memory and
        // both the first error and the last line survive it. Outside the future
        // that fills them, so a timeout still has what was printed before it.
        let keep = ctx.max_output_bytes;
        // One file for both streams. Opened before the command runs, because
        // whether the middle matters is only known once it is gone.
        let spill = ctx
            .spill_dir
            .as_deref()
            .and_then(|dir| Spill::open(dir, ctx.max_spill_bytes, redactions))
            .map(|s| std::sync::Arc::new(std::sync::Mutex::new(s)));
        // Shared by both streams: what matters is whether the command said
        // anything, not which pipe it came down.
        let started = std::time::Instant::now();
        let heard: std::sync::Arc<std::sync::atomic::AtomicU64> = Default::default();
        let filtering = !raw_output && spill.is_some() && cargo_output::eligible(&command);
        let mut out =
            Ends::new(keep, spill.clone(), heard.clone(), started, ctx.output_activity.clone(), filtering);
        let mut err =
            Ends::new(keep, spill.clone(), heard.clone(), started, ctx.output_activity.clone(), filtering);
        // Together, not one after the other: a pipe holds about 64 KiB, and a
        // command that fills stderr while stdout is being drained blocks on the
        // write — so it never finishes stdout and the drain never ends. Any
        // build with enough warnings did exactly that, and hung until the
        // timeout with nothing to show for it.
        macro_rules! capture {
            () => {
                async {
                    let reading_out = async {
                        if let Some(s) = stdout.as_mut() {
                            out.drain(s).await;
                        }
                    };
                    let reading_err = async {
                        if let Some(s) = stderr.as_mut() {
                            err.drain(s).await;
                        }
                    };
                    tokio::join!(reading_out, reading_err);
                }
            };
        }
        // The end of the output and the end of the command are two events, and
        // waiting only for the first is what hangs on `make &` or `nohup …`: a
        // backgrounded child inherits the pipe, so the write end stays open
        // after the shell has exited and the read never reaches EOF. The
        // command finished in milliseconds and was reported, one timeout later,
        // as one that never finished. So both are waited for, and whichever
        // arrives first decides.
        let mut exited = None;
        let running = async {
            tokio::select! {
                _ = capture!() => {
                    exited = child.wait().await.ok();
                    Ended::Drained
                },
                status = child.wait() => {
                    exited = status.ok();
                    Ended::Exited
                }
            }
        };
        // Waited for in slices rather than in one go, so that a command taking
        // a while can say whether it is doing anything while it takes it. From
        // outside, a long command and a wedged one are the same await and the
        // same line on the screen; what separates them is whether it has
        // printed lately, and only this side knows.
        //
        // The future is pinned and polled again across the slices: dropping it
        // would throw away a drain that is holding what the command has said.
        // Sooner the first time, because the first sign that a call is slow is
        // the one worth showing soonest — a screen that says nothing for five
        // seconds and then starts talking is five seconds of the thing this is
        // here to prevent. After that the numbers change slowly and so does the
        // line.
        const FIRST_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
        const THEN_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
        let mut next = FIRST_AFTER;
        // Scoped, so the future is dropped here and the pipes it was draining
        // are free for the grace drain below. Held past this block, it is a
        // borrow of both streams that nothing else can have.
        let ended = {
            tokio::pin!(running);
            loop {
                let left = timeout.saturating_sub(started.elapsed());
                if left.is_zero() {
                    break Ended::TimedOut;
                }
                match tokio::time::timeout(next.min(left), &mut running).await {
                    Ok(ended) => break ended,
                    Err(_) => {
                        next = THEN_EVERY;
                        ctx.watching(still_going(started.elapsed(), quiet_for(&heard, started)));
                    }
                }
            }
        };

        // Exited first: ordinarily the pipes close microseconds later and this
        // is the same drain finishing.
        //
        // The wait is generous because it is a wait and not a question. Two
        // seconds was not enough, and neither was five: under a full `cargo
        // xtask ci`, with a dozen other test binaries on the machine, an `echo`
        // paid the whole grace and was told something it had started was still
        // running. What it waits for is not a slow command — the command has
        // already exited — it is a scheduler, and no number is past what a
        // loaded machine can cost.
        //
        // So the claim is not the timing any more. Whether anything the command
        // started is still running is a question the operating system can be
        // asked outright, and `kill(-pgid, 0)` asks it: the shell was put in its
        // own group and has been reaped, so a group that still has a member has
        // one this command left behind. The wait stays, because the output has
        // to be drained either way and a drain that never ends must not hold
        // the turn.
        // Generous where the wait can end, short where something else ends it:
        // on a timeout the group is killed just below, and that is what closes
        // the write end.
        const PIPES_AFTER_EXIT: std::time::Duration = std::time::Duration::from_secs(30);
        const BEFORE_THE_KILL: std::time::Duration = std::time::Duration::from_secs(2);
        // `child.wait()` is what produced `Exited`, and waiting reaps — so the
        // shell is gone from the group by the time this asks, and a member left
        // is a member the command started.
        let still = group.alive();
        // Short where the wait cannot end and long where it can. A drain that
        // something is holding open never finishes, but what the command
        // already printed is in the pipe and reading it is immediate — skipping
        // the wait altogether lost it, which FreeBSD showed and macOS did not,
        // because there the bytes had already arrived.
        let grace = match (ended, still) {
            (Ended::Exited, Some(true)) => BEFORE_THE_KILL,
            (Ended::TimedOut, _) => BEFORE_THE_KILL,
            _ => PIPES_AFTER_EXIT,
        };
        let drained =
            tokio::time::timeout(grace, capture!()).await.is_ok() && !out.read_failed && !err.read_failed;
        #[cfg(windows)]
        let still = job_after_eof(ended, drained, still, || group.alive()).await;
        out.finish_filter();
        err.finish_filter();
        let removed = out.removed().plus(err.removed());
        // Where the group can be asked, its answer; elsewhere the wait is all
        // there is, which is what it was everywhere before this.
        let orphaned = ended == Ended::Exited && still.unwrap_or(!drained);

        if ended == Ended::TimedOut {
            // The whole group, not the shell: `sh -c` may fork rather than
            // exec, and killing the shell alone leaves the real work running.
            let killed = group.end();
            let _ = child.kill().await;
            let _ = child.wait().await;
            // How long it had been quiet when the clock ran out. Zero heard at
            // all means it never printed anything, and the whole allowance is
            // the silence.
            let silent_for = quiet_for(&heard, started);
            // A command that ran until the timeout is the one whose output is
            // most worth having, and the ends of it are the least of it.
            let mut printed = joined(&out, &err);
            let full_bytes = out.seen + err.seen;
            let truncated = removed.bytes > 0 || full_bytes > printed.len();
            printed.push_str(&removed.note());
            let kept = settle(spill, truncated);
            let mut outcome = ToolOutcome::error(format!(
                "{}{}",
                timed_out(timeout, killed, &printed, silent_for),
                kept.as_ref().map(|(note, _, _)| note.as_str()).unwrap_or("")
            ))
            .with("timed_out", true)
            .with(
                "processes_stopped",
                if ctx.require_command_cleanup {
                    quiesce_group(&group).await
                } else {
                    group.alive() == Some(false)
                },
            );
            outcome.full_bytes = full_bytes;
            outcome.truncated = truncated;
            outcome = removed.annotate(outcome);
            return Ok(_input.report(match kept {
                Some((_, path, _)) => outcome.with("output_file", path).with("output_complete", false),
                None => outcome,
            }));
        }
        // Already reaped on the path that ended on the exit rather than on the
        // output; waiting again there is a second wait for a process nobody is
        // waiting for.
        let status = match exited {
            Some(status) => Ok(status),
            None => child.wait().await,
        };

        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        let full = out.seen + err.seen;
        let mut combined = joined(&out, &err);
        let truncated = removed.bytes > 0 || full > combined.len().min(ctx.max_output_bytes);
        if truncated {
            combined = crate::elide_middle(&combined, ctx.max_output_bytes);
        }
        // Only the visible process-output prefix, before explanatory envelopes.
        // This is not a complete-output or goal-progress receipt.
        let cargo_diagnostic_bytes = format!("exit {code}\n").len() + combined.len();
        combined.push_str(&removed.note());

        let kept = settle(spill, truncated);

        // A refused write looks like any other permission error, and a model
        // that does not know the command was contained keeps trying: a failure
        // that reads as one says so, and what would widen it. Only that kind —
        // a note on every failure would have a missing Cargo.toml blamed on
        // the sandbox.
        let held = match (code != 0 && isolation.is_some(), denied(&combined), needs_a_raw_socket(&command)) {
            (true, true, _) => {
                "\n(ran contained: writes only to the workspace and scratch — `[sandbox] writable` adds a directory)"
            }
            // The one failure that is not about writing. Containment on Windows
            // is a low integrity level, and a raw socket is not something low
            // integrity may open — so this fails whatever the network allows,
            // and says so rather than leaving `General failure` to be read as a
            // broken machine.
            (true, false, true) => {
                "\n(ran contained: at a low integrity level, which cannot open the raw socket this \
                 needs — `[sandbox] isolate = \"off\"` runs it uncontained)"
            }
            _ => "",
        };
        // Said, because the difference matters to whoever reads the answer: the
        // command is over, and something it started is not — so what is above
        // is all of the output there will be, and the rest goes nowhere.
        let processes_stopped = if ctx.require_command_cleanup {
            quiesce_group(&group).await
        } else {
            group.alive() == Some(false)
        };
        let left_running = match (orphaned, processes_stopped, ctx.require_command_cleanup) {
            (true, true, true) => {
                "\n(the shell exited leaving descendants; its owned process group was stopped. Use `background: true` to retain a running job.)"
            }
            (_, false, true) => {
                "\n(owned process group cleanup could not be certified; inspect remaining processes before restoring file effects.)"
            }
            (true, _, false) => {
                "\n(the command finished, but something it started is still running and still holds the output — nothing it prints from here is captured. `background: true` keeps a command whose output you want.)"
            }
            _ => "",
        };
        let mut content = format!("exit {code}\n{combined}");
        let command_result_bytes = content.len();
        content.push_str(kept.as_ref().map(|(n, _, _)| n.as_str()).unwrap_or(""));
        content.push_str(held);
        content.push_str(left_running);
        let mut outcome = ToolOutcome {
            images: Vec::new(),
            content,
            is_error: code != 0,
            truncated,
            full_bytes: full,
            meta: Default::default(),
        }
        .with("exit_code", code)
        .with("cargo_command", cargo_output::eligible(&command))
        .with("processes_stopped", processes_stopped)
        .with("isolation", contained);
        outcome = removed.annotate(outcome);
        if code > 0 {
            outcome = outcome.with("cargo_diagnostic_bytes", cargo_diagnostic_bytes);
        }
        // Only complete captured output can establish an unchanged command
        // result. Later presentation notes and undo receipt ids are not output.
        if drained && !truncated {
            outcome = outcome.with("command_result_bytes", command_result_bytes);
        }
        cleanup.armed = false;
        Ok(_input.report(match kept {
            Some((_, path, complete)) => {
                outcome.with("output_file", path).with("output_complete", complete && drained && !orphaned)
            }
            None => outcome,
        }))
    }

    fn risk(&self, args: &serde_json::Value) -> crate::policy::Risk {
        crate::policy::Risk::Execute(Self::command_of(args))
    }
}

impl RunCommand {
    fn command_of(args: &serde_json::Value) -> String {
        args.get("command").and_then(|c| c.as_str()).unwrap_or_default().to_string()
    }
}

fn redact_command_result(outcome: &mut ToolOutcome, value: &str) {
    let boundaries = ["command_result_bytes", "cargo_diagnostic_bytes"].map(|key| {
        let prefix = outcome
            .meta
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .and_then(|bytes| outcome.content.get(..bytes))
            .map(|prefix| prefix.replace(value, "[redacted]"));
        (key, prefix)
    });
    outcome.content = outcome.content.replace(value, "[redacted]");
    for (key, prefix) in boundaries {
        outcome.meta.remove(key);
        if let Some(prefix) = prefix.filter(|prefix| outcome.content.starts_with(prefix)) {
            outcome.meta.insert(key.into(), serde_json::json!(prefix.len()));
        }
    }
}

#[cfg(test)]
mod command_result_tests {
    use super::*;

    #[test]
    fn diagnostic_boundary_tracks_masking_and_refuses_cross_boundary_secrets() {
        let prefix = "exit 101\nprivate\nerror[E0382]: moved";
        let mut outcome = ToolOutcome::error(format!("{prefix}\nerror[E0308]: later hook"))
            .with("cargo_diagnostic_bytes", prefix.len());
        redact_command_result(&mut outcome, "private");
        let length = outcome.meta["cargo_diagnostic_bytes"].as_u64().unwrap() as usize;
        assert_eq!(outcome.content.get(..length), Some("exit 101\n[redacted]\nerror[E0382]: moved"));
        let mut crossing = ToolOutcome::error("exit 101\nxNOTE").with("cargo_diagnostic_bytes", 10);
        redact_command_result(&mut crossing, "xNOTE");
        assert!(!crossing.meta.contains_key("cargo_diagnostic_bytes"));
    }

    #[test]
    fn redaction_preserves_the_output_boundary_before_appended_receipts() {
        for secret in ["z", "long-private-value", "\u{1f980}"] {
            let prefix = format!("exit 0\n{secret}\n");
            let mut outcome = ToolOutcome::ok(format!("{prefix}\n[receipt: changing-id]"))
                .with("command_result_bytes", prefix.len());
            redact_command_result(&mut outcome, secret);
            let bytes = outcome.meta["command_result_bytes"].as_u64().unwrap() as usize;
            assert_eq!(outcome.content.get(..bytes), Some("exit 0\n[redacted]\n"));
            assert!(outcome.content.ends_with("[receipt: changing-id]"));
        }
        let mut crossing = ToolOutcome::ok("exit 0\nxNOTE").with("command_result_bytes", 8);
        redact_command_result(&mut crossing, "xNOTE");
        assert!(!crossing.meta.contains_key("command_result_bytes"));
        assert_eq!(crossing.content, "exit 0\n[redacted]");
    }
}

/// Everything a command printed, kept on disk because the ends alone discard the
/// middle as they stream.
///
/// The head holds the first error and the tail holds why it failed, which is why
/// they are what the model is shown; but a run whose interesting line is the
/// four hundredth of two thousand has it nowhere. This is where it is, and the
/// model reaches it through the core's scoped, paged result reader.
pub(crate) struct Spill {
    file: std::fs::File,
    path: std::path::PathBuf,
    written: u64,
    cap: u64,
    /// Bytes the cap kept out. A spill that silently stops is a file that reads
    /// as a complete record of a command that printed less than it did.
    dropped: u64,
    failed: bool,
    redactions: Vec<Vec<u8>>,
    pending: Vec<u8>,
}

impl Spill {
    /// `None` when there is nowhere to put it, which is not an error: the ends
    /// are still what the model is shown either way.
    pub(crate) fn open(dir: &std::path::Path, cap: u64, redactions: Vec<String>) -> Option<Self> {
        if cap == 0 {
            return None;
        }
        std::fs::create_dir_all(dir).ok()?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // The clock alone is not unique: two delegated sub-agents starting
        // together get the same reading on a coarse one, and `File::create`
        // truncates — so the second would silently take the first's file.
        static NTH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nth = NTH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("{stamp:039}-{nth:06}.log"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).ok()?;
        let mut redactions: Vec<Vec<u8>> =
            redactions.into_iter().filter(|s| !s.is_empty()).map(String::into_bytes).collect();
        redactions.sort_by_key(|v| std::cmp::Reverse(v.len()));
        redactions.dedup();
        Some(Self { file, path, written: 0, cap, dropped: 0, failed: false, redactions, pending: Vec::new() })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        self.flush_redacted(false);
    }

    // Keep the possible start of a secret until the next chunk arrives. Raw
    // secret bytes never reach disk, even when a pipe read splits the value.
    pub(crate) fn flush_redacted(&mut self, finished: bool) {
        let overlap = self.redactions.first().map(|v| v.len().saturating_sub(1)).unwrap_or(0);
        let safe = if finished { self.pending.len() } else { self.pending.len().saturating_sub(overlap) };
        let mut i = 0;
        let mut clean = Vec::with_capacity(safe);
        while i < safe {
            if let Some(value) = self.redactions.iter().find(|value| self.pending[i..].starts_with(value)) {
                clean.extend_from_slice(b"${secret}");
                i += value.len();
            } else {
                clean.push(self.pending[i]);
                i += 1;
            }
        }
        self.pending.drain(..i);
        self.write_capped(&clean);
    }

    fn write_capped(&mut self, bytes: &[u8]) {
        use std::io::Write;
        let room = self.cap.saturating_sub(self.written) as usize;
        if room == 0 {
            self.dropped += bytes.len() as u64;
            return;
        }
        let taking = room.min(bytes.len());
        match self.file.write_all(&bytes[..taking]) {
            Ok(()) => {
                self.written += taking as u64;
                self.dropped += (bytes.len() - taking) as u64;
            }
            Err(_) => {
                self.dropped += bytes.len() as u64;
                self.failed = true;
                self.cap = self.written;
            }
        }
    }

    pub(crate) fn details(&self) -> (String, bool) {
        (self.path.display().to_string(), self.dropped == 0 && self.pending.is_empty())
    }

    /// What to tell the model, once the command has finished.
    fn note(&self) -> String {
        let past = match (self.failed, self.dropped) {
            (true, _) => ", output file write failed; capture incomplete".into(),
            (false, 0) => String::new(),
            (false, n) => format!(", {n} bytes past `[sandbox] max_spill_bytes` not kept"),
        };
        format!(
            "\n[whole output: {} ({} bytes{past}); read_result with source=output reads the captured bytes]",
            self.path.display(),
            self.written
        )
    }
}

/// Run it where the front end says, and report the same thing either way.
///
/// The runner does its own truncation, so the both-ends rule does not apply —
/// what is gained instead is the user watching it happen.
async fn elsewhere(
    terminals: &dyn crate::Terminals,
    command: &str,
    cwd: &std::path::Path,
    ctx: &ToolContext,
    timeout: std::time::Duration,
) -> Result<ToolOutcome> {
    let ran = terminals.run(command, cwd, ctx.max_output_bytes).await?;
    if ran.timed_out {
        // A terminal somebody else owns does not report when it last printed,
        // so nothing is claimed about it.
        return Ok(ToolOutcome::error(timed_out(timeout, true, &ran.output, std::time::Duration::ZERO))
            .with("timed_out", true));
    }
    Ok(ToolOutcome {
        images: Vec::new(),
        content: format!("exit {}\n{}", ran.exit_code, ran.output),
        is_error: ran.exit_code != 0,
        truncated: ran.truncated,
        full_bytes: ran.output.len(),
        meta: Default::default(),
    }
    .with("exit_code", i64::from(ran.exit_code)))
}

/// Whether output reads as a refusal by the operating system. Text, because
/// the kernel's answer reaches us as text: the shell prints it, and the exit
/// code says only that something failed.
/// Whether this command needs a raw socket, which a contained one cannot open.
///
/// Asked of the command rather than of what it printed, and that is the point.
/// Windows contains a command by running it at low integrity, and `ping` there
/// fails with `PING: transmit failed. General failure.` — measured, the same
/// `ping` answers when it is not contained. That sentence is not
/// permission-shaped, so the note below about writes never fired for it; and it
/// is localized, so matching it would work in English and nowhere else. The
/// name of the program is the same in every language.
fn needs_a_raw_socket(command: &str) -> bool {
    // The last component of the first word: a command may name the program by
    // its path, and the first segment of `C:\Windows\System32\ping.exe` asks
    // whether `C:` needs a socket.
    let word = command.split_whitespace().next().unwrap_or_default();
    let program = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    let program = program.trim_end_matches(".exe");
    ["ping", "tracert", "traceroute", "pathping", "arp"].contains(&program)
}

/// Whether this output is a refusal, in any language the machine speaks.
///
/// The list below is English and was all there was, so on a Windows speaking
/// anything else this answered `false` for every refusal there has ever been —
/// measured here, a contained write is refused with the twenty-one bytes
/// `Отказано в доступе.` and not one of these words. The machine's own wording
/// is asked for rather than translated: `FormatMessage` returns the same
/// sentence the command printed, because it is where the command got it.
fn denied(output: &str) -> bool {
    let lower = output.to_lowercase();
    const IN_ENGLISH: [&str; 7] = [
        "permission denied",
        "operation not permitted",
        "read-only file system",
        "access is denied",
        "eacces",
        "eperm",
        "erofs",
    ];
    if IN_ENGLISH.iter().any(|word| lower.contains(word)) {
        return true;
    }
    // Asked once: it is three calls into the operating system and the answer
    // cannot change while the process runs.
    static IN_THIS_LANGUAGE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    IN_THIS_LANGUAGE
        .get_or_init(|| rook_contain::refusals().iter().map(|r| r.to_lowercase()).collect())
        .iter()
        .any(|said| lower.contains(said.as_str()))
}

/// Start `command` the way the machine's shell would, with `env` added to
/// the child's, contained by `isolation` when there is one. Public because the
/// language-server installer runs `npm` and `go install` and needs the same
/// shell — on Windows `npm` is `npm.cmd`, and the shell is what knows that —
/// and `go install` needs `GOBIN` set.
pub fn spawn_shell(
    command: &str,
    cwd: &std::path::Path,
    env: &[(&str, &str)],
    isolation: Option<&crate::isolate::Isolation>,
) -> Result<tokio::process::Child> {
    if isolation.is_some_and(|i| i.network_policy.enabled) {
        return Err(ToolError::Denied(
            "domain-contained commands require the managed foreground launcher".into(),
        ));
    }
    Ok(spawn_shell_input(command, cwd, env, isolation, None)?.0)
}
pub(crate) struct InputTask {
    input: Option<tokio::task::JoinHandle<()>>,
    network: Option<crate::network::Proxy>,
}
impl InputTask {
    fn report(&self, outcome: ToolOutcome) -> ToolOutcome {
        match &self.network {
            Some(proxy) => outcome.with("network_policy", proxy.report()),
            None => outcome,
        }
    }
}
impl Drop for InputTask {
    fn drop(&mut self) {
        if let Some(task) = &self.input {
            task.abort();
        }
    }
}
pub(crate) fn spawn_shell_input(
    command: &str,
    cwd: &std::path::Path,
    env: &[(&str, &str)],
    isolation: Option<&crate::isolate::Isolation>,
    input: Option<std::sync::Arc<Vec<u8>>>,
) -> Result<(tokio::process::Child, InputTask)> {
    let network = match isolation.filter(|i| i.network_policy.enabled) {
        Some(isolation) => {
            if !cfg!(target_os = "macos") || isolation.proxy_port.is_some() {
                return Err(ToolError::Denied(
                    "domain broker requires supported OS containment; no fallback".into(),
                ));
            }
            Some(
                crate::network::Proxy::start(&isolation.network_policy)
                    .map_err(|e| ToolError::Denied(format!("cannot start domain broker: {e}")))?,
            )
        }
        None => None,
    };
    let broker_isolation = network.as_ref().zip(isolation).map(|(proxy, isolation)| {
        let mut isolation = isolation.clone();
        isolation.proxy_port = Some(proxy.port);
        isolation
    });
    let isolation = broker_isolation.as_ref().or(isolation);
    // `cmd /C` rather than PowerShell on Windows: it is always present, and a
    // skill that needs PowerShell invokes it explicitly. How each shell reads a
    // command line is [`rook_contain::shell`]'s question, asked in one place
    // because the two that asked it separately answered it differently.
    #[cfg(windows)]
    let mut cmd = match isolation {
        // The launcher runs `cmd /C` itself, in the directory it is told.
        Some(isolation) => {
            let mut c = crate::isolate::contained(command, isolation)
                .map_err(|e| ToolError::Io { path: cwd.to_path_buf(), source: e })?;
            c.env(crate::isolate::CWD_ENV, cwd);
            c
        }
        None => tokio::process::Command::from(rook_contain::shell(command)),
    };
    #[cfg(not(windows))]
    let mut cmd = match isolation {
        Some(isolation) => crate::isolate::contained(command, isolation)
            .map_err(|e| ToolError::Io { path: cwd.to_path_buf(), source: e })?,
        None => tokio::process::Command::from(rook_contain::shell(command)),
    };
    if let Some(proxy) = &network {
        let url = format!("http://127.0.0.1:{}", proxy.port);
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
            cmd.env(key, &url);
        }
        for key in ["NO_PROXY", "no_proxy"] {
            cmd.env(key, "");
        }
    }
    cmd.envs(env.iter().copied())
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        // Detach from the terminal's process group where the platform allows it,
        // so a runaway child does not inherit the TUI's signals.
        .kill_on_drop(true);
    // And no console: Windows gives one to every process it starts unless told
    // not to, and a console is a window. A turn that runs three commands threw
    // up three windows that opened and shut on the person's desktop.
    #[cfg(windows)]
    cmd.creation_flags(rook_contain::NO_WINDOW);
    #[cfg(unix)]
    // Its own process group, so a timeout can take the whole tree and a runaway
    // child does not inherit the TUI's terminal signals.
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| ToolError::Io { path: cwd.to_path_buf(), source: e })?;
    let task = if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        Some(tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        }))
    } else {
        None
    };
    Ok((child, InputTask { input: task, network }))
}

struct EnvironmentCancellation {
    lease: std::sync::Arc<crate::environments::Lease>,
    armed: bool,
}
impl Drop for EnvironmentCancellation {
    fn drop(&mut self) {
        if self.armed {
            self.lease.stop();
        }
    }
}

// Resolve dynamic helpers once before resource setup. The nested transport call
// receives that same admitted value for environment injection and output masking.
struct CallSecrets {
    values: std::collections::BTreeMap<String, String>,
    redactions: Vec<String>,
}
impl crate::Secrets for CallSecrets {
    fn value(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }
    fn redactions(&self) -> Vec<String> {
        self.redactions.clone()
    }
}

/// The environment a command's named secrets become, or why it cannot have
/// them.
///
/// `ROOK_SECRET_<NAME>`, upper-cased, because that is what a shell can read and
/// what `sshpass -e`, `PGPASSWORD` and every other program of that shape
/// expect. Resolved here and not before: a value that is fetched when it is
/// used is a value that is not sitting in memory for the rest of the turn.
fn secret_env(ctx: &ToolContext, names: &[String]) -> std::result::Result<Vec<(String, String)>, String> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let Some(secrets) = &ctx.secrets else {
        return Err("this front end has no secrets to give a command — `rook secrets add <name>` \
                    keeps one, and the terminal or the browser can set it"
            .into());
    };
    let mut env = Vec::new();
    for name in names {
        let Some(value) = secrets.value(name) else {
            return Err(format!(
                "no secret {name:?}, or it did not answer — `rook secrets ls` says which are set \
                 and which resolve"
            ));
        };
        env.push((format!("ROOK_SECRET_{}", name.to_uppercase().replace('-', "_")), value));
    }
    Ok(env)
}

/// An askpass helper for one secret, and the variables that point programs at
/// it.
///
/// `ssh` takes a password from a terminal and from nowhere else — not from an
/// argument, not from the environment — so a secret reaches it only through the
/// helper OpenSSH already asks for. The same three variables serve `git` over
/// HTTPS and `sudo -A`. The script holds no value: it prints the variable it
/// inherits, so what is on disk is a line of shell and what is in memory is the
/// same environment the command already has.
struct Askpass {
    env: Vec<(String, String)>,
    /// Held so the directory outlives the command and is removed with it. Unix
    /// only, and the field is gated rather than the struct: `tempfile` is a
    /// dependency of this crate on unix alone, and a field naming a crate that
    /// is not there fails to compile on Windows however unreachable the code
    /// around it is — which is what CI said and a macOS gate could not.
    #[cfg(unix)]
    _dir: tempfile::TempDir,
}

#[cfg(unix)]
fn askpass(variable: &str) -> Option<Askpass> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().ok()?;
    let path = dir.path().join("askpass");
    let mut file = std::fs::File::create(&path).ok()?;
    file.write_all(format!("#!/bin/sh\nprintf '%s\\n' \"${{{variable}}}\"\n").as_bytes()).ok()?;
    drop(file);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).ok()?;
    let at = path.display().to_string();
    Some(Askpass {
        env: vec![
            ("SSH_ASKPASS".into(), at.clone()),
            // OpenSSH only consults the helper without a terminal unless it is
            // told to; 8.4 and later take `force`, and older ones want a
            // `DISPLAY` set, which is why both are here.
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
            ("DISPLAY".into(), std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into())),
            ("GIT_ASKPASS".into(), at.clone()),
            ("SUDO_ASKPASS".into(), at),
        ],
        _dir: dir,
    })
}

/// No askpass on Windows: the programs that ask for one are not the ones people
/// run there, and inventing a path for it would be a mechanism nobody uses.
#[cfg(windows)]
fn askpass(_variable: &str) -> Option<Askpass> {
    None
}

/// Which of the two ends of a command arrived first.
///
/// The output ending and the command ending are not the same event, and a
/// command that backgrounds something ends without its output ever ending.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// The pipes reached EOF: everything that was going to be printed was.
    Drained,
    /// The shell exited while the pipes were still open, which is either
    /// microseconds of ordinary lag or a child holding them open for good.
    Exited,
    TimedOut,
}

// A Windows job may still count the exiting shell when wait() resolves.
// Only a fresh empty job after EOF can overturn that observation.
#[cfg(any(windows, test))]
async fn job_after_eof(
    ended: Ended,
    drained: bool,
    still: Option<bool>,
    mut alive: impl FnMut() -> Option<bool>,
) -> Option<bool> {
    if ended != Ended::Exited || !drained || still != Some(true) {
        return still;
    }
    for attempt in 0..6 {
        if attempt != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        match alive() {
            Some(false) => return Some(false),
            Some(true) => {}
            None => break,
        }
    }
    still
}

#[cfg(test)]
mod job_after_eof_tests {
    use super::{Ended, job_after_eof};

    #[tokio::test]
    async fn job_count_must_clear_before_reporting_complete_output() {
        let mut observations = [Some(true), Some(false)].into_iter();
        assert_eq!(
            job_after_eof(Ended::Exited, true, Some(true), || observations.next().unwrap()).await,
            Some(false)
        );
        for count in [None, Some(true)] {
            assert_eq!(job_after_eof(Ended::Exited, true, Some(true), || count).await, Some(true));
        }
        for (ended, drained) in [(Ended::TimedOut, true), (Ended::Exited, false), (Ended::Drained, true)] {
            assert_eq!(
                job_after_eof(ended, drained, Some(true), || panic!("unexpected poll")).await,
                Some(true)
            );
        }
    }
}

/// What to say about the kept copy, and where it is — or nothing, once the file
/// has been removed.
///
/// Only when something was actually left out. Naming a file that holds exactly
/// what is already on screen sends the model to read something it has, and a
/// copy of every `echo` ever run is the accumulator the cap exists to prevent.
fn settle(
    spill: Option<std::sync::Arc<std::sync::Mutex<Spill>>>,
    anything_lost: bool,
) -> Option<(String, String, bool)> {
    let spill = spill?;
    let mut spill = spill.lock().unwrap_or_else(|e| e.into_inner());
    spill.flush_redacted(true);
    if !anything_lost {
        let _ = std::fs::remove_file(&spill.path);
        return None;
    }
    Some((spill.note(), spill.path.display().to_string(), spill.dropped == 0))
}

/// How long a command has been quiet, from the clock the drains share.
///
/// Zero heard at all means it has printed nothing since it started, and then
/// the whole of the run is the silence.
fn quiet_for(heard: &std::sync::atomic::AtomicU64, started: std::time::Instant) -> std::time::Duration {
    match heard.load(std::sync::atomic::Ordering::Relaxed) {
        0 => started.elapsed(),
        at => started.elapsed().saturating_sub(std::time::Duration::from_millis(at)),
    }
}

/// What a command in flight says about itself.
///
/// Both numbers, because neither alone answers anything: running for four
/// minutes is a build or a wedge, and quiet for four minutes is the same two
/// until you know it has been running for four. Together they are a reading
/// somebody can act on without asking the operating system anything.
fn still_going(running: std::time::Duration, quiet: std::time::Duration) -> String {
    match quiet.as_secs() {
        quiet if quiet * 4 < running.as_secs() => format!("running {}s", running.as_secs()),
        quiet => format!("running {}s, quiet for {quiet}s", running.as_secs()),
    }
}

/// The same sentence wherever a command ran out of time: what it had printed is
/// the part worth reading, and a model told only that it timed out retries the
/// same command against the same limit.
///
/// `silent_for` is what makes the retry a decision rather than a reflex. A
/// command still printing when the clock ran out was working and wants a larger
/// `timeout_secs`; one that had said nothing for most of its allowance was
/// waiting on something — a prompt nobody is at, a lock, a host that will not
/// answer — and running it again with a bigger number buys the same wait twice.
/// Automatically killing the quiet one is the thing not done here, deliberately:
/// a single large crate compiles for minutes without printing a line, and a
/// mechanism that cannot tell that from a wedge would kill real work.
fn timed_out(
    limit: std::time::Duration,
    killed: bool,
    printed: &str,
    silent_for: std::time::Duration,
) -> String {
    // One piece of advice, not two: the sentence that follows used to end with
    // "pass a larger `timeout_secs`" whatever had happened, so a command that
    // had plainly been waiting on something was told in the same breath that a
    // larger allowance would not help and that it should ask for one.
    let advice = match silent_for.as_secs() {
        // Under a tenth of its allowance is a command that was still going.
        quiet if quiet * 10 < limit.as_secs() => {
            "It was still printing when the clock ran out, so pass a larger `timeout_secs` if it \
             needs longer."
                .to_string()
        }
        quiet => format!(
            "It printed nothing for the last {quiet}s of that, so it was waiting on something \
             rather than working, and a larger `timeout_secs` buys the same wait again. To watch \
             one instead of waiting blind on it: `background: true` starts it and returns at once, \
             `job` says how long it has been running and how long it has been quiet, and anything \
             you run in between can ask the operating system about the processes themselves."
        ),
    };
    format!(
        "command timed out after {}s{}. {advice} What it printed first:\n{printed}",
        limit.as_secs(),
        if killed { " and was killed" } else { " and could not be killed" },
    )
}

/// Both streams as the model reads them, with stderr marked only when there is
/// some: a command that printed nothing to it should not appear to have.
fn joined(out: &Ends, err: &Ends) -> String {
    let mut combined = out.text();
    if err.seen > 0 {
        combined.push_str("\n--- stderr ---\n");
        combined.push_str(&err.text());
    }
    combined
}

/// Stop a child, and everything it started where the platform can say so.
///
/// The only place that difference is spelled out: a caller says "stop this" and
/// gets an answer, rather than each one branching on the platform.
///
/// The group is passed in rather than taken from the child here, and it has to
/// be the one taken when the command started. On unix either would do — a
/// process group is the same group whenever it is asked for. On Windows a job
/// holds the process it is given and everything that process starts *after*
/// the assignment, so a job made at this moment holds the shell alone and
/// whatever it had already started is outside it. Building one here compiled,
/// ran, returned `true`, and left the grandchild running.
pub(crate) async fn kill_tree(child: &mut tokio::process::Child, group: &Group) -> bool {
    // Both platforms can say so now. The `cfg(unix)` that used to be here left
    // Windows killing the shell and nothing it had started, which is the case
    // this function exists for.
    if group.end() {
        return true;
    }
    child.kill().await.is_ok()
}

pub(crate) async fn quiesce_group(group: &Group) -> bool {
    if group.alive() == Some(false) {
        return true;
    }
    group.end();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match group.alive() {
            Some(false) => return true,
            None => return false,
            Some(true) if std::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await
            }
            Some(true) => return false,
        }
    }
}

/// Everything one command started, whatever the platform calls it.
///
/// Lives in `rook-contain` now: it is a platform question, and a second caller
/// turned up in `rook eval`, where a check that outran its deadline left the
/// shell killed and `sleep 60` still holding the pipe — the same bug this had
/// already been written to fix.
pub(crate) use rook_contain::Group;

struct CommandCleanup<'a> {
    group: &'a Group,
    armed: bool,
}
impl Drop for CommandCleanup<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.group.end();
        }
    }
}

/// Both ends of a stream, bounded, and how much went past.
///
/// Reading to the end and cutting afterwards works until a command emits more
/// than memory. Keeping only the tail is what that first became, and it loses a
/// compiler's first error — the one that caused every later line. So both ends
/// are kept while reading, and the middle never lands anywhere.
struct Ends {
    read_failed: bool,
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    seen: usize,
    shown: usize,
    cap: usize,
    filter: Option<cargo_output::Filter>,
    /// Shared with the other stream, so the file holds both in the order they
    /// arrived — which is the order a terminal would have shown them.
    spill: Option<std::sync::Arc<std::sync::Mutex<Spill>>>,
    /// Milliseconds since the command started, at the last byte either stream
    /// produced. Shared with the other stream and read from outside the drain,
    /// which is why it is an atomic and not a field: the drain holds `&mut
    /// self` for as long as the command runs, and the question "has it printed
    /// anything lately" has to be answerable while it does.
    heard: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// When the command started, so `heard` is a duration and not a clock.
    started: std::time::Instant,
    activity: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
}

impl Ends {
    fn new(
        cap: usize,
        spill: Option<std::sync::Arc<std::sync::Mutex<Spill>>>,
        heard: std::sync::Arc<std::sync::atomic::AtomicU64>,
        started: std::time::Instant,
        activity: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
        filtering: bool,
    ) -> Self {
        Self {
            read_failed: false,
            head: Vec::new(),
            tail: Default::default(),
            seen: 0,
            shown: 0,
            cap,
            filter: filtering.then(cargo_output::Filter::default),
            spill,
            heard,
            started,
            activity,
        }
    }

    fn keep(&mut self, bytes: &[u8]) {
        self.shown = self.shown.saturating_add(bytes.len());
        for &byte in bytes {
            if self.head.len() < self.cap {
                self.head.push(byte);
            } else {
                self.tail.push_back(byte);
                if self.tail.len() > self.cap {
                    self.tail.pop_front();
                }
            }
        }
    }

    fn finish_filter(&mut self) {
        if let Some(mut filter) = self.filter.take() {
            filter.finish(|bytes| self.keep(bytes));
            self.filter = Some(filter);
        }
    }

    fn removed(&self) -> cargo_output::Removed {
        self.filter.as_ref().map(|filter| filter.removed).unwrap_or_default()
    }

    async fn drain(&mut self, reader: &mut (impl tokio::io::AsyncRead + Unpin)) {
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.read_failed = true;
                    break;
                }
            };
            if let Some(spill) = &self.spill {
                spill.lock().unwrap_or_else(|e| e.into_inner()).write(&chunk[..n]);
            }
            self.seen += n;
            if let Some(activity) = &self.activity {
                // try_update is newer than the supported Rust 1.90 toolchain.
                #[allow(deprecated)]
                let _ = activity.fetch_update(
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                    |previous| Some(previous.saturating_add(n as u64)),
                );
            }
            self.heard.store(self.started.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
            if let Some(mut filter) = self.filter.take() {
                filter.feed(&chunk[..n], |bytes| self.keep(bytes));
                self.filter = Some(filter);
            } else {
                self.keep(&chunk[..n]);
            }
        }
    }

    /// Decoded at the end and not as it arrives, because both ends are cut to a
    /// byte cap and a character does not respect one.
    fn text(&self) -> String {
        let head = rook_contain::printed(&self.head);
        if self.tail.is_empty() {
            return head.into_owned();
        }
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let dropped = self.shown - self.head.len() - self.tail.len();
        let gap = match dropped {
            0 => String::new(),
            n => format!("\n[{n} bytes elided from the middle]\n"),
        };
        format!("{head}{gap}{}", rook_contain::printed(&tail))
    }
}

#[cfg(test)]
mod what_a_contained_command_cannot_do {
    use super::needs_a_raw_socket;

    /// Asked of the program's name, because the alternative does not work.
    ///
    /// A contained command runs at low integrity on Windows and `ping` there
    /// fails with `PING: transmit failed. General failure.` while the same
    /// `ping` uncontained replies — run both ways through the launcher to be
    /// sure. That sentence is not permission-shaped, so the note about writes
    /// never fired for it, and it is localized, so matching it would work in
    /// English and nowhere else. A program's name is the same in every
    /// language.
    ///
    /// Only the predicate is tested, and that is the whole of what can be:
    /// containment on Windows needs the running process to be a rook binary,
    /// deliberately — a test binary started as the launcher would run whatever
    /// it was — so nothing in a test can be contained and reach the message.
    /// A refusal is recognised in whatever language the machine speaks.
    ///
    /// The list was English and that was all, so on a Windows speaking anything
    /// else this had never once been true: a contained write here is refused
    /// with `Отказано в доступе.` and the note that explains containment was
    /// never reached. The test that covered it passed all the while by being
    /// skipped — `available()` caches its probe in a `OnceLock`, and whichever
    /// of the parallel tests asked first decided for all of them.
    ///
    /// Asserted against what the machine says rather than against a translation
    /// written here, or this would be a test about which desktop it runs on.
    #[test]
    fn a_refusal_is_recognised_in_the_language_this_machine_speaks() {
        assert!(super::denied("touch: cannot touch 'x': Permission denied"), "English, as before");

        let named = rook_contain::refusals();
        // The precondition: there is something to have asked. Off Windows the
        // list is empty on purpose, because the English one already covers it.
        assert!(!cfg!(windows) || !named.is_empty(), "the system named no refusal at all");
        for said in &named {
            assert!(super::denied(&format!("cmd: {said}.")), "and the machine's own wording: {said}");
        }

        // And an ordinary failure is still not a refusal, or the note would be
        // on everything and mean nothing.
        assert!(!super::denied("error: could not find `Cargo.toml` in this directory"));
    }

    #[test]
    fn a_program_that_needs_a_raw_socket_is_recognised_however_it_is_named() {
        assert!(needs_a_raw_socket("ping -n 2 127.0.0.1"));
        assert!(needs_a_raw_socket("  tracert example.com"), "leading space");
        assert!(needs_a_raw_socket("PING.EXE -t host"), "as Windows spells it");
        assert!(needs_a_raw_socket(r"C:\Windows\System32\ping.exe -n 1 ::1"), "named by its path");
        assert!(needs_a_raw_socket("/usr/bin/traceroute host"), "and the other separator");

        // A name that merely starts the same is a different program, and the
        // note would be wrong rather than merely unhelpful.
        assert!(!needs_a_raw_socket("pingpong --serve"));
        assert!(!needs_a_raw_socket("cargo test ping"), "the word elsewhere is not the program");
        assert!(!needs_a_raw_socket(""), "and nothing at all is not a program");
    }
}

#[cfg(test)]
mod saying_what_it_is_doing {
    use super::still_going;
    use std::time::Duration;

    /// What a call in flight says answers the question the window cannot.
    ///
    /// The window can time its own silence; only the call knows whether
    /// anything is happening inside it. Running for four minutes is a build or
    /// a wedge, and quiet for four minutes is the same two until you know it
    /// has been running for four — so the line carries the silence only when
    /// the silence is most of the run, and says just the time when it is not.
    /// A command that timed out says whether it was working or waiting.
    ///
    /// The advice differs and they are not both true at once: a command still
    /// printing wants a larger `timeout_secs`, and one that had gone quiet
    /// would spend the larger number on the same wait. The sentence used to end
    /// with the invitation whatever had happened.
    #[test]
    fn a_timeout_advises_on_what_the_command_was_actually_doing() {
        use super::timed_out;
        let limit = Duration::from_secs(120);

        let working = timed_out(limit, true, "compiling", Duration::from_secs(2));
        assert!(working.contains("still printing"), "{working}");
        assert!(working.contains("larger `timeout_secs`"), "which is the right answer: {working}");

        let waiting = timed_out(limit, true, "", Duration::from_secs(119));
        assert!(waiting.contains("printed nothing for the last 119s"), "{waiting}");
        assert!(waiting.contains("buys the same wait again"), "{waiting}");
        assert!(
            waiting.contains("background: true"),
            "and says what to do instead of waiting blind: {waiting}"
        );
    }

    #[test]
    fn a_call_in_flight_names_its_silence_only_when_the_silence_is_the_story() {
        let busy = still_going(Duration::from_secs(300), Duration::from_secs(2));
        assert_eq!(busy, "running 300s", "a command printing as it goes says how long, and no more");

        let wedged = still_going(Duration::from_secs(300), Duration::from_secs(295));
        assert_eq!(
            wedged, "running 300s, quiet for 295s",
            "and one that has said nothing for almost all of it says that instead"
        );
    }
}

#[cfg(test)]
mod spill_redaction_tests {
    use super::Spill;

    #[test]
    fn a_secret_split_between_pipe_reads_never_reaches_the_spill() {
        let dir = tempfile::tempdir().unwrap();
        let mut spill = Spill::open(dir.path(), 10_000, vec!["very-private-secret".into()]).unwrap();
        spill.write(b"prefix very-pri");
        let on_disk = std::fs::read(&spill.path).unwrap();
        assert!(!String::from_utf8_lossy(&on_disk).contains("very-pri"));
        spill.write(b"vate-secret suffix");
        spill.flush_redacted(true);
        assert_eq!(std::fs::read_to_string(&spill.path).unwrap(), "prefix ${secret} suffix");
        assert_eq!(spill.dropped, 0);
    }
}
