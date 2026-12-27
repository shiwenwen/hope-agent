use super::{schedule, stale, words::*, Scope, Store};
use crate::channel::worker::menu::{label, Menu};
use ha_core::cron::{parse_flexible_timestamp, CronJob, CronJobStatus, CronPayload};

pub(super) fn name(job: &CronJob) -> String {
    label(&ha_core::logging::redact_sensitive(&job.name), 45)
}

pub(super) fn status(job: &CronJob) -> &'static str {
    match job.status {
        CronJobStatus::Active => active(),
        CronJobStatus::Paused => paused(),
        CronJobStatus::Disabled => disabled(),
        CronJobStatus::Completed => done(),
        CronJobStatus::Missed => missed(),
    }
}

fn top(job: &CronJob) -> String {
    let mut body = format!(
        "{} · {}\n{}",
        name(job),
        status(job),
        schedule::display(&job.schedule)
    );
    if job.running_at.is_some() {
        body.push_str(&format!("\n▶ {}", running()));
    }
    if job.status == CronJobStatus::Active {
        if let Some(next) = job
            .next_run_at
            .as_deref()
            .and_then(parse_flexible_timestamp)
        {
            body.push_str(&format!(
                "\n{} · {}",
                next_run(),
                schedule::when(&job.schedule, next)
            ));
        }
    }
    body
}

pub(super) const PAGE_SIZE: usize = 5;

pub(super) fn list(scope: &Scope, jobs: &[CronJob], page: usize, buttons: bool) -> Menu {
    if jobs.is_empty() {
        return Menu::new(no_tasks(), false);
    }
    let pages = jobs.len().div_ceil(PAGE_SIZE);
    if !(1..=pages).contains(&page) {
        return stale();
    }
    let mut menu = Menu::new(format!("{} · {page}/{pages}", tasks()), buttons);
    for job in jobs.iter().skip((page - 1) * PAGE_SIZE).take(PAGE_SIZE) {
        let icon = if job.running_at.is_some() {
            "▶"
        } else {
            match job.status {
                CronJobStatus::Active => "🕒",
                CronJobStatus::Paused => "⏸",
                CronJobStatus::Disabled => "⛔",
                CronJobStatus::Completed => "✓",
                CronJobStatus::Missed => "⚠",
            }
        };
        let title = label(&format!("{icon} {} · {}", name(job), status(job)), 72);
        menu.row([(title, format!("tasks {}", scope.key(job)))]);
    }
    menu.page_links("tasks page", page, pages);
    menu
}

pub(super) fn detail(scope: &Scope, job: &CronJob, buttons: bool) -> Menu {
    let key = scope.key(job);
    let mut menu = Menu::new(top(job), buttons);
    if matches!(job.status, CronJobStatus::Active | CronJobStatus::Paused) {
        let mut row = Vec::new();
        if job.running_at.is_none() {
            row.push((retime().into(), format!("tasks time {key}")));
        }
        if job.status == CronJobStatus::Active {
            row.push((pause().into(), format!("tasks pause {key}")));
        } else {
            row.push((resume().into(), format!("tasks resume {key}")));
        }
        menu.row(row);
    }
    menu.row([
        (
            super::words::history().into(),
            format!("tasks history {key}"),
        ),
        (format!("‹ {}", tasks()), format!("tasks list {key}")),
    ]);
    menu
}

pub(super) fn time_menu(scope: &Scope, job: &CronJob, buttons: bool, error: bool) -> Menu {
    if job.running_at.is_some()
        || !matches!(job.status, CronJobStatus::Active | CronJobStatus::Paused)
    {
        return stale();
    }
    let key = scope.key(job);
    let (options, placeholder) = schedule::options(&job.schedule);
    let mut menu = Menu::new(top(job), buttons);
    if error {
        menu.content.push_str(&format!("\n{}", invalid()));
    }
    if options.is_empty() {
        menu.content.push_str(&format!("\n{}", desktop()));
    } else {
        menu.content
            .push_str(&format!("\n{} · /tasks time {key} {placeholder}", retime()));
        let now = chrono::Utc::now();
        menu.row(
            options
                .iter()
                .filter(|v| schedule::change(&job.schedule, v, now).is_some())
                .map(|&v| (v.into(), format!("tasks time {key} {v}"))),
        );
    }
    menu.row([(format!("‹ {}", back()), format!("tasks {key}"))]);
    menu
}

pub(super) fn history(
    store: &Store,
    scope: &Scope,
    job: &CronJob,
    page: usize,
    buttons: bool,
) -> anyhow::Result<Menu> {
    const SIZE: usize = 3;
    let Some(offset) = page
        .checked_sub(1)
        .and_then(|n| n.checked_mul(SIZE))
        .filter(|n| i64::try_from(*n).is_ok())
    else {
        return Ok(stale());
    };
    let logs = store.cron.get_run_logs(&job.id, SIZE + 1, offset)?;
    let key = scope.key(job);
    let mut menu = Menu::new(
        format!("{} · {} · {page}", name(job), super::words::history()),
        buttons,
    );
    if logs.is_empty() {
        if page > 1 {
            return Ok(stale());
        }
        menu.content.push_str(&format!("\n{}", none_yet()));
    }
    for run in logs.iter().take(SIZE) {
        let date = parse_flexible_timestamp(&run.started_at)
            .map(|date| schedule::when(&job.schedule, date))
            .unwrap_or_else(|| "—".into());
        let (icon, state) = match run.status.as_str() {
            "success" => ("✓", done()),
            "running" | "queued" | "preparing" => ("⏳", running()),
            "cancelled" | "canceled" => ("⊘", cancelled()),
            "skipped" => ("–", skipped()),
            "missed" => ("⚠", missed()),
            _ => ("⚠", failed()),
        };
        menu.content
            .push_str(&format!("\n\n{icon} {state} · {date}"));
        if run.status != "success" {
            continue;
        }
        // A new recipient cannot infer past results from the current target list
        // or an aggregate "delivered" flag. Never expose error text, raw prompts
        // or previews from an incognito/deleted session.
        let authorized = match &job.payload {
            CronPayload::SessionTurn { session_id, .. } => {
                *session_id == scope.session && run.session_id == scope.session
            }
            CronPayload::AgentTurn { .. } => scope
                .target(job)
                .is_some_and(|t| store.cron.delivered_to(run.id, t).unwrap_or(false)),
            _ => false,
        } && store
            .sessions
            .get_session(&run.session_id)?
            .is_some_and(|s| !s.incognito);
        let preview = run
            .result_preview
            .as_deref()
            .filter(|s| authorized && !s.trim().is_empty())
            .map(|s| label(&ha_core::logging::redact_sensitive(s), 240));
        menu.content.push_str(&format!(
            "\n{}",
            preview.as_deref().unwrap_or_else(|| unverified())
        ));
    }
    let mut links = Vec::new();
    if page > 1 {
        links.push((
            format!("‹ {}", page - 1),
            format!("tasks history {key} {}", page - 1),
        ));
    }
    if logs.len() > SIZE {
        links.push((
            format!("{} ›", page + 1),
            format!("tasks history {key} {}", page + 1),
        ));
    }
    menu.row(links);
    menu.row([(format!("‹ {}", back()), format!("tasks {key}"))]);
    // Do not send a view built across a concurrent retarget or owner edit.
    if !store
        .cron
        .get_job(&job.id)?
        .is_some_and(|fresh| fresh.revision == job.revision && scope.visible(&fresh))
    {
        return Ok(stale());
    }
    Ok(menu)
}
