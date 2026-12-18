//! "Forgot password": email a short-lived link that lets the user choose a
//! new password.
//!
//! * Links go only to **verified** addresses (`users.email_verified_at`),
//!   because the link proves ownership of the mailbox.
//! * A link is `<BASE_URL>/reset-password?token=…`. Only the token's SHA-256
//!   is stored (`password_resets`). It expires after `TOKEN_MINUTES` and
//!   works once.
//! * Opening the link only shows the form; the token is consumed when the
//!   new password is submitted (mail scanners that pre-open links can't
//!   burn it).
//! * A successful reset invalidates every other outstanding reset link and
//!   logs the user out of all other sessions.
//! * The "forgot password" page answers the same way whether or not the
//!   address exists, so it can't be used to discover accounts.

use askama::Template;
use chrono::{Duration, NaiveDateTime, Utc};
use diesel::prelude::*;

use crate::{
    AppState, db,
    error::AppError,
    mailer::OutgoingEmail,
    models::NewPasswordReset,
    schema::{password_resets, sessions, users},
};

pub const TOKEN_MINUTES: i64 = 10;
/// Minimum time between two reset emails to the same user.
pub const COOLDOWN_SECS: i64 = 60;

#[derive(Template)]
#[template(path = "email/reset.txt")]
struct ResetText<'a> {
    name: &'a str,
    link: &'a str,
    minutes: i64,
}

#[derive(Template)]
#[template(path = "email/reset.html")]
struct ResetHtml<'a> {
    name: &'a str,
    link: &'a str,
    minutes: i64,
}

/// What happened to a reset request. Only logged, never shown to the
/// requester (see module docs).
#[derive(Debug, PartialEq, Eq)]
pub enum RequestOutcome {
    Sent,
    NoSuchUser,
    Unverified,
    TooSoon,
    Failed(String),
}

/// Create a reset token for `email` (if eligible) and email the link.
pub async fn request_reset(state: &AppState, email: String) -> Result<RequestOutcome, AppError> {
    let token = super::random_token();
    let token_hash = super::hash_token(&token);
    let prepared = db::run(&state.pool, move |conn| {
        let user: Option<(i32, String, String, Option<NaiveDateTime>)> = users::table
            .filter(users::email.eq(&email))
            .select((users::id, users::email, users::display_name, users::email_verified_at))
            .first(conn)
            .optional()?;
        let Some((user_id, email, name, verified)) = user else {
            return Ok(Err(RequestOutcome::NoSuchUser));
        };
        if verified.is_none() {
            return Ok(Err(RequestOutcome::Unverified));
        }
        let now = Utc::now().naive_utc();
        let last: Option<NaiveDateTime> = password_resets::table
            .filter(password_resets::user_id.eq(user_id))
            .select(diesel::dsl::max(password_resets::created_at))
            .first(conn)?;
        if last.is_some_and(|t| (now - t).num_seconds() < COOLDOWN_SECS) {
            return Ok(Err(RequestOutcome::TooSoon));
        }
        // Tidy up long-dead links.
        diesel::delete(password_resets::table.filter(password_resets::expires_at.lt(now - Duration::days(1))))
            .execute(conn)?;
        diesel::insert_into(password_resets::table)
            .values(NewPasswordReset {
                user_id,
                token_hash,
                created_at: now,
                expires_at: now + Duration::minutes(TOKEN_MINUTES),
            })
            .execute(conn)?;
        Ok(Ok((email, name)))
    })
    .await?;
    let (email, name) = match prepared {
        Ok(v) => v,
        Err(outcome) => return Ok(outcome),
    };

    let link = format!("{}/reset-password?token={token}", state.config.base_url);
    let text = ResetText { name: &name, link: &link, minutes: TOKEN_MINUTES }.render()?;
    let html = ResetHtml { name: &name, link: &link, minutes: TOKEN_MINUTES }.render()?;
    Ok(match state
        .mailer
        .send(OutgoingEmail {
            to: email,
            subject: "Reset your Greenhouse Maintenance password".into(),
            text,
            html,
        })
        .await
    {
        Ok(()) => RequestOutcome::Sent,
        Err(e) => RequestOutcome::Failed(e),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum TokenStatus {
    Valid { reset_id: i32, user_id: i32 },
    Expired,
    Invalid,
}

fn check(conn: &mut SqliteConnection, token: &str) -> QueryResult<TokenStatus> {
    let row: Option<(i32, i32, NaiveDateTime, Option<NaiveDateTime>)> = password_resets::table
        .filter(password_resets::token_hash.eq(super::hash_token(token.trim())))
        .select((
            password_resets::id,
            password_resets::user_id,
            password_resets::expires_at,
            password_resets::used_at,
        ))
        .first(conn)
        .optional()?;
    Ok(match row {
        None | Some((_, _, _, Some(_))) => TokenStatus::Invalid,
        Some((_, _, expires, None)) if expires < Utc::now().naive_utc() => TokenStatus::Expired,
        Some((reset_id, user_id, _, None)) => TokenStatus::Valid { reset_id, user_id },
    })
}

/// Is this link still usable? (Does not consume it.)
pub async fn token_status(state: &AppState, token: String) -> Result<TokenStatus, AppError> {
    db::run(&state.pool, move |conn| Ok(check(conn, &token)?)).await
}

/// Set the new password. Returns the user id on success, or the reason the
/// link can't be used.
pub async fn complete_reset(
    state: &AppState,
    token: String,
    password_hash: String,
) -> Result<Result<i32, TokenStatus>, AppError> {
    db::run(&state.pool, move |conn| {
        conn.transaction::<_, AppError, _>(|conn| {
            let user_id = match check(conn, &token)? {
                TokenStatus::Valid { user_id, .. } => user_id,
                other => return Ok(Err(other)),
            };
            let now = Utc::now().naive_utc();
            diesel::update(users::table.find(user_id))
                .set(users::password_hash.eq(Some(password_hash)))
                .execute(conn)?;
            // Use up this link and any other outstanding ones.
            diesel::update(
                password_resets::table
                    .filter(password_resets::user_id.eq(user_id))
                    .filter(password_resets::used_at.is_null()),
            )
            .set(password_resets::used_at.eq(Some(now)))
            .execute(conn)?;
            // Log out everywhere: whoever knew the old password is out.
            diesel::delete(sessions::table.filter(sessions::user_id.eq(user_id))).execute(conn)?;
            Ok(Ok(user_id))
        })
    })
    .await
}
