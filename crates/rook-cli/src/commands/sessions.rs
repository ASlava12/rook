//! Session inspection, recovery, rewind and search.

use crate::args::SessionCmd;
use crate::session_id;
use crate::{fmt, source::Source};
use anyhow::Result;
use rook_core::SessionSummary;
use std::path::Path;

pub(crate) fn background_arguments(session: u128, arguments: &str) -> Result<(u128, Option<String>)> {
    anyhow::ensure!(arguments.len() <= 128, "background arguments exceed 128 bytes");
    let mut words = arguments.split_whitespace().peekable();
    let selected = if words.peek().is_some_and(|w| *w != "--after") {
        rook_store::parse_session_id(words.next().unwrap_or_default())
            .ok_or_else(|| anyhow::anyhow!("use /background [session-id] [--after CURSOR]"))?
    } else {
        session
    };
    let after = match words.next() {
        None => None,
        Some("--after") => Some(
            words
                .next()
                .and_then(rook_store::parse_session_id)
                .map(rook_store::format_session_id)
                .ok_or_else(|| anyhow::anyhow!("invalid background scan cursor"))?,
        ),
        _ => anyhow::bail!("use /background [session-id] [--after CURSOR]"),
    };
    anyhow::ensure!(words.next().is_none(), "use /background [session-id] [--after CURSOR]");
    Ok((selected, after))
}

pub(crate) fn worktree_arguments(arguments: &str) -> Result<(u128, Option<String>)> {
    anyhow::ensure!(arguments.len() <= 256, "worktree arguments exceed 256 bytes");
    let fields: Vec<_> = arguments.split_whitespace().collect();
    anyhow::ensure!(
        fields.len() == 1 || (fields.len() == 3 && fields[1] == "restore"),
        "use /worktree <child-id> [restore <review_token>]"
    );
    let child = session_id(fields[0])?;
    Ok((child, fields.get(2).map(|s| (*s).to_owned())))
}

pub(crate) fn describe_turns(page: &rook_core::turns::Page) -> String {
    let mut text = rook_core::turns::describe(page);
    for entry in &page.items {
        text.push_str("\n\n");
        text.push_str(&rook_core::turns::entry_text(entry));
    }
    if let Some(before) = page.before {
        text.push_str(&format!("\n\nOlder results: --before {before} (REPL: /turns {before})"));
    }
    text
}

pub(crate) fn diagnostic_arguments(arguments: &str) -> Result<(bool, std::path::PathBuf)> {
    let arguments = arguments.trim();
    let (logs, rest) = if arguments == "--logs" {
        (true, "")
    } else if let Some(rest) = arguments.strip_prefix("--logs ") {
        (true, rest.trim())
    } else {
        (false, arguments)
    };
    anyhow::ensure!(!rest.starts_with("--"), "use /diagnostics [--logs] [new-file-path]");
    let path = if rest.is_empty() {
        let directory = rook_core::paths::home().join("diagnostics");
        std::fs::create_dir_all(&directory)?;
        directory.join(format!(
            "rook-diagnostics-{}.json",
            rook_store::format_session_id(rook_store::new_session_id())
        ))
    } else {
        rest.into()
    };
    Ok((logs, path))
}

pub(crate) fn selection_arguments(text: &str) -> Result<(String, Option<rook_llm::Effort>)> {
    anyhow::ensure!(text.len() <= 320, "model selection exceeds 320 bytes");
    let (name, effort) = match text.rsplit_once(" --effort ") {
        Some((name, effort)) => (
            name.trim(),
            Some(
                rook_llm::Effort::parse(effort.trim())
                    .ok_or_else(|| anyhow::anyhow!("use --effort low|medium|high|xhigh|max"))?,
            ),
        ),
        None => (text.trim(), None),
    };
    anyhow::ensure!(!name.is_empty() && !name.contains(" --"), "use /model NAME [--effort LEVEL]");
    Ok((name.to_owned(), effort))
}

