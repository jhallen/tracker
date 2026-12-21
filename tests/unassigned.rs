//! "Email me about every request that has no assignee" (users.notify_unassigned).

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use diesel::prelude::*;
use greenhouse_tracker::{AppState, build_app, config::Config, mailer::OutgoingEmail, schedule::run_due, schema::users};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, Option<String>, Option<String>, String) {
    let res = app.clone().oneshot(req).await.unwrap();
    let h = res.headers();
    let loc = h.get(header::LOCATION).map(|v| v.to_str().unwrap().to_string());
    let cookie = h
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|c| c.starts_with("gt_session=") && !c.starts_with("gt_session=;"))
        .map(|c| c.split(';').next().unwrap().to_string());
    let status = res.status();
    let body = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    (status, loc, cookie, body)
}

fn get(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path).header(header::HOST, "localhost").header(header::COOKIE, cookie).body(Body::empty()).unwrap()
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

fn new_issue(cookie: &str, title: &str, assignee: Option<i32>) -> Request<Body> {
    const B: &str = "XBOUNDARYX";
    let mut fields = vec![("title", title.to_string()), ("description", "Broken.".to_string())];
    if let Some(a) = assignee {
        fields.push(("assignee_id", a.to_string()));
    }
    let mut out = String::new();
    for (k, v) in fields {
        out.push_str(&format!("--{B}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
    }
    out.push_str(&format!("--{B}--\r\n"));
    Request::post("/issues/new")
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={B}"))
        .body(Body::from(out))
        .unwrap()
}

async fn register(app: &Router, user: &str) -> String {
    let (status, _, cookie, _) = call(
        app,
        post(
            "/register",
            None,
            &format!("email={user}%40example.com&display_name={user}&password=password123&password_confirm=password123"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    cookie.unwrap()
}

fn id_of(state: &AppState, user: &str) -> i32 {
    let mut c = state.pool.get().unwrap();
    users::table.filter(users::email.eq(format!("{user}@example.com"))).select(users::id).first(&mut c).unwrap()
}

/// Recipients (local parts, sorted) of the emails sent since `mark`.
fn to_since(state: &AppState, mark: usize) -> Vec<String> {
    let mut v: Vec<String> =
        state.mailer.sent().into_iter().skip(mark).map(|e| e.to.split('@').next().unwrap().to_string()).collect();
    v.sort();
    v
}

fn last(state: &AppState) -> OutgoingEmail {
    state.mailer.sent().pop().unwrap()
}

#[tokio::test]
async fn unassigned_alerts() {
    let dir = std::env::temp_dir().join(format!("gt-unassigned-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(Config::for_tests(dir.join("t.db").to_string_lossy().into(), dir.join("up"))).unwrap();
    let app = build_app(state.clone());

    let sam = register(&app, "sam").await; // ticks the box (first user: admin)
    let sue = register(&app, "sue").await; // ticks the box
    let wes = register(&app, "wes").await; // leaves it off (the default)
    let vic = register(&app, "vic").await; // unassigned alerts only, no other update emails
    let ned = register(&app, "ned").await; // ticks it, never verifies
    {
        let mut c = state.pool.get().unwrap();
        diesel::update(users::table.filter(users::email.ne("ned@example.com")))
            .set(users::email_verified_at.eq(Some(chrono::Utc::now().naive_utc())))
            .execute(&mut c)
            .unwrap();
    }

    // The profile has both checkboxes; unassigned alerts start off.
    let (_, _, _, body) = call(&app, get("/profile", &wes)).await;
    assert!(body.contains("name=\"notify_by_email\" checked"));
    assert!(body.contains("name=\"notify_unassigned\" >") && body.contains("Email me about every request that has no assignee"));
    for who in [&sam, &sue, &ned] {
        let (_, loc, _, _) =
            call(&app, post("/profile/notifications", Some(who), "notify_by_email=on&notify_unassigned=on")).await;
        assert_eq!(loc.as_deref(), Some("/profile?notice=notify#notifications"));
    }
    call(&app, post("/profile/notifications", Some(&vic), "notify_unassigned=on")).await;
    let (_, _, _, body) = call(&app, get("/profile?notice=notify", &vic)).await;
    assert!(body.contains("Email settings saved."));
    assert!(body.contains("name=\"notify_unassigned\" checked") && !body.contains("name=\"notify_by_email\" checked"));
    // No roles any more.
    let (_, _, _, body) = call(&app, Request::get("/register").header(header::HOST, "localhost").body(Body::empty()).unwrap()).await;
    assert!(!body.contains("name=\"role\""));
    // Admins see who gets the alerts.
    let (_, _, _, body) = call(&app, get("/admin/users", &sam)).await;
    assert!(body.contains("<th>Unassigned alerts</th>"));

    // A new request without an assignee: everyone who ticked the box and
    // can receive email (not Ned: unverified; not Wes: box off).
    let mark = state.mailer.sent().len();
    let (status, _, _, _) = call(&app, new_issue(&wes, "Heater 2 dead", None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(to_since(&state, mark), ["sam", "sue", "vic"]);
    let m = last(&state);
    assert!(m.subject.contains("new request from wes"), "{}", m.subject);
    assert!(m.text.contains("It has no assignee yet."));
    assert!(m.text.contains("because you asked to be emailed about requests that have no assignee"));

    // Your own unassigned request doesn't email you.
    let mark = state.mailer.sent().len();
    call(&app, new_issue(&sam, "Door sticks", None)).await;
    assert_eq!(to_since(&state, mark), ["sue", "vic"]);

    // With an assignee chosen, only the assignee is told.
    let mark = state.mailer.sent().len();
    let (_, loc, _, _) = call(&app, new_issue(&wes, "Lamp out", Some(id_of(&state, "sue")))).await;
    let lamp = loc.unwrap();
    assert_eq!(to_since(&state, mark), ["sue"]);
    assert!(last(&state).subject.contains("assigned you a new request"));

    // The assignee is removed while the request is open: the alert list is
    // told again. Sue hears once, as the former assignee; Wes as submitter.
    let mark = state.mailer.sent().len();
    call(&app, post(&format!("{lamp}/update"), Some(&wes), "state=assigned&assignee_id=&priority=normal")).await;
    assert_eq!(to_since(&state, mark), ["sam", "sue", "vic"]);
    let sams = state.mailer.sent().into_iter().skip(mark).find(|e| e.to.starts_with("sam")).unwrap();
    assert!(sams.text.contains("wes removed assignee sue."), "{}", sams.text);
    assert!(sams.text.contains("The request has no assignee now."));
    assert!(sams.text.contains("because you asked to be emailed about requests that have no assignee"));
    let sues = state.mailer.sent().into_iter().skip(mark).find(|e| e.to.starts_with("sue")).unwrap();
    assert!(sues.text.contains("because you were the assignee"));

    // Taking it, or closing a request while removing its assignee, is not
    // an alert.
    let mark = state.mailer.sent().len();
    call(&app, post(&format!("{lamp}/take"), Some(&sue), "")).await;
    assert!(!to_since(&state, mark).contains(&"sam".to_string()));
    let mark = state.mailer.sent().len();
    call(&app, post(&format!("{lamp}/update"), Some(&wes), "state=closed&assignee_id=&priority=normal")).await;
    let r = to_since(&state, mark);
    assert!(!r.contains(&"sam".to_string()) && !r.contains(&"vic".to_string()), "{r:?}");

    // Scheduled requests reach everyone on the list, including the person
    // who set up the schedule item (the server made it, not her).
    call(
        &app,
        post("/schedule", Some(&sue), "name=Check+CO2+sensors&description=Calibrate.&next_due=2031-05-01&period_months=6"),
    )
    .await;
    let mark = state.mailer.sent().len();
    let made = run_due(&state, chrono::NaiveDate::from_ymd_opt(2031, 5, 1).unwrap()).await.unwrap();
    assert_eq!(made.len(), 1);
    assert_eq!(to_since(&state, mark), ["sam", "sue", "vic"]);
    let m = last(&state);
    assert!(m.subject.contains("Check CO2 sensors: new scheduled maintenance request"), "{}", m.subject);
    assert!(m.text.contains("The maintenance schedule created this request. It has no assignee yet."));

    // Unticking the box stops the alerts.
    call(&app, post("/profile/notifications", Some(&sue), "notify_by_email=on")).await;
    let mark = state.mailer.sent().len();
    call(&app, new_issue(&wes, "Vent stuck", None)).await;
    assert_eq!(to_since(&state, mark), ["sam", "vic"]);
}
