//! Periodic maintenance schedule: editing the table and generating issues.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use chrono::{Datelike, NaiveDate};
use diesel::prelude::*;
use greenhouse_tracker::{
    AppState, build_app,
    config::Config,
    schedule::{self, run_due},
    schema::{issues, maintenance_schedules},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

struct R {
    status: StatusCode,
    loc: Option<String>,
    cookie: Option<String>,
    body: String,
}

async fn call(app: &Router, req: Request<Body>) -> R {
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
    R { status, loc, cookie, body }
}

fn get(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path)
        .header(header::HOST, "localhost")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn post(path: &str, cookie: &str, body: &str) -> Request<Body> {
    Request::post(path)
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::COOKIE, cookie)
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn register(app: &Router, user: &str) -> String {
    let r = call(
        app,
        Request::post("/register")
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "email={user}%40example.com&display_name={user}&password=password123&password_confirm=password123"
            )))
            .unwrap(),
    )
    .await;
    r.cookie.unwrap()
}

fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

fn next_due(state: &AppState, id: i32) -> NaiveDate {
    let mut c = state.pool.get().unwrap();
    maintenance_schedules::table.find(id).select(maintenance_schedules::next_due).first(&mut c).unwrap()
}

fn generated(state: &AppState, id: i32) -> Vec<(i32, String, String)> {
    let mut c = state.pool.get().unwrap();
    issues::table
        .filter(issues::schedule_id.eq(id))
        .order(issues::id.asc())
        .select((issues::id, issues::title, issues::description_html))
        .load(&mut c)
        .unwrap()
}

#[tokio::test]
async fn schedule_table_and_generation() {
    let dir = std::env::temp_dir().join(format!("gt-sched-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(Config::for_tests(dir.join("t.db").to_string_lossy().into(), dir.join("up"))).unwrap();
    let app = build_app(state.clone());
    let alice = register(&app, "alice").await;
    let bob = register(&app, "bob").await; // not an admin: anyone can edit

    // The page is linked from the menu and starts empty.
    let r = call(&app, get("/schedule", &bob)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("href=\"/schedule\"") && r.body.contains("Nothing is scheduled yet"));

    // Validation.
    let r = call(&app, post("/schedule", &bob, "name=&next_due=2030-01-01&period_months=3")).await;
    assert!(r.body.contains("Please give the item a name"));
    let r = call(&app, post("/schedule", &bob, "name=Belts&next_due=2030-01-01&period_months=0")).await;
    assert!(r.body.contains("whole number of months") && r.body.contains("value=\"Belts\""));
    let r = call(&app, post("/schedule", &bob, "name=Belts&next_due=soon&period_months=3")).await;
    assert!(r.body.contains("choose the date"));

    // A future item: listed, nothing generated.
    let r = call(
        &app,
        post(
            "/schedule",
            &bob,
            "name=Replace+fan+belts&description=Check+tension+%26+wear&next_due=2030-01-31&period_months=1",
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.loc.as_deref(), Some("/schedule?notice=added#s1"));
    let r = call(&app, get("/schedule?notice=added", &alice)).await;
    assert!(r.body.contains("Item added") && r.body.contains("Replace fan belts"));
    assert!(r.body.contains("Check tension &amp; wear") && r.body.contains("every month"));
    assert!(r.body.contains("Thu 31 Jan 2030") && r.body.contains("none yet"));
    assert!(generated(&state, 1).is_empty());

    // When the day comes: one issue, date moves on a month, keeping the
    // 31st where the month has one.
    let made = run_due(&state, d("2030-01-31")).await.unwrap();
    assert_eq!(made.len(), 1);
    let issues = generated(&state, 1);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].1, "Replace fan belts");
    assert!(issues[0].2.contains("Check tension &amp; wear"));
    assert_eq!(next_due(&state, 1), d("2030-02-28"));
    // Running again the same day does nothing.
    assert!(run_due(&state, d("2030-01-31")).await.unwrap().is_empty());
    run_due(&state, d("2030-02-28")).await.unwrap();
    assert_eq!(next_due(&state, 1), d("2030-03-31"));
    assert_eq!(generated(&state, 1).len(), 2);

    // The generated issue says where it came from.
    let iid = issues[0].0;
    let r = call(&app, get(&format!("/issues/{iid}"), &alice)).await;
    assert!(r.body.contains("Scheduled maintenance") && r.body.contains("/schedule#s1"));
    assert!(r.body.contains("created this request from the maintenance schedule (every month)"));
    assert!(r.body.contains("unassigned"));
    let r = call(&app, get("/schedule", &alice)).await;
    assert!(r.body.contains(&format!("href=\"/issues/{}\"", generated(&state, 1)[1].0)));

    // Months late (server was off): one issue, then the next date after today.
    run_due(&state, d("2030-07-04")).await.unwrap();
    assert_eq!(generated(&state, 1).len(), 3);
    assert_eq!(next_due(&state, 1), d("2030-07-31"));

    // Editing to a date that has already arrived generates right away.
    let today = schedule::today();
    let r = call(&app, get("/schedule/1/edit", &alice)).await;
    assert!(r.body.contains("value=\"Replace fan belts\"") && r.body.contains("value=\"2030-07-31\""));
    let r = call(
        &app,
        post(
            "/schedule/1",
            &alice,
            &format!("name=Fan+belts&description=&next_due={}&period_months=6", today.format("%Y-%m-%d")),
        ),
    )
    .await;
    let loc = r.loc.unwrap();
    assert!(loc.starts_with("/schedule?notice=saved&issue="), "{loc}");
    assert_eq!(next_due(&state, 1), schedule::add_months(today, 6, today.day()));
    let all = generated(&state, 1);
    assert_eq!(all.len(), 4);
    assert_eq!(all[3].1, "Fan belts");
    let r = call(&app, get(&loc, &alice)).await;
    assert!(r.body.contains("was created and the next date moved forward") && r.body.contains("every 6 months"));

    // Removing the item keeps the requests it made.
    let r = call(&app, post("/schedule/1/delete", &bob, "")).await;
    assert_eq!(r.loc.as_deref(), Some("/schedule?notice=deleted"));
    assert!(generated(&state, 1).is_empty());
    let r = call(&app, get(&format!("/issues/{iid}"), &alice)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains("Scheduled maintenance"));
    assert!(call(&app, get("/schedule/1/edit", &alice)).await.status == StatusCode::NOT_FOUND);
}
