//! The periodic maintenance schedule: a table anyone can edit. Generation
//! itself lives in `crate::schedule`.

use std::collections::HashMap;

use axum::{
    Form,
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect, Response},
};
use chrono::{Datelike, NaiveDate, Utc};
use diesel::prelude::*;
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    db,
    error::AppError,
    models::{NewScheduleItem, ScheduleItem, User},
    sanitize::{clean_rich_text, is_blank_html},
    schedule::{self, MAX_PERIOD_MONTHS, describe_period},
    schema::{issues, maintenance_schedules, users},
    views::*,
};

/// The add / edit form as submitted (and as re-shown after an error).
#[derive(Deserialize, Default, Clone)]
pub struct ItemForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    next_due: String,
    #[serde(default)]
    period_months: String,
}

struct Valid {
    name: String,
    description_html: String,
    next_due: NaiveDate,
    period_months: i32,
}

fn validate(f: &ItemForm) -> Result<Valid, String> {
    let name = f.name.trim().to_string();
    if name.is_empty() {
        return Err("Please give the item a name. It becomes the title of each request.".into());
    }
    if name.chars().count() > 200 {
        return Err("The name is too long (200 characters max).".into());
    }
    let next_due = NaiveDate::parse_from_str(f.next_due.trim(), "%Y-%m-%d")
        .map_err(|_| "Please choose the date of the next request.".to_string())?;
    let period_months = f
        .period_months
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|m| (1..=MAX_PERIOD_MONTHS).contains(m))
        .ok_or_else(|| format!("The period must be a whole number of months from 1 to {MAX_PERIOD_MONTHS}."))?;
    let html = clean_rich_text(&f.description);
    let description_html = if is_blank_html(&html) { String::new() } else { html };
    Ok(Valid { name, description_html, next_due, period_months })
}

fn form_view(action: String, submit: &'static str, f: &ItemForm, error: Option<String>) -> ScheduleFormView {
    ScheduleFormView {
        action,
        submit,
        error,
        name: f.name.clone(),
        description: f.description.clone(),
        next_due: f.next_due.clone(),
        period_months: f.period_months.clone(),
    }
}

fn blank_form() -> ItemForm {
    ItemForm { period_months: "12".into(), ..Default::default() }
}

/// Load the table rows.
fn rows(conn: &mut SqliteConnection) -> QueryResult<Vec<ScheduleRow>> {
    let items: Vec<ScheduleItem> = maintenance_schedules::table
        .order((maintenance_schedules::next_due.asc(), maintenance_schedules::name.asc()))
        .select(ScheduleItem::as_select())
        .load(conn)?;
    let ids: Vec<i32> = items.iter().map(|i| i.id).collect();
    // The most recent generated issue per item.
    let generated: Vec<(Option<i32>, i32, String)> = issues::table
        .filter(issues::schedule_id.eq_any(&ids))
        .order(issues::id.asc())
        .select((issues::schedule_id, issues::id, issues::state))
        .load(conn)?;
    let mut last: HashMap<i32, (i32, String)> = HashMap::new();
    for (sid, iid, state) in generated {
        if let Some(sid) = sid {
            last.insert(sid, (iid, state));
        }
    }
    let editors: Vec<i32> = items.iter().map(|i| i.updated_by).collect();
    let names: HashMap<i32, String> = users::table
        .filter(users::id.eq_any(&editors))
        .select((users::id, users::display_name))
        .load::<(i32, String)>(conn)?
        .into_iter()
        .collect();
    Ok(items
        .into_iter()
        .map(|i| {
            let (last_issue_id, last_issue_state) = match last.remove(&i.id) {
                Some((id, st)) => (Some(id), st),
                None => (None, String::new()),
            };
            ScheduleRow {
                id: i.id,
                next_due_iso: i.next_due.format("%Y-%m-%d").to_string(),
                next_due_text: i.next_due.format("%a %-d %b %Y").to_string(),
                period_text: describe_period(i.period_months),
                period_months: i.period_months,
                last_issue_id,
                last_issue_state,
                last_generated: i.last_generated_at.map(Ts::new),
                updated_by: names.get(&i.updated_by).cloned().unwrap_or_default(),
                updated: Ts::new(i.updated_at),
                name: i.name,
                description_html: i.description_html,
            }
        })
        .collect())
}

async fn list_page(
    state: &AppState,
    user: &User,
    add_form: ScheduleFormView,
    notice: Option<String>,
) -> Result<Response, AppError> {
    let rows = db::run(&state.pool, |conn| Ok(rows(conn)?)).await?;
    render(&SchedulePage {
        nav: Nav::of(user),
        rows,
        form: add_form,
        notice,
        today: schedule::today().format("%Y-%m-%d").to_string(),
    })
}

