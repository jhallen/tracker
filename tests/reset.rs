//! "Forgot password": link only to verified addresses, 10-minute expiry,
//! single use, logs out other sessions, no account enumeration.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use diesel::prelude::*;
use greenhouse_tracker::{AppState, build_app, config::Config, schema::password_resets};
use http_body_util::BodyExt;
use tower::ServiceExt;

struct R {
    status: StatusCode,
    loc: Option<String>,
    cookie: Option<String>,
    referrer_policy: Option<String>,
    body: String,
}

async fn call(app: &Router, req: Request<Body>) -> R {
    let res = app.clone().oneshot(req).await.unwrap();
    let h = res.headers();
    let r = R {
        status: res.status(),
        loc: h.get(header::LOCATION).map(|v| v.to_str().unwrap().into()),
        referrer_policy: h.get(header::REFERRER_POLICY).map(|v| v.to_str().unwrap().into()),
        cookie: h
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .find(|c| c.starts_with("gt_session=") && !c.starts_with("gt_session=;"))
            .map(|c| c.split(';').next().unwrap().to_string()),
        body: String::new(),
    };
    let body = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    R { body, ..r }
}

fn get(path: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path).header(header::HOST, "localhost");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::empty()).unwrap()
}

fn post(path: &str, cookie: Option<&str>, body: &str) -> Request<Body> {
    let mut b = Request::post(path)
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn find_link(text: &str, path: &str) -> String {
    let start = text.find(&format!("http://localhost{path}?token=")).expect("link in email");
    let link: String = text[start..].chars().take_while(|c| !c.is_whitespace()).collect();
    link.trim_start_matches("http://localhost").to_string()
}

fn token_of(link: &str) -> String {
    link.split("token=").nth(1).unwrap().to_string()
}

async fn register(app: &Router, email: &str) -> String {
    let r = call(
        app,
        post(
            "/register",
            None,
            &format!("email={email}&display_name=X&password=oldpassword1&password_confirm=oldpassword1"),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    r.cookie.unwrap()
}

fn sent(state: &AppState) -> Vec<greenhouse_tracker::mailer::OutgoingEmail> {
    state.mailer.sent()
}

fn backdate_resets(state: &AppState, created_mins_ago: i64, expires_mins_ago: Option<i64>) {
    let mut conn = state.pool.get().unwrap();
    let now = chrono::Utc::now().naive_utc();
    diesel::update(password_resets::table)
        .set(password_resets::created_at.eq(now - chrono::Duration::minutes(created_mins_ago)))
        .execute(&mut conn)
        .unwrap();
    if let Some(m) = expires_mins_ago {
        diesel::update(password_resets::table)
            .set(password_resets::expires_at.eq(now - chrono::Duration::minutes(m)))
            .execute(&mut conn)
            .unwrap();
    }
}

#[tokio::test]
async fn forgot_password_flow() {
    let dir = std::env::temp_dir().join(format!("gt-reset-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(Config::for_tests(dir.join("t.db").to_string_lossy().into(), dir.join("up"))).unwrap();
    let app = build_app(state.clone());

    // Alice verifies her address; Bob doesn't.
    let alice_session = register(&app, "alice%40example.com").await;
    let verify = find_link(&sent(&state)[0].text, "/verify-email");
    call(&app, get(&verify, None)).await;
    register(&app, "bob%40example.com").await;
    let baseline = sent(&state).len(); // 2 verification emails

    // The login page links to the reset page.
    let r = call(&app, get("/login", None)).await;
    assert!(r.body.contains("Forgot your password?") && r.body.contains("/forgot-password"));
    let r = call(&app, get("/forgot-password?email=alice%40example.com", None)).await;
    assert!(r.body.contains("Email me a reset link") && r.body.contains("alice@example.com"));

    // Same answer for a verified, an unverified and an unknown address...
    let mut pages = Vec::new();
    for email in ["Alice%40Example.com", "bob%40example.com", "nobody%40example.com"] {
        let r = call(&app, post("/forgot-password", None, &format!("email={email}"))).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.body.contains("Check your email"));
        assert!(r.body.contains("expires in <strong>10 minutes"));
        pages.push(r.body.replace("alice@example.com", "X").replace("bob@example.com", "X").replace("nobody@example.com", "X"));
    }
    assert!(pages.iter().all(|p| p == &pages[0]), "responses must not reveal which accounts exist");
    // ...but only the verified one gets an email.
    let mails = sent(&state);
    assert_eq!(mails.len(), baseline + 1);
    let mail = mails.last().unwrap();
    assert_eq!(mail.to, "alice@example.com");
    assert!(mail.subject.contains("Reset"));
    assert!(mail.text.contains("10 minutes"));
    let link = find_link(&mail.text, "/reset-password");

    // Asking again right away doesn't send another.
    call(&app, post("/forgot-password", None, "email=alice%40example.com")).await;
    assert_eq!(sent(&state).len(), baseline + 1);

    // Opening the link shows the form and does not use it up.
    for _ in 0..2 {
        let r = call(&app, get(&link, None)).await;
        assert!(r.body.contains("Choose a new password") && r.body.contains("Set new password"));
        assert_eq!(r.referrer_policy.as_deref(), Some("same-origin"));
    }
    let token = token_of(&link);

    // Validation errors keep the form.
    let r = call(&app, post("/reset-password", None, &format!("token={token}&password=short&password_confirm=short"))).await;
    assert!(r.body.contains("at least 8 characters") && r.body.contains("Set new password"));
    let r = call(&app, post("/reset-password", None, &format!("token={token}&password=newpassword1&password_confirm=different1"))).await;
    assert!(r.body.contains("do not match"));

    // Success: logged in on this device, other sessions logged out.
    let r = call(&app, post("/reset-password", None, &format!("token={token}&password=newpassword1&password_confirm=newpassword1"))).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.loc.as_deref(), Some("/profile?notice=reset"));
    let new_session = r.cookie.expect("logged in after reset");
    let r = call(&app, get("/profile?notice=reset", Some(&new_session))).await;
    assert!(r.body.contains("Your password has been changed"));
    let r = call(&app, get("/", Some(&alice_session))).await;
    assert_eq!(r.loc.as_deref(), Some("/login"), "old session must be logged out");

    // New password works, old one doesn't.
    let r = call(&app, post("/login", None, "email=alice%40example.com&password=newpassword1")).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = call(&app, post("/login", None, "email=alice%40example.com&password=oldpassword1")).await;
    assert!(r.body.contains("Incorrect email or password"));

    // The link is single-use.
    let r = call(&app, get(&link, None)).await;
    assert!(r.body.contains("Link not valid"));
    let r = call(&app, post("/reset-password", None, &format!("token={token}&password=another123&password_confirm=another123"))).await;
    assert!(r.body.contains("Link not valid"));

    // A link older than 10 minutes is refused and changes nothing.
    backdate_resets(&state, 5, None);
    call(&app, post("/forgot-password", None, "email=alice%40example.com")).await;
    let link2 = find_link(&sent(&state).last().unwrap().text, "/reset-password");
    assert_ne!(link, link2);
    backdate_resets(&state, 11, Some(1));
    let r = call(&app, get(&link2, None)).await;
    assert!(r.body.contains("Link expired") && r.body.contains("Send a new reset link"));
    let r = call(&app, post("/reset-password", None, &format!("token={}&password=another123&password_confirm=another123", token_of(&link2)))).await;
    assert!(r.body.contains("Link expired"));
    let r = call(&app, post("/login", None, "email=alice%40example.com&password=newpassword1")).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "password unchanged by expired link");

    // Garbage token.
    let r = call(&app, get("/reset-password?token=nope", None)).await;
    assert!(r.body.contains("Link not valid"));
    let _ = std::fs::remove_dir_all(dir);
}
