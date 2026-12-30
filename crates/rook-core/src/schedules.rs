//! Calendar tasks, durable launch reservations and bounded execution history.
//! Clock input is explicit so restart, missed dates and DST are testable.
use crate::{CoreError, Result, Rook, work::managed};
use chrono::{Datelike, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rook_proto::schedule::{Action, Create, Launch, Spec, Task};
use rook_proto::work::{Conversation, Start};
use std::sync::Mutex;

const KEY: &str = "schedule/tasks-v1";
const HISTORY: usize = 16;
static WRITING: Mutex<()> = Mutex::new(());
fn bad(text: impl Into<String>) -> CoreError {
    CoreError::Other(text.into())
}

/// Return the first occurrence strictly after `after`. Ambiguous local times
/// run once (the earlier occurrence); nonexistent times are skipped.
pub fn next(timing: &str, zone: &str, after: u64) -> Result<Option<u64>> {
    let tz: Tz = zone.parse().map_err(|_| bad("use an IANA timezone, e.g. Europe/Moscow"))?;
    let utc = i64::try_from(after)
        .ok()
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .ok_or_else(|| bad("timestamp out of range"))?;
    let parts: Vec<_> = timing.split_whitespace().collect();
    if let ["once", date, time] = parts.as_slice() {
        let dt = NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M")
            .map_err(|_| bad("once requires YYYY-MM-DD HH:MM"))?;
        let at = tz
            .from_local_datetime(&dt)
            .single()
            .ok_or_else(|| bad("one-time date is ambiguous or missing in this timezone"))?
            .timestamp();
        return Ok(u64::try_from(at).ok().filter(|at| *at > after));
    }
    if let ["every", period] = parts.as_slice() {
        let split = period
            .len()
            .checked_sub(1)
            .filter(|i| period.is_char_boundary(*i))
            .ok_or_else(|| bad("invalid interval"))?;
        let (n, unit) = period.split_at(split);
        let multiplier = match unit {
            "m" => 60,
            "h" => 3600,
            "d" => 86400,
            _ => return Err(bad("interval uses m, h or d")),
        };
        let seconds = n
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(multiplier))
            .filter(|n| (60..=31_536_000).contains(n))
            .ok_or_else(|| bad("interval must be between one minute and one year"))?;
        return after.checked_add(seconds).map(Some).ok_or_else(|| bad("interval overflow"));
    }
    let (time, days): (&str, Vec<u32>) = match parts.as_slice() {
        ["daily", time] => (time, (0..7).collect()),
        ["weekdays", time] => (time, (0..5).collect()),
        ["weekly", day, time] => {
            let d = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
                .iter()
                .position(|v| v == day)
                .ok_or_else(|| bad("weekly day must be mon..sun"))?;
            (time, vec![d as u32])
        }
        _ => {
            return Err(bad(
                "use once YYYY-MM-DD HH:MM, every 30m, daily HH:MM, weekdays HH:MM or weekly fri HH:MM",
            ));
        }
    };
    let time = NaiveTime::parse_from_str(time, "%H:%M").map_err(|_| bad("time must be HH:MM"))?;
    let mut date = utc.with_timezone(&tz).date_naive();
    for _ in 0..15 {
        if days.contains(&date.weekday().num_days_from_monday())
            && let Some(at) = tz.from_local_datetime(&date.and_time(time)).earliest()
            && at.timestamp() > utc.timestamp()
        {
            return Ok(Some(at.timestamp() as u64));
        }
        date = date.succ_opt().ok_or_else(|| bad("date out of range"))?;
    }
    Err(bad("no occurrence in the next two weeks"))
}

