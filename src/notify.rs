//! Email notifications about issue updates.
//!
//! Each time an issue changes (new message, state/assignee/priority change,
//! someone takes it, or it is created with an assignee), everyone involved
//! gets an email with a summary, the text of any new message, and a link
//! to the issue:
//!
//! * the submitter,
//! * the assignee (and the previous assignee when it was just changed),
//! * the interested parties (`issue_watchers`),
//!
//! minus the person who made the change, anyone who switched update
//! emails off on their profile (`users.notify_by_email`), and anyone whose
//! address is not verified. Sending never blocks or fails the request
//! that caused it: with real SMTP it runs in a background task and errors
//! are only logged. See THEORY_OF_OPERATION.md §18.

use std::collections::HashMap;

use askama::Template;
use diesel::prelude::*;

use crate::{
    AppState, db,
    error::AppError,
    mailer::OutgoingEmail,
    models::Issue,
    sanitize::html_to_text,
    schema::{issue_watchers, issues, users},
};

/// What happened to the issue.
pub enum Change {
    /// A new issue. Notifies an assignee chosen at creation time, or,
    /// when it has none, everyone who asked for unassigned-request emails.
    /// `scheduled` = made by the maintenance schedule rather than typed in
    /// by `actor_id`.
    Created { scheduled: bool },
    /// A message in the conversation.
    Comment {
        id: i32,
        kind: String,
        body_html: String,
        photos: usize,
    },
    /// Status changes, as the event texts written to the conversation,
    /// e.g. "changed state from open to closed."
    Events(Vec<String>),
}

pub struct IssueUpdate {
    pub issue_id: i32,
    pub actor_id: i32,
    /// People to tell even though they are no longer involved, such as an
    /// assignee who was just removed.
    pub also_notify: Vec<i32>,
    pub change: Change,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Reason {
    Submitter,
    Assignee,
    FormerAssignee,
    Watcher,
    /// Asked to hear about every request that needs an assignee
    /// (`users.notify_unassigned`).
    Unassigned,
}

impl Reason {
    fn text(self) -> &'static str {
        match self {
            Reason::Submitter => "you submitted this request",
            Reason::Assignee => "this request is assigned to you",
            Reason::FormerAssignee => "you were the assignee of this request",
            Reason::Watcher => "you are an interested party on this request",
            Reason::Unassigned => "you asked to be emailed about requests that have no assignee",
        }
    }
}

#[derive(Template)]
#[template(path = "email/issue_update.txt")]
struct UpdateText<'a> {
    v: &'a EmailView,
}

#[derive(Template)]
#[template(path = "email/issue_update.html")]
struct UpdateHtml<'a> {
    v: &'a EmailView,
}

/// Everything the two email templates show.
struct EmailView {
    name: String,
    issue_id: i32,
    title: String,
    /// One line per change, starting with who did it.
    summary: Vec<String>,
    /// Sanitised HTML of the new message (or the description of a new
    /// request); empty when there is none.
    message_html: String,
    message_text: String,
    photos: usize,
    state: String,
    assignee: String,
    priority: String,
    location: Option<String>,
    link: String,
    reason: &'static str,
    profile_link: String,
}

/// Send the update emails. Never fails: problems are logged.
pub async fn issue_updated(state: &AppState, update: IssueUpdate) {
    async fn run(state: AppState, update: IssueUpdate) {
        let issue_id = update.issue_id;
        let emails = match prepare(&state, update).await {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("update emails for issue #{issue_id} not sent: {e}");
                return;
            }
        };
        for email in emails {
            let to = email.to.clone();
            match state.mailer.send(email).await {
                Ok(()) => tracing::info!("update email for issue #{issue_id} sent to {to}"),
                Err(e) => tracing::warn!("update email for issue #{issue_id} to {to} failed: {e}"),
            }
        }
    }
    if state.mailer.delivers() {
        // A slow mail server must never delay the page.
        tokio::spawn(run(state.clone(), update));
    } else {
        run(state.clone(), update).await;
    }
}