pub(crate) fn cmd_session(source: &Source, cmd: SessionCmd, workspace: &Path, json: bool) -> Result<()> {
    if let SessionCmd::Results { id } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", serde_json::to_string_pretty(&source.delegated_results(session)?)?);
        return Ok(());
    }
    if let SessionCmd::LastAnswer { id, summary } = &cmd {
        let session = source.session_named(id, workspace)?;
        let answer = source.last_answer(session, *summary)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&answer)?);
        } else {
            let safe: String =
                answer.text.chars().filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t')).collect();
            println!("{safe}");
            if answer.truncated {
                eprintln!("Bounded excerpt; full answer is saved at event #{}", answer.seq);
            }
        }
        return Ok(());
    }
    if let SessionCmd::Model { id, model, effort, request_id, revision } = &cmd {
        let session = source.session_named(id, workspace)?;
        if let Some(model) = model {
            let revision = match revision {
                Some(value) => *value,
                None => source.model_selection(session)?.revision,
            };
            let receipt = source.select_model(
                session,
                &rook_core::model_selection::Request {
                    effort: effort.as_deref().and_then(rook_llm::Effort::parse),
                    id: request_id
                        .clone()
                        .unwrap_or_else(|| rook_store::format_session_id(rook_store::new_session_id())),
                    expected_revision: revision,
                    model: model.clone(),
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
        } else {
            println!("{}", serde_json::to_string_pretty(&source.model_selection(session)?)?);
        }
        return Ok(());
    }
    if let SessionCmd::Attention { after, limit } = &cmd {
        let page = source.attention(&rook_core::attention::Query { after: after.clone(), limit: *limit })?;
        println!(
            "{}",
            if json { serde_json::to_string_pretty(&page)? } else { rook_core::attention::describe(&page) }
        );
        return Ok(());
    }
    if let SessionCmd::Recipes { id, request } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", source.recipes_command(session, request)?);
        return Ok(());
    }
    if let SessionCmd::Environment { id, request } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", source.environment_command(session, request)?);
        return Ok(());
    }
    if let SessionCmd::Learning { id, request } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", source.learning_command(session, request)?);
        return Ok(());
    }
    if let SessionCmd::Experiment { id, request } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", source.experiment_command(session, request)?);
        return Ok(());
    }
    if let SessionCmd::ShellUndo { id, request } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", source.shell_undo_command(session, request)?);
        return Ok(());
    }
    if let SessionCmd::Review { id, request } = &cmd {
        let session = source.session_named(id, workspace)?;
        println!("{}", source.review_command(session, request)?);
        return Ok(());
    }
    if let SessionCmd::Recall { request } = &cmd {
        let response = source.session_recall(&rook_core::session_recall::arguments(request)?)?;
        println!(
            "{}",
            if json {
                serde_json::to_string_pretty(&response)?
            } else {
                rook_core::session_recall::describe(&response)
            }
        );
        return Ok(());
    }
    if let SessionCmd::Worktree { parent, child, restore } = &cmd {
        let parent = source.session_named(parent, workspace)?;
        let child = session_id(child)?;
        println!("{}", serde_json::to_string_pretty(&source.worktree(parent, child, restore.as_deref())?)?);
        return Ok(());
    }
    if let SessionCmd::SummaryDraft { source: from, target, suggest } = &cmd {
        let from = source.session_named(from, workspace)?;
        let to = source.session_named(target, workspace)?;
        let draft = if *suggest {
            source.branch_summary_suggest(from, to)?
        } else {
            source.branch_summary_draft(from, to)?
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&draft)?);
        } else {
            print!("{}", draft.text);
            if draft.omitted_earlier {
                println!("Earlier events were omitted from this bounded excerpt.");
            }
        }
        return Ok(());
    }
    if let SessionCmd::Summary { source: from, target, text, source_through } = &cmd {
        let from = source.session_named(from, workspace)?;
        let to = source.session_named(target, workspace)?;
        let event = source.transfer_branch_summary_at(from, to, *source_through, text)?;
        if json {
            println!(
                "{}",
                serde_json::json!({ "target": rook_store::format_session_id(to), "event": event })
            );
        } else {
            println!(
                "saved attributed branch summary at event #{event} in {}",
                rook_store::format_session_id(to)
            );
        }
        return Ok(());
    }
    if let SessionCmd::Rename { id, title } = &cmd {
        let renamed = source.rename_branch(source.session_named(id, workspace)?, title)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&renamed)?);
        } else {
            println!("renamed {} to {}", renamed.id, renamed.title);
        }
        return Ok(());
    }
    if let SessionCmd::Bookmarks { id } = &cmd {
        let page = source.bookmarks(source.session_named(id, workspace)?)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&page)?);
        } else if page.items.is_empty() {
            println!("no bookmarks");
        } else {
            for bookmark in page.items {
                println!(
                    "#{} {}{}",
                    bookmark.seq,
                    bookmark.label,
                    if bookmark.available { "" } else { " [event unavailable]" }
                );
            }
        }
        return Ok(());
    }
    if let SessionCmd::Bookmark { id, event, label } = &cmd {
        let page = source.mark_bookmark(source.session_named(id, workspace)?, *event, label)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&page)?);
        } else {
            println!("bookmarked event #{event}");
        }
        return Ok(());
    }
    if let SessionCmd::Unbookmark { id, event } = &cmd {
        let page = source.mark_bookmark(source.session_named(id, workspace)?, *event, "")?;
        if json {
            println!("{}", serde_json::to_string_pretty(&page)?);
        } else {
            println!("removed bookmark for event #{event}");
        }
        return Ok(());
    }
    if let SessionCmd::Branch { id, event } = &cmd {
        let forked = source.branch_from_event(source.session_named(id, workspace)?, *event)?;
        // Always structured: the complete draft and attachments must survive
        // when this command is piped into another editor or client.
        println!("{}", serde_json::to_string_pretty(&forked)?);
        return Ok(());
    }
    if let SessionCmd::Background { id, after } = &cmd {
        let page = source.background_page(source.session_named(id, workspace)?, after.as_deref(), None)?;
        println!(
            "{}",
            if json { serde_json::to_string_pretty(&page)? } else { rook_core::background::describe(&page) }
        );
        return Ok(());
    }
    if let SessionCmd::Tree { id, after } = &cmd {
        let page = source.branch_page(source.session_named(id, workspace)?, after.as_deref())?;
        println!(
            "{}",
            if json { serde_json::to_string_pretty(&page)? } else { rook_core::branches::describe(&page) }
        );
        return Ok(());
    }
    if let SessionCmd::Turns { id, before } = &cmd {
        let page = source.turn_results(source.session_named(id, workspace)?, *before)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&page)?);
        } else {
            println!("{}", describe_turns(&page));
        }
        return Ok(());
    }
    if let SessionCmd::Queue { id, action } = &cmd {
        let session = source.session_named(id, workspace)?;
        let value = super::queue::execute(source, session, action.as_ref())?;
        println!(
            "{}",
            if json { serde_json::to_string_pretty(&value)? } else { super::queue::describe(&value)? }
        );
        return Ok(());
    }
    if let SessionCmd::Diagnostics { id, output, logs } = &cmd {
        let report = source.diagnostics(source.session_named(id, workspace)?, *logs)?;
        match output {
            Some(path) => {
                println!("{}", report.save(path)?.display());
            }
            None => println!("{}", report.json()?),
        }
        return Ok(());
    }
    if let SessionCmd::ModelCalls { id, from, through, purpose, format, output } = &cmd {
        let format = serde_json::from_value(serde_json::Value::String(format.clone()))?;
        anyhow::ensure!(
            output.is_some() || format == rook_core::model_calls::Format::Preview,
            "records and dataset exports require --output NEW_FILE; use --format preview for metadata"
        );
        let purpose = purpose
            .as_ref()
            .map(|p| serde_json::from_value(serde_json::Value::String(p.clone())))
            .transpose()?;
        let report = source.model_calls(
            source.session_named(id, workspace)?,
            &rook_core::model_calls::ReadRequest { from: *from, through: *through, purpose, format },
        )?;
        match output {
            Some(path) => {
                super::model_calls::save(&report, path)?;
                println!(
                    "{}",
                    serde_json::json!({"path":path,"from":report.from,"through":report.through,
                    "calls":report.calls.len(),"eligible":report.eligible,"exclusions":report.exclusions})
                );
            }
            None => println!("{}", String::from_utf8(report.bytes()?)?),
        }
        return Ok(());
    }
    if let SessionCmd::ExportHtml { id, from, through, output, profile, preview } = &cmd {
        let session = source.session_named(id, workspace)?;
        let profile = rook_core::conversation_export::Profile::parse(profile).map_err(anyhow::Error::msg)?;
        if *preview {
            let report = source.conversation_export(
                session,
                &rook_core::conversation_export::Request { from: *from, through: *through, profile },
            )?;
            println!("{}", report.preview_json()?);
            return Ok(());
        }
        let output = output.as_deref().ok_or_else(|| anyhow::anyhow!("choose --output or --preview"))?;
        let report = super::html_export::save(source, session, *from, *through, output, profile)?;
        if json {
            println!(
                "{}",
                serde_json::json!({"path":output,"events":report.events,
                "shortened":report.shortened,"from":report.from,"through":report.through,"omitted":report.omitted,"profile":report.profile})
            );
        } else {
            println!(
                "saved {} event(s) to {} ({} shortened bodies)",
                report.events,
                output.display(),
                report.shortened
            );
        }
        return Ok(());
    }
    // Both read, and both are what somebody wants while the daemon is up.
    if let SessionCmd::Recovery { id, family, acknowledge, note } = &cmd {
        let session = source.session_named(id, workspace)?;
        let session = if *family {
            rook_core::execution::recovery_root(session, |id| source.session_metadata(id))?
        } else {
            session
        };
        if let Some(operation) = acknowledge {
            source.acknowledge_operation(session, operation, note.as_deref().unwrap_or_default())?;
        }
        println!("{}", serde_json::to_string_pretty(&source.execution(session)?)?);
        return Ok(());
    }
    if let SessionCmd::Ls { all } = cmd {
        return show_sessions(&source.sessions()?, workspace, all, json);
    }
    match &cmd {
        SessionCmd::History { id, from, before, limit } => {
            let page = source.transcript_page(
                source.session_named(id, workspace)?,
                &rook_core::transcript::PageRequest { from: *from, before: *before, limit: *limit },
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&page)?);
            } else {
                show_transcript(&page.items, false)?;
                if let Some(before) = page.previous {
                    println!("earlier: --before {before}");
                }
                if let Some(from) = page.next {
                    println!("later: --from {from}");
                }
            }
            return Ok(());
        }
        SessionCmd::Find { id, query, from, offset, through } => {
            let result = source.transcript_search(
                source.session_named(id, workspace)?,
                query,
                rook_core::transcript::Cursor { seq: *from, offset: *offset, through: *through },
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                for hit in &result.hits {
                    println!(
                        "#{} {} {} (byte {})\n{}",
                        hit.seq, hit.kind, hit.label, hit.offset, hit.snippet
                    );
                }
                if let Some(next) = result.next {
                    println!(
                        "continue search: --from {} --offset {} --through {}",
                        next.seq,
                        next.offset,
                        next.through.unwrap_or(0)
                    );
                } else if result.hits.is_empty() {
                    println!("no matches in the remaining history");
                }
            }
            return Ok(());
        }
        SessionCmd::Entry { id, seq, offset } => {
            let session = source.session_named(id, workspace)?;
            let page = source.transcript_entry(session, *seq, *offset)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&page)?);
            } else {
                println!(
                    "#{} {} byte {} / {}\n{}",
                    page.entry.seq, page.entry.kind, page.offset, page.total_bytes, page.entry.body
                );
                if let Some(measurement) = page.entry.tool_measurement {
                    println!("{}", measurement.text());
                }
                if let Some(details) = &page.entry.tool_details {
                    println!("{}", details.text());
                }
                if let Some(note) = page.entry.change_note {
                    println!("saved changes: event #{note} · read with session entry {id} {note}");
                }
                if let Some(note) = page.entry.image_note {
                    println!(
                        "saved image source #{note} · export: rook session image {} {seq} --index 0 --output NEW_FILE",
                        rook_store::format_session_id(session)
                    );
                }
                if let Some(offset) = page.next_offset {
                    println!("next: --offset {offset}");
                }
            }
            return Ok(());
        }
        SessionCmd::Quote { id, seq, offset } => {
            let quote = source.transcript_quote(source.session_named(id, workspace)?, *seq, *offset)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&quote)?);
            } else {
                println!("{}", quote.text);
            }
            return Ok(());
        }
        SessionCmd::Image { id, seq, index, output } => {
            use std::io::Write;
            let session = source.session_named(id, workspace)?;
            let image = source.transcript_image(session, *seq, *index)?;
            let bytes = image.bytes()?;
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(output)?;
            if let Err(error) = file.write_all(&bytes).and_then(|()| file.flush()) {
                drop(file);
                let _ = std::fs::remove_file(output);
                return Err(error.into());
            }
            let source = format!(
                "session {} · result #{seq} · image source #{} · image {} of {}",
                rook_store::format_session_id(session),
                image.note_seq,
                index + 1,
                image.count
            );
            if json {
                println!(
                    "{}",
                    serde_json::json!({"path":output,"source":source,"bytes":bytes.len(),
                    "mime_type":image.image.mime_type,"width":image.image.width,"height":image.image.height})
                );
            } else {
                println!(
                    "saved {} ({source}; historical tool output) to {}",
                    image.image.mime_type,
                    output.display()
                );
            }
            return Ok(());
        }
        _ => {}
    }
    if let SessionCmd::Show { id, from, limit, max_body } = &cmd {
        let session = source.session_named(id, workspace)?;
        let entries = source.transcript(session, *from, *limit, *max_body)?;
        return show_transcript(&entries, json);
    }
    if let SessionCmd::Diff { id, stat } = &cmd {
        let session = source.session_named(id, workspace)?;
        return show_changes(&source.changes(session, !stat)?, json);
    }
    if let SessionCmd::Context { id, window } = &cmd {
        let session = source.session_named(id, workspace)?;
        return show_context(&source.context_usage(session, *window, workspace)?, json);
    }
    // Writes the daemon's API serves, routed for the same reason the reads
    // are: the store takes one writer, and stopping the daemon to set a goal
    // is not an answer.
    if let SessionCmd::Goal { id, goal } = &cmd {
        let session = source.session_named(id, workspace)?;
        if goal.is_empty() {
            match source.goal(session)? {
                Some(goal) => println!("{goal}"),
                None => println!("no goal set for this session"),
            }
            return Ok(());
        }
        source.set_goal(session, &goal.join(" "))?;
        println!("goal set");
        return Ok(());
    }
    if let SessionCmd::Rewind { id, to, keep_files } = &cmd {
        let session = source.session_named(id, workspace)?;
        return show_rewind(&source.rewind(session, *to, !keep_files)?, *keep_files, json);
    }
    match cmd {
        SessionCmd::Worktree { .. }
        | SessionCmd::SummaryDraft { .. }
        | SessionCmd::Summary { .. }
        | SessionCmd::Rename { .. }
        | SessionCmd::Bookmarks { .. }
        | SessionCmd::Bookmark { .. }
        | SessionCmd::Unbookmark { .. }
        | SessionCmd::Branch { .. }
        | SessionCmd::Tree { .. }
        | SessionCmd::Background { .. }
        | SessionCmd::Turns { .. }
        | SessionCmd::Queue { .. }
        | SessionCmd::History { .. }
        | SessionCmd::Recall { .. }
        | SessionCmd::Review { .. }
        | SessionCmd::ShellUndo { .. }
        | SessionCmd::Experiment { .. }
        | SessionCmd::Recipes { .. }
        | SessionCmd::Environment { .. }
        | SessionCmd::Learning { .. }
        | SessionCmd::ExportHtml { .. }
        | SessionCmd::ModelCalls { .. }
        | SessionCmd::Attention { .. }
        | SessionCmd::Model { .. }
        | SessionCmd::LastAnswer { .. }
        | SessionCmd::Results { .. }
        | SessionCmd::Find { .. }
        | SessionCmd::Entry { .. }
        | SessionCmd::Image { .. }
        | SessionCmd::Quote { .. }
        | SessionCmd::Diagnostics { .. }
        | SessionCmd::Recovery { .. }
        | SessionCmd::Ls { .. }
        | SessionCmd::Show { .. }
        | SessionCmd::Diff { .. }
        | SessionCmd::Context { .. }
        | SessionCmd::Goal { .. }
        | SessionCmd::Rewind { .. } => unreachable!("routed above"),
        SessionCmd::Move { id, to } => {
            let session = source.session_named(&id, workspace)?;
            let home = source.move_session(session, &to)?;
            println!("this session's turns now run in {home}");
        }
        SessionCmd::Fork { id, at } => {
            let (forked, events) = source.fork_session(source.session_named(&id, workspace)?, at)?;
            println!("forked {events} events into {forked}");
        }
        SessionCmd::Rm { id } => {
            let removed = source.delete_session(source.session_named(&id, workspace)?)?;
            println!("removed session with {removed} events; run `rook store gc` to reclaim space");
        }
    }
    Ok(())
}