pub fn display_time(at: u64, zone: &str) -> String {
    let parsed =
        zone.parse::<Tz>().ok().zip(i64::try_from(at).ok().and_then(|n| Utc.timestamp_opt(n, 0).single()));
    parsed
        .map(|(tz, dt)| dt.with_timezone(&tz).format("%Y-%m-%d %H:%M %Z").to_string())
        .unwrap_or_else(|| at.to_string())
}
fn load(rook: &Rook) -> Result<Vec<Task>> {
    rook.store.kv_get(KEY)?.map(|b| serde_json::from_slice(&b).map_err(Into::into)).unwrap_or(Ok(vec![]))
}
fn save(rook: &Rook, tasks: &[Task]) -> Result<()> {
    // Retire report copies atomically with history eviction or schedule deletion.
    let retained = tasks
        .iter()
        .flat_map(|t| &t.history)
        .map(|l| l.session.as_str())
        .collect::<std::collections::HashSet<_>>();
    let removed = load(rook)?
        .into_iter()
        .flat_map(|t| t.history)
        .filter(|l| !retained.contains(l.session.as_str()))
        .filter_map(|l| rook_store::parse_session_id(&l.session))
        .map(report_key)
        .collect::<Vec<_>>();
    let bytes = crate::persistence::encode(&tasks)?;
    rook.store.kv_update(&[(KEY, &bytes)], &removed.iter().map(String::as_str).collect::<Vec<_>>())?;
    rook.store.flush()?;
    Ok(())
}
fn report_path(spec: &Spec) -> Result<Option<String>> {
    match spec.local_report {
        None => Ok(None),
        Some(rook_proto::schedule::LocalReport::Errors24h) => spec
            .goal
            .strip_prefix("/errors_24h ")
            .and_then(|arg| serde_json::from_str::<String>(arg).ok())
            .filter(|path| spec.stance == "readonly" && !path.trim().is_empty() && !path.contains('\0'))
            .map(Some)
            .ok_or_else(|| bad("errors24h requires readonly and /errors_24h followed by one JSON path")),
    }
}

pub(crate) fn scheduled_log(rook: &Rook, session: u128, generation: &str) -> Result<Option<String>> {
    let id = rook_store::format_session_id(session);
    for task in load(rook)? {
        if task.history.iter().any(|entry| entry.session == id && owns(entry, generation)) {
            return report_path(&task.spec);
        }
    }
    Err(bad("scheduled session no longer belongs to this launch"))
}

fn validate(rook: &Rook, spec: &Spec, at: u64) -> Result<Option<u64>> {
    report_path(spec)?;
    if spec.goal.trim().is_empty() || spec.goal.len() > rook.config.work.max_goal_bytes {
        return Err(bad("goal is empty or too long"));
    }
    if spec.timing.len() > 80 || spec.timezone.len() > 80 {
        return Err(bad("schedule is too long"));
    }
    if !matches!(spec.stance.as_str(), "readonly" | "assist" | "autonomous") {
        return Err(bad("stance must be readonly, assist or autonomous"));
    }
    if spec.max_seconds == 0
        || spec.max_seconds > 604800
        || spec.max_tokens == 0
        || spec.max_tokens > 100_000_000
        || spec.max_iterations == 0
        || spec.max_iterations > 10000
    {
        return Err(bad(
            "scheduled runs require positive budgets: at most 7 days, 100M tokens and 10000 iterations",
        ));
    }
    if spec.workspace.len() > 4096
        || !std::path::Path::new(&spec.workspace).is_absolute()
        || !std::path::Path::new(&spec.workspace).is_dir()
    {
        return Err(bad("workspace must be an existing absolute directory"));
    }
    next(&spec.timing, &spec.timezone, at)
}
pub fn create(rook: &Rook, request: Create, at: u64) -> Result<Task> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if rook_store::parse_session_id(&request.id).is_none() {
        return Err(bad("invalid schedule id"));
    }
    let mut tasks = load(rook)?;
    if let Some(old) = tasks.iter().find(|t| t.id == request.id) {
        return if old.spec == request.spec {
            Ok(old.clone())
        } else {
            Err(bad("schedule id already has different settings"))
        };
    }
    if tasks.len() >= 64 {
        return Err(bad("64 schedules already exist; delete one first"));
    }
    let next_at =
        validate(rook, &request.spec, at)?.ok_or_else(|| bad("one-time date must be in the future"))?;
    let task = Task {
        id: request.id,
        spec: request.spec,
        enabled: true,
        next_at: Some(next_at),
        note: "Scheduled".into(),
        pending: None,
        history: vec![],
    };
    tasks.push(task.clone());
    save(rook, &tasks)?;
    Ok(task)
}
fn owns(launch: &Launch, generation: &str) -> bool {
    match &launch.generation {
        Some(expected) => expected == generation,
        // A retired legacy launch has no way to prove ownership of a newer run.
        None => !matches!(launch.status.as_str(), "Completed" | "Cancelled" | "Blocked"),
    }
}

fn lookup(rook: &Rook, launch: &Launch) -> Result<Option<managed::Saved>> {
    let Some(bytes) = rook.store.kv_get(&format!("work/managed/{}", launch.session))? else {
        return Ok(None);
    };
    let saved: managed::Saved = serde_json::from_slice(&bytes)?;
    Ok(owns(launch, &saved.run.generation).then_some(saved))
}

