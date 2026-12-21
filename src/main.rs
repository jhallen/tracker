//! Command-line entry point.
//!
//! ```text
//! greenhouse-tracker [serve]                     run the web server (default)
//! greenhouse-tracker migrate                     apply pending migrations and exit
//! greenhouse-tracker make-admin <email>          grant admin rights to a user
//! greenhouse-tracker create-user <email> <name>  create a password user (prompts on stdin)
//! greenhouse-tracker set-password <email>        set a user's password (prompts on stdin)
//! greenhouse-tracker run-schedule                create requests for due maintenance schedule items
//! greenhouse-tracker test-email <address>        check the SMTP settings and send a test email
//! ```

use diesel::prelude::*;
use greenhouse_tracker::{AppState, auth, build_app, config::Config, db, schema::users};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // A malformed .env must not be ignored: dotenvy stops at the first bad
    // line, so every setting after it would silently be missing.
    match dotenvy::dotenv() {
        Ok(_) => {}
        Err(e) if e.not_found() => {}
        Err(e) => {
            eprintln!("Error in .env: {e}");
            eprintln!(
                "Values containing spaces, $, #, quotes or backslashes must be quoted. Single quotes \
                 keep everything literally, e.g. SMTP_PASSWORD='p$ss word#1'."
            );
            std::process::exit(2);
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("greenhouse_tracker=info,tower_http=info")),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = Config::from_env();

    match args.first().map(String::as_str) {
        None | Some("serve") => serve(config).await,
        Some("migrate") => {
            let pool = db::build_pool(&config.database_url)?;
            let applied = db::run_migrations(&pool)?;
            if applied.is_empty() {
                println!("Database is up to date.");
            }
            for m in applied {
                println!("Applied {m}");
            }
            Ok(())
        }
        Some("make-admin") => {
            let email = args.get(1).ok_or_else(|| anyhow::anyhow!("usage: make-admin <email>"))?;
            let pool = db::build_pool(&config.database_url)?;
            let mut conn = pool.get()?;
            let n = diesel::update(users::table.filter(users::email.eq(auth::normalize_email(email))))
                .set(users::is_admin.eq(true))
                .execute(&mut conn)?;
            if n == 0 {
                anyhow::bail!("no user with email {email}");
            }
            println!("{email} is now an admin.");
            Ok(())
        }
        Some("create-user") => {
            let (Some(email), Some(name)) = (args.get(1), args.get(2)) else {
                anyhow::bail!("usage: create-user <email> <display name>  (password read from stdin)");
            };
            let mut password = String::new();
            eprint!("Password: ");
            std::io::stdin().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            if password.len() < auth::MIN_PASSWORD_LEN {
                anyhow::bail!("password must be at least {} characters", auth::MIN_PASSWORD_LEN);
            }
            let pool = db::build_pool(&config.database_url)?;
            db::run_migrations(&pool)?;
            let mut conn = pool.get()?;
            let hash = auth::hash_password(password).map_err(|e| anyhow::anyhow!("{e}"))?;
            let user = auth::create_user(&mut conn, &auth::normalize_email(email), name, Some(&hash), false)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("Created user #{} ({}){}", user.id, user.email, if user.is_admin { " as admin" } else { "" });
            Ok(())
        }
        Some("set-password") => {
            // For users who can't use "Forgot password" (address never verified).
            let email = args.get(1).ok_or_else(|| anyhow::anyhow!("usage: set-password <email>"))?;
            let mut password = String::new();
            eprint!("New password: ");
            std::io::stdin().read_line(&mut password)?;
            let password = password.trim_end_matches(['\r', '\n']);
            if password.len() < auth::MIN_PASSWORD_LEN {
                anyhow::bail!("password must be at least {} characters", auth::MIN_PASSWORD_LEN);
            }
            let hash = auth::hash_password(password).map_err(|e| anyhow::anyhow!("{e}"))?;
            let pool = db::build_pool(&config.database_url)?;
            let mut conn = pool.get()?;
            let email = auth::normalize_email(email);
            let id: i32 = users::table
                .filter(users::email.eq(&email))
                .select(users::id)
                .first(&mut conn)
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("no user with email {email}"))?;
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                diesel::update(users::table.find(id))
                    .set(users::password_hash.eq(Some(hash)))
                    .execute(conn)?;
                diesel::delete(
                    greenhouse_tracker::schema::sessions::table
                        .filter(greenhouse_tracker::schema::sessions::user_id.eq(id)),
                )
                .execute(conn)
            })?;
            println!("Password for {email} updated; their existing sessions were logged out.");
            Ok(())
        }
        Some("run-schedule") => {
            // For cron jobs; the server also does this by itself.
            let state = AppState::new(config)?;
            let made = greenhouse_tracker::schedule::run_due(&state, greenhouse_tracker::schedule::today())
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if made.is_empty() {
                println!("Nothing is due.");
            }
            for g in made {
                println!("Created request #{}: {}", g.issue_id, g.title);
            }
            Ok(())
        }
        Some("test-email") => {
            let to = args.get(1).ok_or_else(|| anyhow::anyhow!("usage: test-email <address>"))?;
            test_email(&config, to).await
        }
        Some(other) => anyhow::bail!(
            "unknown command {other:?}; try serve, migrate, make-admin, create-user, set-password, run-schedule, test-email"
        ),
    }
}

