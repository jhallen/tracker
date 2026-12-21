//! Periodic maintenance: turning due schedule items into issues.
//!
//! Each `maintenance_schedules` row has a `next_due` date and a period in
//! months. On or after that date the item generates one issue (title =
//! name, description = description) and `next_due` moves forward by the
//! period. If the server was down for several periods, only one issue is
//! generated and `next_due` skips ahead to the first date after today,
//! instead of flooding the list with duplicates.
//!
//! `run_due` is called by a background task every few minutes (`spawn`),
//! right after anyone edits the schedule, and by the `run-schedule`
//! command. "Today" is the server's local date (set `TZ` to change it).
//! See THEORY_OF_OPERATION.md §19.

use std::time::Duration;

use chrono::{Datelike, Months, NaiveDate, Utc};
use diesel::prelude::*;

use crate::{
    AppState, db,
    error::AppError,
    models::{Issue, NewComment, NewIssue, ScheduleItem},
    notify::{self, Change, IssueUpdate},
    schema::{comments, issues, maintenance_schedules},
};

pub const MAX_PERIOD_MONTHS: i32 = 120;
/// How often the background task looks for due items.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);

/// The server's idea of today's date (local time zone, `TZ`).
pub fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// `date` moved forward by `months`, on day `day` of that month, or the
/// month's last day when it is shorter (31 Jan + 1 month = 28/29 Feb).
pub fn add_months(date: NaiveDate, months: u32, day: u32) -> NaiveDate {
    let first = date.with_day(1).expect("day 1 exists") + Months::new(months);
    let mut d = day.clamp(1, 31);
    loop {
        if let Some(x) = first.with_day(d) {
            return x;
        }
        d -= 1;
    }
}

/// The first due date after `today`, stepping from `next_due` by the period.
pub fn following_due(next_due: NaiveDate, period_months: i32, due_day: i32, today: NaiveDate) -> NaiveDate {
    let period = period_months.clamp(1, MAX_PERIOD_MONTHS) as u32;
    let mut d = add_months(next_due, period, due_day as u32);
    while d <= today {
        d = add_months(d, period, due_day as u32);
    }
    d
}

/// "every month", "every 3 months", "every year", "every 18 months".
pub fn describe_period(months: i32) -> String {
    match months {
        1 => "every month".into(),
        12 => "every year".into(),
        m if m % 12 == 0 => format!("every {} years", m / 12),
        m => format!("every {m} months"),
    }
}

/// An issue made by `run_due`.
#[derive(Debug, Clone)]
pub struct Generated {
    pub issue_id: i32,
    pub schedule_id: i32,
    pub submitter_id: i32,
    pub title: String,
}

/// Generate an issue for every item due on or before `today`, and move
/// their dates forward. Returns the new issues.
pub async fn run_due(state: &AppState, today: NaiveDate) -> Result<Vec<Generated>, AppError> {
    let made = db::run(&state.pool, move |conn| generate_due(conn, today)).await?;
    for g in &made {
        tracing::info!("schedule item {} generated issue #{} ({})", g.schedule_id, g.issue_id, g.title);
        // There is no assignee yet, so today this reaches nobody; it keeps
        // generated issues on the same path as hand-made ones.
        notify::issue_updated(
            state,
            IssueUpdate { issue_id: g.issue_id, actor_id: g.submitter_id, also_notify: vec![], change: Change::Created },
        )
        .await;
    }
    Ok(made)
}

fn generate_due(conn: &mut SqliteConnection, today: NaiveDate) -> Result<Vec<Generated>, AppError> {
    let due: Vec<ScheduleItem> = maintenance_schedules::table
        .filter(maintenance_schedules::next_due.le(today))
        .order((maintenance_schedules::next_due.asc(), maintenance_schedules::id.asc()))
        .select(ScheduleItem::as_select())
        .load(conn)?;
    let mut made = Vec::new();
    for item in due {
        let generated = conn.transaction::<_, AppError, _>(|conn| {
            let next = following_due(item.next_due, item.period_months, item.due_day, today);
            let now = Utc::now().naive_utc();
            // Only advance the date we read: if another run (or an edit)
            // got there first, this updates nothing and we skip the item.
            let claimed = diesel::update(
                maintenance_schedules::table
                    .find(item.id)
                    .filter(maintenance_schedules::next_due.eq(item.next_due)),
            )
            .set((
                maintenance_schedules::next_due.eq(next),
                maintenance_schedules::last_generated_at.eq(Some(now)),
            ))
            .execute(conn)?;
            if claimed == 0 {
                return Ok(None);
            }
            let issue: Issue = diesel::insert_into(issues::table)
                .values(NewIssue {
                    title: item.name.clone(),
                    description_html: item.description_html.clone(),
                    location: None,
                    equipment_code: None,
                    equipment_code_format: None,
                    priority: "normal".into(),
                    state: "unassigned".into(),
                    submitter_id: item.created_by,
                    assignee_id: None,
                    created_at: now,
                    updated_at: now,
                    schedule_id: Some(item.id),
                })
                .returning(Issue::as_returning())
                .get_result(conn)?;
            let mut note = format!(
                "created this request from the maintenance schedule ({}). It was due {}. Next one: {}.",
                describe_period(item.period_months),
                item.next_due.format("%Y-%m-%d"),
                next.format("%Y-%m-%d"),
            );
            if add_months(item.next_due, item.period_months as u32, item.due_day as u32) < next {
                note.push_str(" Earlier missed dates were skipped.");
            }
            diesel::insert_into(comments::table)
                .values(NewComment {
                    issue_id: issue.id,
                    author_id: item.created_by,
                    kind: "event".into(),
                    body_html: crate::error::html_escape(&note),
                    created_at: now,
                })
                .execute(conn)?;
            Ok(Some(Generated {
                issue_id: issue.id,
                schedule_id: item.id,
                submitter_id: item.created_by,
                title: item.name.clone(),
            }))
        })?;
        made.extend(generated);
    }
    Ok(made)
}

/// Background task: check for due items now and every few minutes.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = run_due(&state, today()).await {
                tracing::error!("maintenance schedule run failed: {e}");
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn month_arithmetic_keeps_the_chosen_day() {
        assert_eq!(add_months(d("2027-01-31"), 1, 31), d("2027-02-28"));
        assert_eq!(add_months(d("2027-02-28"), 1, 31), d("2027-03-31"));
        assert_eq!(add_months(d("2028-01-31"), 1, 31), d("2028-02-29"));
        assert_eq!(add_months(d("2026-11-15"), 3, 15), d("2027-02-15"));
        assert_eq!(add_months(d("2026-12-01"), 12, 1), d("2027-12-01"));
    }

    #[test]
    fn following_due_skips_missed_periods() {
        // On time: one period on.
        assert_eq!(following_due(d("2026-12-21"), 1, 21, d("2026-12-21")), d("2027-01-21"));
        // Three months late with a monthly item: lands after today.
        assert_eq!(following_due(d("2026-09-10"), 1, 10, d("2026-12-21")), d("2027-01-10"));
        assert_eq!(following_due(d("2026-06-01"), 6, 1, d("2026-12-21")), d("2027-06-01"));
    }

    #[test]
    fn periods_read_naturally() {
        assert_eq!(describe_period(1), "every month");
        assert_eq!(describe_period(6), "every 6 months");
        assert_eq!(describe_period(12), "every year");
        assert_eq!(describe_period(24), "every 2 years");
    }
}