fn retire(rook: &Rook, launch: &Launch) -> Result<()> {
    if let Some(saved) = lookup(rook, launch)? {
        managed::forget_matching(rook, &launch.session, Some(&saved.run.generation))?;
    }
    Ok(())
}

fn refresh(rook: &Rook, task: &mut Task) -> Result<()> {
    for launch in &mut task.history {
        if let Some(saved) = lookup(rook, launch)? {
            launch.status = format!("{:?}", saved.run.status);
            launch.reason = saved.run.reason;
        }
    }
    Ok(())
}
pub fn list(rook: &Rook) -> Result<Vec<Task>> {
    let mut tasks = load(rook)?;
    for task in &mut tasks {
        refresh(rook, task)?;
    }
    Ok(tasks)
}
/// Resolve the original calendar grant even if a paused conversation's
/// preferences were edited in another window.
pub fn active_stance(rook: &Rook, session: u128) -> Result<Option<rook_tools::policy::Stance>> {
    let Some(run) = managed::for_session(rook, session)? else { return Ok(None) };
    if run.status.terminal() {
        return Ok(None);
    }
    let id = rook_store::format_session_id(session);
    for task in load(rook)? {
        if task.history.iter().any(|entry| entry.session == id && owns(entry, &run.generation)) {
            return rook_tools::policy::Stance::parse(&task.spec.stance)
                .map(Some)
                .ok_or_else(|| bad("invalid scheduled permissions"));
        }
    }
    Ok(None)
}
fn busy(rook: &Rook, task: &Task) -> Result<bool> {
    if task.pending.is_some() {
        return Ok(true);
    }
    if let Some(last) = task.history.last()
        && let Some(saved) = lookup(rook, last)?
    {
        return Ok(!saved.run.status.terminal() || saved.active.is_some());
    }
    Ok(false)
}
fn reserve(task: &mut Task, at: u64) {
    let session = rook_store::format_session_id(rook_store::new_session_id());
    task.pending = Some(session.clone());
    task.history.push(Launch {
        generation: Some(rook_store::format_session_id(rook_store::new_session_id())),
        session,
        at,
        status: "Queued".into(),
        reason: "Waiting to start".into(),
    });
    task.note = "Session queued".into();
}
/// History remains bounded, while session transcripts follow normal retention.
fn trim(rook: &Rook, task: &mut Task) -> Result<()> {
    while task.history.len() >= HISTORY {
        retire(rook, &task.history[0])?;
        task.history.remove(0);
    }
    Ok(())
}
pub fn control(rook: &Rook, id: &str, action: Action, at: u64) -> Result<Task> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut tasks = load(rook)?;
    let task = tasks.iter_mut().find(|t| t.id == id).ok_or_else(|| bad("no such schedule"))?;
    match action {
        Action::Enable => {
            task.next_at = validate(rook, &task.spec, at)?;
            if task.next_at.is_none() {
                return Err(bad("one-time date has passed; use Run now"));
            }
            task.enabled = true;
            task.note = "Enabled".into();
        }
        Action::Disable => {
            task.enabled = false;
            task.note = "Disabled; existing session continues".into();
        }
        Action::CancelRun | Action::CancelSession(_) => {
            if let Action::CancelSession(expected) = &action
                && task.history.last().is_none_or(|entry| &entry.session != expected)
            {
                return Err(bad("the latest scheduled session changed; refresh before cancelling"));
            }
            if task.pending.is_none()
                && task.history.last().is_some_and(|r| matches!(r.status.as_str(), "Completed" | "Cancelled"))
            {
                return Err(bad("latest session has already ended"));
            }
            let latest = task.history.last().ok_or_else(|| bad("no run to cancel"))?;
            if let Some(saved) = lookup(rook, latest)? {
                managed::control_identified(
                    rook,
                    &latest.session,
                    rook_proto::work::IdentifiedControl {
                        id: rook_store::format_session_id(rook_store::new_session_id()),
                        generation: saved.run.generation,
                        action: rook_proto::work::Action::Cancel,
                    },
                )?;
            } else if task.pending.is_none() {
                return Err(bad("scheduled run is no longer active"));
            } else if let Some(last) = task.history.last_mut() {
                last.status = "Cancelled".into();
                last.reason = "Cancelled before execution".into();
            }
            task.pending = None;
            task.note = "Latest session cancelled; schedule unchanged".into();
        }
        Action::RunNow => {
            if busy(rook, task)? {
                return Err(bad("previous session is unfinished; open it to continue or cancel"));
            }
            trim(rook, task)?;
            reserve(task, at);
        }
    }
    let result = task.clone();
    save(rook, &tasks)?;
    Ok(result)
}
pub fn delete(rook: &Rook, id: &str) -> Result<()> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut tasks = load(rook)?;
    let task = tasks.iter().find(|t| t.id == id).ok_or_else(|| bad("no such schedule"))?;
    if busy(rook, task)? {
        return Err(bad("disable this schedule and finish or cancel its session before deleting"));
    }
    for launch in &task.history {
        retire(rook, launch)?;
    }
    tasks.retain(|t| t.id != id);
    save(rook, &tasks)
}
// A later chat turn may replace completed_turn. Keep the original result
// under a session-suffixed key so session deletion also removes the snapshot.
fn report_key(sid: u128) -> String {
    format!("schedule/report-v1/{sid:032x}")
}