fn show_sessions(sessions: &[SessionSummary], workspace: &Path, all: bool, json: bool) -> Result<()> {
    let here = workspace.display().to_string();
    let canonical = workspace.canonicalize().ok();
    let shown: Vec<SessionSummary> = sessions
        .iter()
        .filter(|s| {
            all || s.meta.workspace == here
                || canonical.as_ref().is_some_and(|here| {
                    Path::new(&s.meta.workspace).canonicalize().is_ok_and(|saved| &saved == here)
                })
        })
        .cloned()
        .collect();
    let elsewhere = sessions.len() - shown.len();
    let sessions = shown;
    if json {
        println!("{}", serde_json::to_string_pretty(&sessions)?);
        return Ok(());
    }
    let rows: Vec<Vec<String>> = rook_core::session_list::rows(&sessions)
        .iter()
        .map(|row| {
            let s = &sessions[row.index];
            vec![
                rook_store::format_session_id(s.meta.id),
                format!(
                    "{}{}{}",
                    row.prefix,
                    s.forked_at.map(|at| format!("@{at} ")).unwrap_or_default(),
                    match s.meta.title.trim().is_empty() {
                        true => "(untitled)".into(),
                        false => s.meta.title.chars().take(40).collect::<String>(),
                    }
                ),
                s.meta.event_count.to_string(),
                format!("{}/{}", s.meta.tokens_in, s.meta.tokens_out),
                fmt::ago(s.meta.updated_at),
                s.goal.clone().unwrap_or_else(|| s.meta.workspace.clone()),
            ]
        })
        .collect();
    print!("{}", fmt::table(&["id", "title", "events", "tok in/out", "updated", "goal / workspace"], &rows));
    if elsewhere > 0 {
        println!("\n({elsewhere} more in other workspaces — `rook session ls --all`)");
    }
    Ok(())
}

