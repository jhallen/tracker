//! Outgoing email. Used for address verification now and intended for
//! status-update notifications later (see THEORY_OF_OPERATION.md §16).

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, MultiPart},
    transport::smtp::authentication::Credentials,
};

use crate::config::MailConfig;

/// A rendered email ready to send.
#[derive(Clone, Debug)]
pub struct OutgoingEmail {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

#[derive(Clone)]
pub enum Mailer {
    Smtp {
        transport: AsyncSmtpTransport<Tokio1Executor>,
        from: Mailbox,
        /// Human-readable settings (no password) for logs and errors.
        summary: String,
        timeout_secs: u64,
    },
    Log,
    Memory(Arc<Mutex<Vec<OutgoingEmail>>>),
}

impl Mailer {
    pub fn from_config(cfg: &MailConfig) -> anyhow::Result<Self> {
        Ok(match cfg {
            MailConfig::Log => Mailer::Log,
            MailConfig::Memory => Mailer::Memory(Arc::default()),
            MailConfig::Smtp { host, port, security, username, password, from, timeout_secs } => {
                let mut builder = match security.as_str() {
                    "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(host)?,
                    "none" => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
                    "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)?,
                    other => anyhow::bail!("SMTP_SECURITY must be starttls, tls or none (got {other:?})"),
                };
                if let Some(p) = port {
                    builder = builder.port(*p);
                }
                let effective_port = port.unwrap_or(match security.as_str() {
                    "tls" => 465,
                    "none" => 25,
                    _ => 587,
                });
                match (security.as_str(), effective_port) {
                    ("starttls", 465) => tracing::warn!(
                        "SMTP_PORT=465 normally needs SMTP_SECURITY=tls (implicit TLS); with starttls the connection will hang"
                    ),
                    ("tls", 587) | ("tls", 25) => tracing::warn!(
                        "SMTP_PORT={effective_port} normally needs SMTP_SECURITY=starttls; with tls the connection will fail"
                    ),
                    _ => {}
                }
                builder = builder.timeout(Some(Duration::from_secs(*timeout_secs)));
                if let (Some(u), Some(p)) = (username, password) {
                    builder = builder.credentials(Credentials::new(u.clone(), p.clone()));
                }
                let from: Mailbox = from
                    .parse()
                    .map_err(|e| anyhow::anyhow!("MAIL_FROM {from:?} is not a valid address: {e}"))?;
                let summary = format!(
                    "{host}:{effective_port} ({security}), user {}, from {from}",
                    username.as_deref().unwrap_or("<none>")
                );
                Mailer::Smtp { transport: builder.build(), from, summary, timeout_secs: *timeout_secs }
            }
        })
    }

    /// True when emails actually leave the server.
    pub fn delivers(&self) -> bool {
        matches!(self, Mailer::Smtp { .. })
    }

    pub async fn send(&self, email: OutgoingEmail) -> Result<(), String> {
        match self {
            Mailer::Log => {
                tracing::info!(
                    "email (SMTP not configured, not sent)\n  To: {}\n  Subject: {}\n{}",
                    email.to,
                    email.subject,
                    email.text
                );
                Ok(())
            }
            Mailer::Memory(outbox) => {
                outbox.lock().unwrap().push(email);
                Ok(())
            }
            Mailer::Smtp { transport, from, summary, timeout_secs } => {
                let to: Mailbox = email.to.parse().map_err(|e| format!("bad recipient: {e}"))?;
                let msg = Message::builder()
                    .from(from.clone())
                    .to(to)
                    .subject(email.subject)
                    .multipart(MultiPart::alternative_plain_html(email.text, email.html))
                    .map_err(|e| e.to_string())?;
                // lettre's own timeout does not cover every stage (a server
                // that accepts the connection but never sends its greeting
                // hangs forever), so enforce a hard limit here as well.
                let result = match tokio::time::timeout(Duration::from_secs(*timeout_secs), transport.send(msg)).await {
                    Ok(r) => r.map(|_| ()).map_err(|e| explain_smtp_error(&e, *timeout_secs)),
                    Err(_) => Err(timeout_message(*timeout_secs)),
                };
                if let Err(msg) = &result {
                    tracing::error!("SMTP send via {summary} failed: {msg}");
                }
                result
            }
        }
    }

    /// One line describing where email goes (for logs and `test-email`).
    pub fn describe(&self) -> String {
        match self {
            Mailer::Smtp { summary, .. } => format!("SMTP {summary}"),
            Mailer::Log => "not configured (SMTP_HOST unset): emails are written to the log".into(),
            Mailer::Memory(_) => "in-memory (tests)".into(),
        }
    }

    /// Connect and authenticate without sending anything.
    pub async fn test_connection(&self) -> Result<(), String> {
        match self {
            Mailer::Smtp { transport, timeout_secs, .. } => {
                match tokio::time::timeout(Duration::from_secs(*timeout_secs), transport.test_connection()).await {
                    Ok(Ok(true)) => Ok(()),
                    Ok(Ok(false)) => Err("the server did not accept the connection".into()),
                    Ok(Err(e)) => Err(explain_smtp_error(&e, *timeout_secs)),
                    Err(_) => Err(timeout_message(*timeout_secs)),
                }
            }
            _ => Ok(()),
        }
    }

    /// Emails captured by the in-memory mailer (tests).
    pub fn sent(&self) -> Vec<OutgoingEmail> {
        match self {
            Mailer::Memory(outbox) => outbox.lock().unwrap().clone(),
            _ => Vec::new(),
        }
    }
}

/// Turn a lettre error into a message that says what to check.
fn explain_smtp_error(e: &lettre::transport::smtp::Error, timeout_secs: u64) -> String {
    let base = e.to_string();
    if e.is_timeout() || base.to_lowercase().contains("timed out") {
        return timeout_message(timeout_secs);
    }
    let hint = if false {
        String::new()
    } else if e.is_permanent() && (base.contains("535") || base.contains("534") || base.to_lowercase().contains("auth")) {
        "the server rejected the username or password. Check SMTP_USERNAME / SMTP_PASSWORD (Gmail and \
         Microsoft 365 need an app password). If the password contains $, #, a backslash, a quote or a \
         space, put it in single quotes in .env, e.g. SMTP_PASSWORD='p$ss#word'."
            .to_string()
    } else if base.to_lowercase().contains("certificate") || base.to_lowercase().contains("tls") || base.to_lowercase().contains("handshake") {
        "TLS failed. Check that SMTP_SECURITY matches the port (465 = tls, 587 = starttls) and that \
         SMTP_HOST is the name on the server's certificate."
            .to_string()
    } else if base.to_lowercase().contains("connection refused") || base.to_lowercase().contains("resolve") || base.to_lowercase().contains("lookup") {
        "could not connect. Check SMTP_HOST and SMTP_PORT.".to_string()
    } else {
        String::new()
    };
    if hint.is_empty() { base } else { format!("{base} — {hint}") }
}

fn timeout_message(timeout_secs: u64) -> String {
    format!(
        "no answer from the mail server within {timeout_secs}s. Check SMTP_HOST and SMTP_PORT, and that \
         SMTP_SECURITY matches the port (465 = tls, 587 = starttls). Some hosting providers block \
         outgoing SMTP ports (25, 465, 587); try the other port or ask the provider."
    )
}