async fn serve(config: Config) -> anyhow::Result<()> {
    let bind = config.bind_addr.clone();
    let providers: Vec<_> = config.oauth_providers.iter().map(|p| p.slug()).collect();
    let state = AppState::new(config)?;
    tracing::info!("public address (BASE_URL): {}", state.config.base_url);
    if state.config.base_url.contains("localhost") || state.config.base_url.contains("127.0.0.1") {
        tracing::warn!(
            "BASE_URL is {}: links in emails and OAuth redirects will only work on this machine. \
             Set BASE_URL in .env to the address people use, e.g. https://tracker.example.com",
            state.config.base_url
        );
    }
    tracing::info!("email: {}", state.mailer.describe());
    tracing::info!(
        "OAuth providers enabled: {}",
        if providers.is_empty() { "none".to_string() } else { providers.join(", ") }
    );
    greenhouse_tracker::schedule::spawn(state.clone());
    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("shut down cleanly");
    Ok(())
}

/// How long in-flight requests get to finish after a shutdown signal.
const SHUTDOWN_GRACE_SECS: u64 = 30;

/// Resolves on Ctrl-C (SIGINT) or SIGTERM, which is what `systemctl stop`,
/// `docker stop` and `kill <pid>` send. The server then stops accepting
/// connections and lets requests in progress finish. If they have not
/// finished after SHUTDOWN_GRACE_SECS, the process exits anyway.
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::warn!("cannot listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    let which = tokio::select! {
        _ = ctrl_c => "Ctrl-C",
        _ = terminate => "SIGTERM",
    };
    tracing::info!(
        "{which} received: finishing requests in progress (up to {SHUTDOWN_GRACE_SECS}s), then exiting"
    );
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(SHUTDOWN_GRACE_SECS)).await;
        tracing::warn!("requests still running after {SHUTDOWN_GRACE_SECS}s; exiting anyway");
        std::process::exit(1);
    });
}

/// Check the SMTP settings step by step and send one test email.
async fn test_email(config: &Config, to: &str) -> anyhow::Result<()> {
    use greenhouse_tracker::{config::MailConfig, mailer::{Mailer, OutgoingEmail}};

    if let MailConfig::Smtp { password, .. } = &config.mail {
        match password {
            Some(p) => println!(
                "SMTP_PASSWORD: {} characters (starts {:?}, ends {:?})",
                p.chars().count(),
                p.chars().next().unwrap_or(' '),
                p.chars().last().unwrap_or(' ')
            ),
            None => println!("SMTP_PASSWORD: not set"),
        }
    }
    let mailer = Mailer::from_config(&config.mail)?;
    println!("Email settings: {}", mailer.describe());
    println!("Links in emails will start with BASE_URL: {}", config.base_url);
    if !mailer.delivers() {
        println!("Set SMTP_HOST (and the other SMTP_* values) in .env to send real email.");
        return Ok(());
    }
    print!("Connecting and logging in… ");
    use std::io::Write;
    std::io::stdout().flush().ok();
    match mailer.test_connection().await {
        Ok(()) => println!("ok"),
        Err(e) => {
            println!("FAILED\n  {e}");
            std::process::exit(1);
        }
    }
    print!("Sending a test email to {to}… ");
    std::io::stdout().flush().ok();
    let result = mailer
        .send(OutgoingEmail {
            to: to.to_string(),
            subject: "Greenhouse Maintenance test email".into(),
            text: "If you can read this, outgoing email works.".into(),
            html: "<p>If you can read this, outgoing email works.</p>".into(),
        })
        .await;
    match result {
        Ok(()) => {
            println!("sent. Check the inbox (and spam folder).");
            Ok(())
        }
        Err(e) => {
            println!("FAILED\n  {e}");
            std::process::exit(1);
        }
    }
}