fn show_context(usage: &rook_core::ContextUsage, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&usage)?);
        return Ok(());
    }
    let pct = usage.live_tokens as f64 / usage.usable.max(1) as f64 * 100.0;
    if let Some(saved) = &usage.last_response {
        println!("{}", rook_core::model_route::describe(saved));
    }
    if let Some(coverage) = &usage.cost_coverage {
        println!("{}", coverage.describe());
    }
    let extensions = usage.extension_ui.describe();
    if !extensions.is_empty() {
        println!("{extensions}");
    }
    println!("window       {:>9}  (usable {}, compacts at {})", usage.window, usage.usable, usage.compact_at);
    println!(
        "in context   {:>9}  {:.0}% of usable {}",
        usage.live_tokens,
        pct,
        if usage.needs_compaction { "— over the compaction threshold" } else { "" }
    );
    println!("ever logged  {:>9}  ({} compactions so far)", usage.logged_tokens, usage.compactions);
    if usage.replay_from > 0 {
        println!("replay from  {:>9}  everything before it is the last summary", usage.replay_from);
    }
    println!();
    let max = usage.by_kind.iter().map(|(_, u)| u.tokens).max().unwrap_or(0) as u64;
    let rows: Vec<Vec<String>> = usage
        .by_kind
        .iter()
        .map(|(kind, u)| {
            vec![
                kind.clone(),
                u.events.to_string(),
                fmt::bytes(u.bytes),
                format!("~{}", u.tokens),
                fmt::bar(u.tokens as u64, max, 20),
            ]
        })
        .collect();
    print!("{}", fmt::table(&["kind", "events", "bytes", "tokens", ""], &rows));
    if let Some(saved) = &usage.last_request {
        let request = &saved.catalog;
        println!(
            "\nlast request attempt  event #{} · {} · {} {} tools · ~{} tokens used",
            saved.event_seq, request.provider_id, request.delivery, request.detail, request.used_tokens
        );
        if let Some(allocation) = &request.allocation {
            println!("{}", fmt::input_allocation(allocation));
        }
        if let Some(budget) = &request.recall_budget {
            println!("{}", fmt::recall_budget(budget));
        }
        let rows: Vec<Vec<String>> = request
            .tools
            .iter()
            .map(|tool| vec![tool.name.clone(), format!("~{}", tool.estimated_tokens)])
            .collect();
        print!("{}", fmt::table(&["offered tool", "schema tokens"], &rows));
        if request.omitted_tools > 0 {
            println!("{} more offered tools omitted from this bounded view", request.omitted_tools);
        }
        if request.mcp.discovered > 0 {
            println!(
                "\nMCP catalog  {} discovered · {} directly offered · {} deferred via mcp_tools / mcp_call",
                request.mcp.discovered, request.mcp.advertised, request.mcp.deferred
            );
            for name in &request.mcp.deferred_names {
                println!("  {name}");
            }
            if request.mcp.omitted_deferred > 0 {
                println!(
                    "{} more deferred names omitted from this bounded view",
                    request.mcp.omitted_deferred
                );
            }
        }
        let sources = &request.sources;
        if sources.discovered_skills > 0 || !sources.sources.is_empty() {
            println!(
                "\nskills       {} discovered · {} applicable · {} advertised · {} loaded events in live context",
                sources.discovered_skills,
                sources.applicable_skills,
                sources.advertised_skills,
                sources.loaded_skill_events
            );
            let rows: Vec<Vec<String>> = sources
                .sources
                .iter()
                .map(|source| {
                    vec![
                        source.kind.clone(),
                        source.name.clone(),
                        source.inclusion.clone(),
                        source.origin.clone(),
                        format!(
                            "~{}{}",
                            source.estimated_tokens,
                            if source.complete == Some(false) { " partial" } else { "" }
                        ),
                    ]
                })
                .collect();
            print!("{}", fmt::table(&["source", "name", "included as", "origin", "tokens"], &rows));
            if sources.omitted_sources > 0 {
                println!("{} more included sources omitted from this bounded view", sources.omitted_sources);
            }
        }
    } else {
        println!("\nno recorded request catalog (older session or no model request)");
    }
    Ok(())
}