fn capture(rook: &Rook, task: &str, session: &str, reply: &str) -> Result<()> {
    let sid = rook_store::parse_session_id(session).ok_or_else(|| bad("invalid launch"))?;
    let key = report_key(sid);
    let bytes = serde_json::to_vec(&(task, reply))?;
    match rook.store.kv_update_checked(&key, None, &[(&key, &bytes)], Some(sid)) {
        Ok(_) | Err(rook_store::StoreError::MissingSession(_)) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub struct Report {
    pub task: String,
    pub session: String,
    pub title: String,
    pub at: u64,
    pub reply: String,
}

/// Only frozen history entries with a matching, retained session are visible.
/// The cursor is exclusive and independent of later chat activity.
pub fn reports(
    rook: &Rook,
    project: impl Fn(&str) -> bool,
    before: Option<u128>,
    only: Option<u128>,
) -> Result<Vec<Report>> {
    let mut rows = Vec::new();
    visit_reports(rook, project, before, only, |row| {
        rows.push(row);
        rows.len() < 9
    })?;
    Ok(rows)
}

/// Opaque membership only. A late completion of an older run must still be
/// detectable even when a newer run in a different schedule finished first.
pub fn report_markers(rook: &Rook, project: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let mut markers = Vec::new();
    visit_reports(rook, project, None, None, |row| {
        markers.push(rook_store::ObjectId::of(row.session.as_bytes()).to_hex()[..24].to_owned());
        true
    })?;
    Ok(markers)
}

fn visit_reports(
    rook: &Rook,
    project: impl Fn(&str) -> bool,
    before: Option<u128>,
    only: Option<u128>,
    mut visit: impl FnMut(Report) -> bool,
) -> Result<()> {
    let mut candidates = Vec::new();
    for task in load(rook)? {
        if !project(&task.spec.workspace) {
            continue;
        }
        for launch in task.history {
            if launch.status != "Completed" {
                continue;
            }
            let Some(sid) = rook_store::parse_session_id(&launch.session) else { continue };
            if before.is_none_or(|b| sid < b) && only.is_none_or(|id| sid == id) {
                candidates.push((sid, task.id.clone(), launch));
            }
        }
    }
    candidates.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));

    for (sid, task, launch) in candidates {
        let Some(meta) = rook.store.get_session_limited(sid, 256 * 1024)? else { continue };
        if meta.parent.is_some()
            || !project(&meta.workspace)
            || !meta.tags.contains(&format!("schedule:{task}"))
        {
            continue;
        }
        let Some(bytes) = rook.store.kv_get_limited(&report_key(sid), 128 * 1024)? else { continue };
        let (source, reply): (String, String) = serde_json::from_slice(&bytes)?;
        if task != source {
            continue;
        }
        if !visit(Report { task, session: launch.session, title: meta.title, at: launch.at, reply }) {
            break;
        }
    }
    Ok(())
}

