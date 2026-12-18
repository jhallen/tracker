//! Issue update emails, interested parties (watch / stop watching) and
//! links that survive logging in.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use diesel::prelude::*;
use greenhouse_tracker::{AppState, build_app, config::Config, mailer::OutgoingEmail, schema::users};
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

const BOUNDARY: &str = "XBOUNDARYX";

fn post_multipart(path: &str, cookie: &str, fields: &[(&str, &str)]) -> Request<Body> {
    let mut out = String::new();
    for (k, v) in fields {
        out.push_str(&format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"));
    }
    out.push_str(&format!("--{BOUNDARY}--\r\n"));
    Request::post(path)
        .header(header::HOST, "localhost")
        .header(header::ORIGIN, "http://localhost")
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={BOUNDARY}"))
        .body(Body::from(out))
        .unwrap()
}

async fn register(app: &Router, user: &str, name: &str) -> String {
    let r = call(
        app,
        post(
            "/register",
            None,
            &format!("email={user}%40example.com&display_name={name}&password=password123&password_confirm=password123"),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    r.cookie.unwrap()
}

fn verify_all_except(state: &AppState, unverified: &str) {
    let mut conn = state.pool.get().unwrap();
    diesel::update(users::table.filter(users::email.ne(unverified)))
        .set(users::email_verified_at.eq(Some(chrono::Utc::now().naive_utc())))
        .execute(&mut conn)
        .unwrap();
}

fn user_id(state: &AppState, email: &str) -> i32 {
    let mut conn = state.pool.get().unwrap();
    users::table.filter(users::email.eq(email)).select(users::id).first(&mut conn).unwrap()
}

/// Update emails sent since `from`, sorted by recipient.
fn new_mail(state: &AppState, from: usize) -> Vec<OutgoingEmail> {
    let mut m: Vec<OutgoingEmail> = state.mailer.sent().into_iter().skip(from).collect();
    m.sort_by(|a, b| a.to.cmp(&b.to));
    m
}

fn recipients(m: &[OutgoingEmail]) -> Vec<&str> {
    m.iter().map(|e| e.to.split('@').next().unwrap()).collect()
}

#[tokio::test]
async fn update_emails_and_interested_parties() {
    let dir = std::env::temp_dir().join(format!("gt-notify-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(Config::for_tests(dir.join("t.db").to_string_lossy().into(), dir.join("up"))).unwrap();
    let app = build_app(state.clone());

    let alice = register(&app, "alice", "Alice").await; // submitter (first user: admin)
    let bob = register(&app, "bob", "Bob").await; // assignee
    let carol = register(&app, "carol", "Carol").await; // interested party
    let dave = register(&app, "dave", "Dave").await; // watches, but never verified
    let erin = register(&app, "erin", "Erin").await; // watches, turned emails off
    verify_all_except(&state, "dave@example.com");
    let bob_id = user_id(&state, "bob@example.com");

    // A new request assigned to Bob: Bob is told, nobody else.
    let mark = state.mailer.sent().len();
    let bid = bob_id.to_string();
    let r = call(
        &app,
        post_multipart(
            "/issues/new",
            &alice,
            &[
                ("title", "Fan 3 rattles"),
                ("description", "<p>The <b>fan</b> in house 3 rattles &amp; stops.</p>"),
                ("location", "House 3"),
                ("priority", "high"),
                ("assignee_id", &bid),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let issue = r.loc.unwrap(); // /issues/1
    let m = new_mail(&state, mark);
    assert_eq!(recipients(&m), ["bob"]);
    assert!(m[0].subject.contains("#1") && m[0].subject.contains("Alice assigned you a new request"));
    assert!(m[0].text.contains("The fan in house 3 rattles & stops."));
    assert!(m[0].html.contains("<b>fan</b>"));
    assert!(m[0].text.contains("http://localhost/issues/1"));

    // Watch / stop watching buttons.
    let r = call(&app, get(&issue, Some(&carol))).await;
    assert!(r.body.contains("Interested parties") && r.body.contains("/issues/1/watch"));
    let r = call(&app, get(&issue, Some(&alice))).await;
    assert!(r.body.contains("automatically as the submitter"));
    assert!(!r.body.contains("/issues/1/watch\""));
    for who in [&carol, &dave, &erin] {
        let r = call(&app, post(&format!("{issue}/watch"), Some(who), "")).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER);
    }
    call(&app, post(&format!("{issue}/watch"), Some(&carol), "")).await; // twice is fine
    let r = call(&app, get(&issue, Some(&carol))).await;
    assert!(r.body.contains("Stop watching") && r.body.contains("<li>Carol</li>") && r.body.contains("<li>Dave</li>"));
    let r = call(&app, get(&issue, Some(&dave))).await;
    assert!(r.body.contains("Verify your email address"));
    let r = call(&app, get("/profile", Some(&erin))).await;
    assert!(r.body.contains("name=\"notify_by_email\" checked"));
    let r = call(&app, post("/profile/notifications", Some(&erin), "")).await;
    assert_eq!(r.loc.as_deref(), Some("/profile?notice=notify-off#notifications"));
    let r = call(&app, get("/profile", Some(&erin))).await;
    assert!(r.body.contains("Email notifications") && !r.body.contains("name=\"notify_by_email\" checked"));
    // Watched requests show on the dashboard and in the list filter.
    let r = call(&app, get("/", Some(&carol))).await;
    assert!(r.body.contains("Watching") && r.body.contains("Fan 3 rattles"));
    let r = call(&app, get("/issues?scope=watching", Some(&carol))).await;
    assert!(r.body.contains("Fan 3 rattles"));
    let r = call(&app, get("/issues?scope=watching", Some(&bob))).await;
    assert!(!r.body.contains("Fan 3 rattles"));

    // Bob asks a question: Alice and Carol hear about it, with the text.
    // Bob (the author), Dave (unverified) and Erin (opted out) don't.
    let mark = state.mailer.sent().len();
    let r = call(
        &app,
        post_multipart(&format!("{issue}/comments"), &bob, &[("kind", "question"), ("body", "<p>Is it the <i>left</i> fan?</p>")]),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let cid = r.loc.unwrap().split("posted=").nth(1).unwrap().split('#').next().unwrap().to_string();
    let m = new_mail(&state, mark);
    assert_eq!(recipients(&m), ["alice", "carol"]);
    assert!(m[0].subject.contains("Bob asked a question"));
    assert!(m[0].text.contains("Is it the left fan?"));
    assert!(m[0].html.contains("<i>left</i>"));
    let link = format!("http://localhost/issues/1?comment={cid}");
    assert!(m[0].text.contains(&link), "{}", m[0].text);
    assert!(m[0].text.contains("because you submitted this request"));
    assert!(m[1].text.contains("because you are an interested party"));

    // Status change by Alice: reassign to Carol and close. Bob (the former
    // assignee), Carol (new assignee) get the summary.
    let mark = state.mailer.sent().len();
    let carol_id = user_id(&state, "carol@example.com");
    let r = call(
        &app,
        post(&format!("{issue}/update"), Some(&alice), &format!("state=closed&assignee_id={carol_id}&priority=high")),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let m = new_mail(&state, mark);
    assert_eq!(recipients(&m), ["bob", "carol"]);
    assert!(m[0].text.contains("Alice changed state from assigned to closed."));
    assert!(m[0].text.contains("Alice assigned to Carol."));
    assert!(m[0].text.contains("because you were the assignee"));
    assert!(m[1].text.contains("because this request is assigned to you"));
    assert!(m[1].subject.contains("Alice updated the request"));

    // Carol stops watching (she's the assignee now anyway); a later note
    // from Alice still reaches her as the assignee, but not Bob any more.
    call(&app, post(&format!("{issue}/unwatch"), Some(&carol), "")).await;
    let r = call(&app, get(&issue, Some(&carol))).await;
    assert!(!r.body.contains("<li>Carol</li>"));
    let mark = state.mailer.sent().len();
    call(&app, post_multipart(&format!("{issue}/comments"), &alice, &[("kind", "note"), ("body", "Thanks!")])).await;
    let m = new_mail(&state, mark);
    assert_eq!(recipients(&m), ["carol"]);
    assert!(m[0].subject.contains("Alice added a note"));

    // No change, no email.
    let mark = state.mailer.sent().len();
    call(&app, post(&format!("{issue}/update"), Some(&alice), &format!("state=closed&assignee_id={carol_id}&priority=high"))).await;
    assert_eq!(new_mail(&state, mark).len(), 0);
}

#[tokio::test]
async fn links_survive_login() {
    let dir = std::env::temp_dir().join(format!("gt-next-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(Config::for_tests(dir.join("t.db").to_string_lossy().into(), dir.join("up"))).unwrap();
    let app = build_app(state.clone());
    let alice = register(&app, "alice", "Alice").await;
    call(&app, post_multipart("/issues/new", &alice, &[("title", "Leaky valve"), ("description", "drip")])).await;

    // Logged out: the issue link goes to the login page, remembering it.
    let r = call(&app, get("/issues/1?comment=5", None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let login = r.loc.unwrap();
    assert_eq!(login, "/login?next=%2Fissues%2F1%3Fcomment%3D5");
    let r = call(&app, get(&login, None)).await;
    assert!(r.body.contains("name=\"next\" value=\"/issues/1?comment=5\""));
    assert!(r.body.contains("/register?next=/issues/1%3Fcomment%3D5"), "{}", r.body);

    // Logging in goes straight to the issue.
    let r = call(
        &app,
        post("/login", None, "email=alice%40example.com&password=password123&next=%2Fissues%2F1%3Fcomment%3D5"),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.loc.as_deref(), Some("/issues/1?comment=5"));
    let cookie = r.cookie.unwrap();
    let r = call(&app, get("/issues/1?comment=5", Some(&cookie))).await;
    assert!(r.body.contains("Leaky valve"));

    // A wrong password keeps the destination.
    let r = call(&app, post("/login", None, "email=alice%40example.com&password=nope&next=%2Fissues%2F1")).await;
    assert!(r.body.contains("name=\"next\" value=\"/issues/1\""));

    // Signing up from that page also continues there.
    let r = call(
        &app,
        post(
            "/register",
            None,
            "email=new%40example.com&display_name=New&password=password123&password_confirm=password123&next=%2Fissues%2F1",
        ),
    )
    .await;
    assert_eq!(r.loc.as_deref(), Some("/issues/1"));

    // Only local paths: no open redirect.
    for bad in ["https%3A%2F%2Fevil.example", "%2F%2Fevil.example", "%2F%5Cevil.example", "%2Flogout"] {
        let r = call(&app, post("/login", None, &format!("email=alice%40example.com&password=password123&next={bad}"))).await;
        assert_eq!(r.loc.as_deref(), Some("/"), "next={bad}");
    }
    // The plain dashboard and POSTs don't add ?next=.
    assert_eq!(call(&app, get("/", None)).await.loc.as_deref(), Some("/login"));
    let r = call(&app, post("/issues/1/watch", None, "")).await;
    assert_eq!(r.loc.as_deref(), Some("/login"));
}