#[derive(Deserialize)]
pub struct ListQuery {
    notice: Option<String>,
    /// A request created right after the edit (it was already due).
    issue: Option<i32>,
}

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let mut notice = q.notice.as_deref().map(|n| match n {
        "added" => "Item added to the schedule.",
        "saved" => "Changes saved.",
        "deleted" => "Item removed from the schedule. Requests it already created are kept.",
        _ => "",
    })
    .filter(|n| !n.is_empty())
    .map(str::to_string);
    if let Some(id) = q.issue {
        let extra = format!(
            " Its date had arrived, so request #{id} was created and the next date moved forward."
        );
        notice = Some(notice.unwrap_or_default() + &extra);
    }
    list_page(&state, &user, form_view("/schedule".into(), "Add to schedule", &blank_form(), None), notice).await
}

/// After an edit, generate anything that is now due and say so.
async fn redirect_after_edit(state: &AppState, notice: &str, item_id: Option<i32>) -> Result<Response, AppError> {
    let made = schedule::run_due(state, schedule::today()).await?;
    let mut url = format!("/schedule?notice={notice}");
    if let Some(g) = made.iter().find(|g| Some(g.schedule_id) == item_id) {
        url.push_str(&format!("&issue={}", g.issue_id));
    }
    if let Some(id) = item_id {
        url.push_str(&format!("#s{id}"));
    }
    Ok(Redirect::to(&url).into_response())
}

pub async fn add(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Form(form): Form<ItemForm>,
) -> Result<Response, AppError> {
    let v = match validate(&form) {
        Ok(v) => v,
        Err(msg) => {
            return list_page(&state, &user, form_view("/schedule".into(), "Add to schedule", &form, Some(msg)), None)
                .await;
        }
    };
    let uid = user.id;
    let id = db::run(&state.pool, move |conn| {
        let now = Utc::now().naive_utc();
        Ok(diesel::insert_into(maintenance_schedules::table)
            .values(NewScheduleItem {
                name: v.name,
                description_html: v.description_html,
                due_day: v.next_due.day() as i32,
                next_due: v.next_due,
                period_months: v.period_months,
                created_by: uid,
                updated_by: uid,
                created_at: now,
                updated_at: now,
            })
            .returning(maintenance_schedules::id)
            .get_result::<i32>(conn)?)
    })
    .await?;
    redirect_after_edit(&state, "added", Some(id)).await
}

pub async fn edit_form(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<i32>,
) -> Result<Response, AppError> {
    let item: ScheduleItem = db::run(&state.pool, move |conn| {
        Ok(maintenance_schedules::table.find(id).select(ScheduleItem::as_select()).first(conn)?)
    })
    .await?;
    let f = ItemForm {
        name: item.name.clone(),
        description: item.description_html.clone(),
        next_due: item.next_due.format("%Y-%m-%d").to_string(),
        period_months: item.period_months.to_string(),
    };
    render(&ScheduleEditPage {
        nav: Nav::of(&user),
        id,
        form: form_view(format!("/schedule/{id}"), "Save changes", &f, None),
        today: schedule::today().format("%Y-%m-%d").to_string(),
    })
}

pub async fn save(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<i32>,
    Form(form): Form<ItemForm>,
) -> Result<Response, AppError> {
    let v = match validate(&form) {
        Ok(v) => v,
        Err(msg) => {
            return render(&ScheduleEditPage {
                nav: Nav::of(&user),
                id,
                form: form_view(format!("/schedule/{id}"), "Save changes", &form, Some(msg)),
                today: schedule::today().format("%Y-%m-%d").to_string(),
            });
        }
    };
    let uid = user.id;
    db::run(&state.pool, move |conn| {
        let n = diesel::update(maintenance_schedules::table.find(id))
            .set((
                maintenance_schedules::name.eq(v.name),
                maintenance_schedules::description_html.eq(v.description_html),
                maintenance_schedules::due_day.eq(v.next_due.day() as i32),
                maintenance_schedules::next_due.eq(v.next_due),
                maintenance_schedules::period_months.eq(v.period_months),
                maintenance_schedules::updated_by.eq(uid),
                maintenance_schedules::updated_at.eq(Utc::now().naive_utc()),
            ))
            .execute(conn)?;
        if n == 0 {
            return Err(AppError::NotFound);
        }
        Ok(())
    })
    .await?;
    redirect_after_edit(&state, "saved", Some(id)).await
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(_user): CurrentUser,
    Path(id): Path<i32>,
) -> Result<Response, AppError> {
    db::run(&state.pool, move |conn| {
        // Generated issues keep existing; their schedule_id becomes NULL.
        diesel::delete(maintenance_schedules::table.find(id)).execute(conn)?;
        Ok(())
    })
    .await?;
    Ok(Redirect::to("/schedule?notice=deleted").into_response())
}