/// On restart skip recurring occurrences missed by more than one minute. A
/// one-time job is performed once when the daemon returns. Never drain a backlog.
pub fn due(rook: &Rook, at: u64) -> Result<Vec<Task>> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut tasks = load(rook)?;
    let mut changed = false;
    // Preserve terminal receipts before freeing the bounded live-run registry.
    // Historical sessions themselves remain readable under normal retention.
    let mut retired = Vec::new();
    for task in &mut tasks {
        for launch in &mut task.history {
            if task.pending.as_deref() == Some(&launch.session) {
                continue;
            }
            if let Some(saved) = lookup(rook, launch)? {
                launch.generation = Some(saved.run.generation.clone());
                if saved.run.status.terminal() && saved.active.is_none() {
                    if saved.run.status == rook_proto::work::Status::Completed {
                        capture(rook, &task.id, &launch.session, &saved.run.reply)?;
                    }
                    launch.status = format!("{:?}", saved.run.status);
                    retired.push(saved.run.identity());
                    launch.reason = saved.run.reason;
                }
            }
        }
    }
    if !retired.is_empty() {
        save(rook, &tasks)?;
        for run in retired {
            managed::forget_matching(rook, &run.id, Some(&run.generation))?;
        }
    }
    for task in &mut tasks {
        if task.enabled && task.next_at.is_some_and(|n| n <= at) {
            let scheduled = task.next_at.unwrap_or(at);
            let once = task.spec.timing.split_whitespace().next() == Some("once");
            task.next_at = next(&task.spec.timing, &task.spec.timezone, at)?;
            if once {
                task.enabled = false;
            }
            if busy(rook, task)? {
                task.note = "Skipped: previous session is unfinished".into();
            } else if !once && at.saturating_sub(scheduled) > 60 {
                task.note = "Missed occurrences skipped after downtime".into();
            } else {
                trim(rook, task)?;
                reserve(task, at);
            }
            changed = true;
        }
    }
    if changed {
        save(rook, &tasks)?;
    }
    Ok(tasks.into_iter().filter(|t| t.pending.is_some()).collect())
}
/// Start from a durable reservation. Holding this short lock fences delete and
/// manual launch; no model or network work occurs under it.
pub fn launch(rook: &Rook, id: &str) -> Result<()> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut tasks = load(rook)?;
    let task = tasks.iter_mut().find(|t| t.id == id).ok_or_else(|| bad("no such schedule"))?;
    let Some(session) = task.pending.clone() else {
        return Ok(());
    };
    let attempt = (|| -> Result<()> {
        let sid = rook_store::parse_session_id(&session).ok_or_else(|| bad("invalid reserved session"))?;
        let reservation = task
            .history
            .last_mut()
            .filter(|l| l.session == session)
            .ok_or_else(|| bad("missing schedule reservation"))?;
        if let Some(run) = managed::for_session(rook, sid)? {
            if !owns(reservation, &run.generation) {
                return Err(bad("reserved session has a different goal"));
            }
            reservation.generation = Some(run.generation);
            return Ok(());
        }
        // Reserved id survives a crash between these two durable writes.
        if rook.store.get_session(sid)?.is_none() {
            let mut meta = rook_store::SessionMeta::new(
                sid,
                format!("Scheduled: {}", task.spec.goal.chars().take(100).collect::<String>()),
                task.spec.workspace.clone(),
                at_i64(managed::now()),
            );
            meta.model = rook.config.agent.model.clone();
            meta.tags.push(format!("schedule:{}", task.id));
            rook.store.create_session(&meta)?;
            rook.store.flush()?;
        }
        let run = managed::start_scheduled(
            rook,
            Start {
                goal: task.spec.goal.clone(),
                workspace: Some(task.spec.workspace.clone()),
                conversation: Some(Conversation {
                    session: session.clone(),
                    model: None,
                    effort: "medium".into(),
                    stance: task.spec.stance.clone(),
                    options: Default::default(),
                }),
                autonomous: task.spec.stance == "autonomous",
                max_seconds: Some(task.spec.max_seconds),
                max_tokens: Some(task.spec.max_tokens),
                max_iterations: Some(task.spec.max_iterations),
            },
            reservation.generation.as_deref(),
        )?;
        reservation.generation = Some(run.generation);
        Ok(())
    })();
    match attempt {
        Ok(()) => {
            task.pending = None;
            task.note = "Session started".into();
        }
        Err(error) => {
            task.pending = None;
            task.enabled = false;
            task.note = format!("Needs attention: {error}").chars().take(2048).collect();
            if let Some(last) = task.history.last_mut() {
                last.status = "Blocked".into();
                last.reason = task.note.clone();
            }
        }
    }
    save(rook, &tasks)
}
fn at_i64(at: u64) -> i64 {
    i64::try_from(at).unwrap_or(i64::MAX)
}

/// Configuration or workspace failures need intervention, not an endless retry.
pub fn fail_pending(rook: &Rook, id: &str, reason: &str) -> Result<()> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut tasks = load(rook)?;
    if let Some(task) = tasks.iter_mut().find(|t| t.id == id && t.pending.is_some()) {
        task.pending = None;
        task.enabled = false;
        task.note = format!("Needs attention: {reason}").chars().take(2048).collect();
        if let Some(last) = task.history.last_mut() {
            last.status = "Blocked".into();
            last.reason = task.note.clone();
        }
        save(rook, &tasks)?;
    }
    Ok(())
}