fn show_changes(changes: &rook_core::changes::Changes, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&changes)?);
        return Ok(());
    }
    if changes.touched() == 0 {
        println!("this session changed nothing on disk");
        return Ok(());
    }
    for file in changes.files.iter().filter(|f| f.change != rook_core::changes::Change::Unchanged) {
        println!("{} {}  +{} -{}", file.change.sigil(), file.path, file.lines_added, file.lines_removed);
        if let Some(diff) = &file.diff {
            for line in diff.lines() {
                let colour = match line.chars().next() {
                    Some('+') => "\x1b[32m",
                    Some('-') => "\x1b[31m",
                    Some('@') => "\x1b[36m",
                    _ => "",
                };
                println!("  {colour}{line}\x1b[0m");
            }
        }
    }
    // After the diffs, because there is nothing to show for them: a command
    // declares no paths, so nothing holds what these were before.
    if !changes.written_by_commands.is_empty() {
        println!("\nwritten by commands, with nothing kept to diff or restore:");
        for path in &changes.written_by_commands {
            println!("  ? {path}");
        }
    }
    if !changes.watched {
        println!("\ncommand change detection was incomplete, so more may have been written");
    }
    println!("\n{}", changes.summary());
    Ok(())
}

fn show_transcript(entries: &[rook_core::TranscriptEntry], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(entries)?);
        return Ok(());
    }
    for e in entries {
        println!(
            "── #{:<4} {:<12} {:<20} {} → {} {}",
            e.seq,
            e.kind,
            e.label.chars().take(20).collect::<String>(),
            fmt::bytes(e.bytes),
            fmt::bytes(e.stored_bytes),
            if e.truncated { "(elided)" } else { "" }
        );
        println!("{}\n", e.body);
        if let Some(measurement) = e.tool_measurement {
            println!("{}\n", measurement.text());
        }
        if let Some(details) = &e.tool_details {
            println!("{}\n", details.text());
        }
        if let Some(note) = e.image_note {
            println!("saved image source #{note} (pixels omitted from text)");
        }
        if let Some(note) = e.change_note {
            println!("saved changes: event #{note} · open that event for a bounded historical preview\n");
        }
    }
    Ok(())
}

