//! User roles and the "new unassigned request" email to supervisors.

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

async fn register(app: &Router, user: &str, role: Option<&str>) -> String {
    let role = role.map(|r| format!("&role={r}")).unwrap_or_default();
    let (status, _, cookie, _) = call(
        app,
        post(
            "/register",
            None,
            &format!("email={user}%40example.com&display_name={user}&password=password123&password_confirm=password123{role}"),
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
async fn supervisors_hear_about_unassigned_requests() {
    let dir = std::env::temp_dir().join(format!("gt-roles-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(Config::for_tests(dir.join("t.db").to_string_lossy().into(), dir.join("up"))).unwrap();
    let app = build_app(state.clone());

    // Choosing a role at sign-up; the default is worker.
    let (_, _, _, body) = call(&app, Request::get("/register").header(header::HOST, "localhost").body(Body::empty()).unwrap()).await;
    assert!(body.contains("name=\"role\" value=\"worker\" checked") && body.contains("Supervisor"));
    let sam = register(&app, "sam", Some("supervisor")).await;
    let sue = register(&app, "sue", None).await; // becomes a supervisor on her profile
    let wes = register(&app, "wes", None).await; // worker
    let vic = register(&app, "vic", Some("supervisor")).await; // supervisor who turns emails off
    let _ = register(&app, "ned", Some("supervisor")).await; // supervisor, never verifies
    let bad = register(&app, "eve", Some("boss")).await; // unknown role → worker
    {
        let mut c = state.pool.get().unwrap();
        diesel::update(users::table.filter(users::email.ne("ned@example.com")))
            .set(users::email_verified_at.eq(Some(chrono::Utc::now().naive_utc())))
            .execute(&mut c)
            .unwrap();
    }
    let (_, loc, _, _) = call(&app, post("/profile", Some(&sue), "display_name=Sue&role=supervisor")).await;
    assert_eq!(loc.as_deref(), Some("/profile?notice=saved"));
    let (_, _, _, body) = call(&app, get("/profile", &sue)).await;
    assert!(body.contains("name=\"role\" value=\"supervisor\" checked"));
    let (_, _, _, body) = call(&app, get("/profile", &bad)).await;
    assert!(body.contains("name=\"role\" value=\"worker\" checked"));
    call(&app, post("/profile/notifications", Some(&vic), "")).await;
    // A bad value on the profile keeps the current role.
    call(&app, post("/profile", Some(&sue), "display_name=Sue&role=king")).await;
    let (_, _, _, body) = call(&app, get("/profile", &sue)).await;
    assert!(body.contains("name=\"role\" value=\"supervisor\" checked"));
    // The admin (first user, sam) sees roles in the user list.
    let (_, _, _, body) = call(&app, get("/admin/users", &sam)).await;
    assert!(body.contains("<th>Role</th>") && body.contains("<td data-label=\"Role\">supervisor</td>"));

    // A worker reports an unassigned problem: every supervisor who can
    // receive email is told (not Vic: emails off; not Ned: unverified).
    let mark = state.mailer.sent().len();
    let (status, _, _, _) = call(&app, new_issue(&wes, "Heater 2 dead", None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(to_since(&state, mark), ["sam", "sue"]);
    let m = last(&state);
    assert!(m.subject.contains("new request from wes"), "{}", m.subject);
    assert!(m.text.contains("It has no assignee yet."));
    assert!(m.text.contains("because you are a supervisor and this new request has no assignee yet"));

    // A supervisor's own report goes to the other supervisors only.
    let mark = state.mailer.sent().len();
    call(&app, new_issue(&sam, "Door sticks", None)).await;
    assert_eq!(to_since(&state, mark), ["sue"]);

    // With an assignee chosen, only the assignee is told.
    let mark = state.mailer.sent().len();
    call(&app, new_issue(&wes, "Lamp out", Some(id_of(&state, "sue")))).await;
    assert_eq!(to_since(&state, mark), ["sue"]);
    assert!(last(&state).subject.contains("assigned you a new request"));

    // Scheduled requests reach every supervisor, including the one who set
    // up the schedule item (the server made it, not her).
    call(
        &app,
        post("/schedule", Some(&sue), "name=Check+CO2+sensors&description=Calibrate.&next_due=2031-05-01&period_months=6"),
    )
    .await;
    let mark = state.mailer.sent().len();
    let made = run_due(&state, chrono::NaiveDate::from_ymd_opt(2031, 5, 1).unwrap()).await.unwrap();
    assert_eq!(made.len(), 1);
    assert_eq!(to_since(&state, mark), ["sam", "sue"]);
    let m = last(&state);
    assert!(m.subject.contains("Check CO2 sensors: new scheduled maintenance request"), "{}", m.subject);
    assert!(m.text.contains("The maintenance schedule created this request. It has no assignee yet."));
    assert!(m.text.contains("Calibrate."));

    // Later changes are not "new unassigned requests": supervisors who
    // aren't involved don't get them.
    let mark = state.mailer.sent().len();
    let issue = format!("/issues/{}", made[0].issue_id);
    call(&app, post(&format!("{issue}/take"), Some(&wes), "")).await;
    assert!(!to_since(&state, mark).contains(&"sam".to_string()));
}
