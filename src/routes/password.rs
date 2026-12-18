//! "Forgot password" pages. See `auth/reset.rs` for the rules.

use axum::{
    Form,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Redirect, Response},
};
use axum_extra::extract::cookie::CookieJar;
use serde::Deserialize;

use crate::{
    AppState,
    auth::{
        self, MIN_PASSWORD_LEN, MaybeUser, normalize_email,
        reset::{self, RequestOutcome, TOKEN_MINUTES, TokenStatus},
    },
    error::AppError,
    views::{ForgotPasswordPage, Nav, ResetPasswordPage, render},
};

#[derive(Deserialize, Default)]
pub struct ForgotQuery {
    #[serde(default)]
    email: String,
}

pub async fn forgot_form(
    MaybeUser(user): MaybeUser,
    Query(q): Query<ForgotQuery>,
) -> Result<Response, AppError> {
    let email = user.as_ref().map(|u| u.email.clone()).unwrap_or(q.email);
    render(&ForgotPasswordPage {
        nav: user.as_ref().and_then(Nav::of),
        email,
        sent_to: None,
        minutes: TOKEN_MINUTES,
    })
}

#[derive(Deserialize)]
pub struct ForgotForm {
    email: String,
}

pub async fn forgot_submit(
    State(state): State<AppState>,
    MaybeUser(user): MaybeUser,
    Form(form): Form<ForgotForm>,
) -> Result<Response, AppError> {
    let email = normalize_email(&form.email);
    if email.contains('@') {
        // With real SMTP, send in the background: the page then responds
        // equally fast whether or not the account exists.
        let job = {
            let (state, email) = (state.clone(), email.clone());
            async move {
                match reset::request_reset(&state, email.clone()).await {
                    Ok(RequestOutcome::Sent) => tracing::info!("password reset link sent to {email}"),
                    Ok(other) => tracing::info!("password reset for {email} not sent: {other:?}"),
                    Err(e) => tracing::warn!("password reset for {email} failed: {e}"),
                }
            }
        };
        if state.mailer.delivers() {
            tokio::spawn(job);
        } else {
            job.await;
        }
    }
    render(&ForgotPasswordPage {
        nav: user.as_ref().and_then(Nav::of),
        email: email.clone(),
        sent_to: Some(email),
        minutes: TOKEN_MINUTES,
    })
}

#[derive(Deserialize)]
pub struct ResetQuery {
    #[serde(default)]
    token: String,
}

fn reset_page(token: String, status: &TokenStatus, error: Option<String>) -> Result<Response, AppError> {
    let page = ResetPasswordPage {
        nav: None,
        token,
        usable: matches!(status, TokenStatus::Valid { .. }),
        expired: matches!(status, TokenStatus::Expired),
        error,
        min_password: MIN_PASSWORD_LEN,
        minutes: TOKEN_MINUTES,
    };
    let mut resp = render(&page)?;
    // Keep the token out of caches and out of Referer headers sent to other
    // sites. (Not "no-referrer": that makes browsers send `Origin: null` on
    // the form post, which same_origin_guard rightly rejects.)
    let h = resp.headers_mut();
    h.insert(header::REFERRER_POLICY, header::HeaderValue::from_static("same-origin"));
    h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    Ok(resp)
}

/// The link in the email. Shows the "choose a new password" form.
pub async fn reset_form(
    State(state): State<AppState>,
    Query(q): Query<ResetQuery>,
) -> Result<Response, AppError> {
    let status = reset::token_status(&state, q.token.clone()).await?;
    reset_page(q.token, &status, None)
}

#[derive(Deserialize)]
pub struct ResetForm {
    token: String,
    password: String,
    password_confirm: String,
}

pub async fn reset_submit(
    State(state): State<AppState>,
    jar: CookieJar,
    Form(form): Form<ResetForm>,
) -> Result<Response, AppError> {
    let problem = if form.password.len() < MIN_PASSWORD_LEN {
        Some(format!("Passwords must be at least {MIN_PASSWORD_LEN} characters."))
    } else if form.password != form.password_confirm {
        Some("The two passwords do not match.".to_string())
    } else {
        None
    };
    if let Some(msg) = problem {
        let status = reset::token_status(&state, form.token.clone()).await?;
        return reset_page(form.token, &status, Some(msg));
    }
    let hash = auth::hash_password(&form.password)?;
    match reset::complete_reset(&state, form.token.clone(), hash).await? {
        Ok(user_id) => {
            // Log the user straight in on this device.
            let cookie = auth::start_session(&state, user_id).await?;
            Ok((jar.add(cookie), Redirect::to("/profile?notice=reset")).into_response())
        }
        Err(status) => reset_page(form.token, &status, None),
    }
}