async fn prepare(state: &AppState, update: IssueUpdate) -> Result<Vec<OutgoingEmail>, AppError> {
    let base = state.config.base_url.clone();
    db::run(&state.pool, move |conn| {
        let issue: Issue = issues::table.find(update.issue_id).select(Issue::as_select()).first(conn)?;

        let mut who: HashMap<i32, Reason> = HashMap::new();
        let mut add = |id: i32, r: Reason| {
            let e = who.entry(id).or_insert(r);
            *e = (*e).min(r);
        };
        let created = matches!(update.change, Change::Created { .. });
        let scheduled = matches!(update.change, Change::Created { scheduled: true });
        if !created {
            add(issue.submitter_id, Reason::Submitter);
        }
        // The request needs someone: it is new with no assignee, or its
        // assignee was just removed while it is still open.
        let lost_assignee = matches!(update.change, Change::Events(_))
            && !update.also_notify.is_empty()
            && issue.assignee_id.is_none()
            && issue.state != "closed";
        let needs_assignee = (created && issue.assignee_id.is_none()) || lost_assignee;
        let mut alert_ids: Vec<i32> = if needs_assignee {
            users::table.filter(users::notify_unassigned.eq(true)).select(users::id).load(conn)?
        } else {
            Vec::new()
        };
        if let Some(a) = issue.assignee_id {
            add(a, Reason::Assignee);
        }
        for id in &update.also_notify {
            add(*id, Reason::FormerAssignee);
        }
        let watchers: Vec<i32> = issue_watchers::table
            .filter(issue_watchers::issue_id.eq(issue.id))
            .select(issue_watchers::user_id)
            .load(conn)?;
        for id in watchers {
            add(id, Reason::Watcher);
        }
        // Nobody is told about their own change. A scheduled request was
        // made by the server, so its nominal submitter is told as well.
        if !scheduled {
            who.remove(&update.actor_id);
            alert_ids.retain(|id| *id != update.actor_id);
        }
        if who.is_empty() && alert_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut ids: Vec<i32> = who.keys().copied().collect();
        ids.extend(&alert_ids);
        ids.push(update.actor_id);
        ids.extend(issue.assignee_id);
        type Row = (i32, String, String, bool, bool, Option<chrono::NaiveDateTime>);
        let people: HashMap<i32, Row> = users::table
            .filter(users::id.eq_any(&ids))
            .select((
                users::id,
                users::email,
                users::display_name,
                users::notify_by_email,
                users::notify_unassigned,
                users::email_verified_at,
            ))
            .load::<Row>(conn)?
            .into_iter()
            .map(|r| (r.0, r))
            .collect();
        let name_of = |id: i32| people.get(&id).map(|r| r.2.clone()).unwrap_or_else(|| "Someone".into());
        let actor = name_of(update.actor_id);

        let (mut summary, message_html, photos, headline, link) = match &update.change {
            Change::Created { scheduled } => {
                let (line, headline) = if *scheduled {
                    (
                        "The maintenance schedule created this request.".to_string(),
                        "new scheduled maintenance request".to_string(),
                    )
                } else {
                    (format!("{actor} submitted this request."), format!("new request from {actor}"))
                };
                let unassigned = if issue.assignee_id.is_none() { " It has no assignee yet." } else { "" };
                (
                    vec![format!("{line}{unassigned}")],
                    issue.description_html.clone(),
                    0,
                    headline,
                    format!("{base}/issues/{}", issue.id),
                )
            }
            Change::Comment { id, kind, body_html, photos } => {
                let verb = match kind.as_str() {
                    "question" => "asked a question",
                    "response" => "replied",
                    _ if body_html.is_empty() => "added photos",
                    _ => "added a note",
                };
                (
                    vec![format!("{actor} {verb}:")],
                    body_html.clone(),
                    *photos,
                    format!("{actor} {verb}"),
                    format!("{base}/issues/{}?comment={id}#c{id}", issue.id),
                )
            }
            Change::Events(events) => {
                let summary: Vec<String> = events.iter().map(|e| format!("{actor} {e}")).collect();
                let headline = if summary.len() == 1 {
                    summary[0].trim_end_matches('.').to_string()
                } else {
                    format!("{actor} updated the request")
                };
                (summary, String::new(), 0, headline, format!("{base}/issues/{}", issue.id))
            }
        };
        if lost_assignee {
            summary.push("The request has no assignee now.".into());
        }
        let assignee = issue.assignee_id.map(&name_of).unwrap_or_else(|| "nobody yet".into());

        // Each person gets at most one email. Being involved (submitter,
        // assignee, watcher) is governed by notify_by_email; the
        // needs-an-assignee alert by notify_unassigned. Use whichever of
        // the two applies and is switched on.
        let mut ids: Vec<i32> = who.keys().copied().chain(alert_ids.iter().copied()).collect();
        ids.sort();
        ids.dedup();
        let mut recipients: Vec<(i32, Reason)> = Vec::new();
        for id in ids {
            let Some((_, _, _, wants_updates, wants_unassigned, verified)) = people.get(&id) else { continue };
            if verified.is_none() {
                continue;
            }
            let reason = match who.get(&id) {
                Some(r) if *wants_updates => Some(*r),
                _ if *wants_unassigned && alert_ids.contains(&id) => Some(Reason::Unassigned),
                _ => None,
            };
            recipients.extend(reason.map(|r| (id, r)));
        }
        recipients.sort_by_key(|(id, r)| (*r, *id));
        let mut out = Vec::new();
        for (id, reason) in recipients {
            let Some((_, email, name, ..)) = people.get(&id) else { continue };
            let headline = match (&update.change, reason) {
                (Change::Created { .. }, Reason::Assignee) => format!("{actor} assigned you a new request"),
                _ => headline.clone(),
            };
            let v = EmailView {
                name: name.clone(),
                issue_id: issue.id,
                title: issue.title.clone(),
                summary: summary.clone(),
                message_text: html_to_text(&message_html),
                message_html: message_html.clone(),
                photos,
                state: issue.state.clone(),
                assignee: assignee.clone(),
                priority: issue.priority.clone(),
                location: issue.location.clone(),
                link: link.clone(),
                reason: reason.text(),
                profile_link: format!("{base}/profile#notifications"),
            };
            out.push(OutgoingEmail {
                to: email.clone(),
                subject: format!("[Greenhouse #{}] {}: {headline}", issue.id, issue.title),
                text: UpdateText { v: &v }.render()?,
                html: UpdateHtml { v: &v }.render()?,
            });
        }
        Ok(out)
    })
    .await
}