fn show_rewind(report: &rook_core::Rewind, keep_files: bool, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    println!("rewound to session {}", report.session);
    println!("  {} events kept, parent {} left intact", report.events_kept, report.parent);
    if !keep_files {
        println!(
            "  {} checkpoint(s) applied: {} file(s) restored, {} removed",
            report.checkpoints_applied, report.files_restored, report.files_removed
        );
        if report.files_kept > 0 {
            println!(
                "  {} file(s) captured as they were first: `rook session rewind {} {}` puts them back",
                report.files_kept, report.session, report.events_kept
            );
        }
    }
    Ok(())
}

pub(crate) fn cmd_search(
    source: &Source,
    query: &str,
    session: Option<String>,
    conversation: bool,
    limit: usize,
    json: bool,
) -> Result<()> {
    let options = rook_core::search::Search {
        limit,
        session: session.as_deref().map(session_id).transpose()?,
        conversation_only: conversation,
        ..Default::default()
    };
    let found = source.search(query, &options)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
        return Ok(());
    }
    if found.hits.is_empty() {
        println!("nothing matched in {} object(s)", found.objects_scanned);
        return Ok(());
    }
    for hit in &found.hits {
        println!("\x1b[2m{}  {:<12} {}\x1b[0m", fmt::hit_where(hit), hit.kind, fmt::ago(hit.when));
        println!("  {}", hit.snippet);
    }
    println!(
        "\n{} hit(s) across {} object(s){}",
        found.hits.len(),
        found.objects_scanned,
        if found.truncated { " — scan hit its budget, narrow with --session" } else { "" }
    );
    Ok(())
}
