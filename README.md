# Greenhouse Maintenance Tracker

A mobile-friendly web app for reporting and tracking greenhouse maintenance
requests (broken pumps, misters, vents, heaters, lights…). It is written in Rust
(Axum + Askama + Diesel) and uses SQLite by default.

* Your email address is your username, and you choose a separate display
  name that other people see. New accounts get an email with a link to
  confirm the address. A **Resend** button and a verified / not-verified
  badge are on the profile page, and nothing requires a verified address.
* Sign up with email and password, or with Google, Microsoft, GitHub, GitLab,
  Facebook, Discord, or any OpenID Connect provider.
* The dashboard shows the requests you submitted, the requests assigned to you,
  and the requests nobody has taken yet.
* Each request has a rich-text description, a submission timestamp, a priority,
  a location, a state (`unassigned`, `assigned`, `open` or `closed`), a
  submitter and an assignee.
* Each request has a conversation where the submitter and the assignee post
  questions and responses, with photos if needed.
* On a phone you can take photos with the camera and scan the barcode or QR
  code on a piece of equipment.
* A **maintenance schedule** (menu: Schedule) lists periodic jobs, such as
  "Calibrate pH sensors every month". On each job's date the app creates a
  request for it and moves the date forward. Anyone can add, edit or
  remove jobs.
* Anyone can tick **"Email me about every request that has no assignee"**
  on their profile. They are then told about each new unassigned request
  (typed in or from the maintenance schedule) and each request whose
  assignee is removed.
* Whenever a request changes, its submitter, its assignee and its
  **interested parties** get an email. The email contains a summary, the
  text of any new message, and a link to the request. Anyone can press
  **Watch** on a request to become an interested party, and **Stop
  watching** to leave.

For an explanation of how the code works, see
[`docs/THEORY_OF_OPERATION.md`](docs/THEORY_OF_OPERATION.md).

---

## Initial setup

### 1. Prerequisites

| Tool | Why | Install |
|---|---|---|
| Rust 1.85+ (edition 2024) | builds the server | <https://rustup.rs> |
| C compiler (`cc`/`gcc`/`clang`) | builds the bundled SQLite | `apt install build-essential` / Xcode CLT |
| Diesel CLI *(optional, recommended)* | creates and migrates the database | installed by `scripts/setup.sh` |

You do not need a system SQLite library, because SQLite is compiled into the
binary.

### 2. One-command setup

```bash
git clone <this repo> tracker
```

```bash
cd tracker
```

```bash
./scripts/setup.sh
```

The setup script does four things:

1. Installs `diesel_cli` (SQLite only) if it is missing.
2. Copies `.env.example` to `.env`.
3. Runs `scripts/init_db.sh`, which creates `greenhouse.db` and applies all
   migrations.
4. Builds a release binary.

### 3. Run

```bash
cargo run --release
```

Open <http://localhost:8080> and **register**. **The first account created
becomes the administrator.** Administrators can grant or revoke admin rights to
other accounts on the *Users* page. You can also do it from the command line:

```bash
cargo run --release -- make-admin someone@example.com
```

### 4. Use it from phones (HTTPS)

Browsers only allow camera access from a page served over **HTTPS** (or from
`localhost`), and live barcode scanning needs the camera. Taking photos still
works over plain HTTP, through the file picker. For phones, use one of these:

* Put the app behind a reverse proxy that terminates TLS, such as Caddy,
  nginx or Traefik. With Caddy this is one line:
  `tracker.example.com { reverse_proxy localhost:8080 }`.
* For a quick test on your LAN, use a tunnel such as `cloudflared tunnel --url
  http://localhost:8080` or `tailscale serve 8080`.

Set `BASE_URL` in `.env` to the public `https://…` address. OAuth redirect URIs
are built from it, and session cookies get the `Secure` flag when it starts
with `https://`.

You can add the site to a phone's home screen. It ships a web-app manifest,
so it opens full-screen like an app.

---

## Configuration (`.env`)

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL` | `greenhouse.db` | SQLite file path |
| `BIND_ADDR` | `0.0.0.0:8080` | listen address |
| `BASE_URL` | `http://localhost:8080` | public URL (OAuth redirects, secure cookies) |
| `UPLOAD_DIR` | `uploads` | where photos are stored |
| `MAX_UPLOAD_MB` / `MAX_REQUEST_MB` | `15` / `60` | size limit per photo / per form post |
| `SESSION_HOURS` | `336` | how long a login lasts (default 14 days) |
| `ALLOW_REGISTRATION` | `true` | allow self sign-up (password and OAuth) |
| `AUTO_MIGRATE` | `true` | apply pending migrations when the server starts |
| `STATIC_DIR` | `<crate>/static` | location of CSS/JS (set this when deploying the binary elsewhere) |
| `SMTP_HOST`, `SMTP_PORT`, `SMTP_SECURITY`, `SMTP_USERNAME`, `SMTP_PASSWORD`, `MAIL_FROM`, `SMTP_TIMEOUT_SECS` | unset / 15 s | outgoing email; see *Email* below |
| `RUST_LOG` | `greenhouse_tracker=info,tower_http=info` | log filter |

## Email (address verification)

When someone signs up, the app emails them a link of the form
`<BASE_URL>/verify-email?token=…`:
- **The link:** clicking it marks the address verified. It works once,
  expires after 48 hours, and works whether or not that browser is logged in.
- **Status:** the profile page shows **✓ Verified** or **Not verified**, the
  dashboard shows a reminder banner, and admins see a *Verified* column on
  the Users page.
- **Resend:** an unverified user can press **Resend verification email**,
  at most once a minute.
- **Nothing is blocked:** an unverified user can do everything except
  (later) receive email notifications.
- **OAuth sign-ups:** accounts created through Google, GitHub, Facebook and
  other providers that confirm the address are marked verified
  automatically, with no email.

Set the `SMTP_*` and `MAIL_FROM` variables in `.env` to send real email.
Any SMTP service works: Gmail or Google Workspace with an app password,
Microsoft 365, Amazon SES, Postmark, Mailgun, SendGrid, or your own server.
For example:

```
SMTP_HOST=smtp.gmail.com
SMTP_PORT=587
SMTP_SECURITY=starttls
SMTP_USERNAME=greenhouse@yourdomain.com
SMTP_PASSWORD=<app password>
MAIL_FROM="Greenhouse Maintenance <greenhouse@yourdomain.com>"
```

### Checking the email settings

Run this on the server (from the directory containing `.env`):

```bash
cargo run --release -- test-email you@example.com
```

It prints the settings it read (the password only as a length and its first
and last characters), connects and logs in to the mail server, then sends a
test message. If a step fails, it says what to check. The server's startup
log also has an `email: SMTP host:port (security) …` line.

Common problems:

| Symptom | Cause | Fix |
|---|---|---|
| "no answer from the mail server within 15s" (formerly a *gateway timeout*) | `SMTP_SECURITY` doesn't match the port, or the hosting provider blocks outgoing SMTP | Use 465 with `tls`, or 587 with `starttls`. Leaving `SMTP_SECURITY` empty picks the right one from the port. Many cloud hosts block ports 25, 465 and 587; use your mail provider's alternative port (e.g. 2525) or an HTTP-based service |
| "rejected the username or password" | Wrong password, or the password was altered by `.env` parsing | Gmail and Microsoft 365 need an *app password*. Put passwords in **single quotes** if they contain `$`, `#`, spaces, quotes or `\` |
| Server exits with "Error in .env" | A value with a space (or another special character) isn't quoted | Quote it as shown in the message |

**Quoting in `.env`:** use single quotes for any value containing a space,
`$`, `#`, a quote or a backslash, for example
`SMTP_PASSWORD='Gr33n$house #1'`. Without quotes (and also inside double
quotes), `$name` is replaced by the value of another variable, so
`Gr33n$house` silently becomes `Gr33n`. Plain values such as host names,
ports and simple usernames need no quotes.

**Without SMTP the app still works.** Each email is written to the server log
instead of being sent, including the verification link, which you can copy
from the log during development. For local testing with a real inbox UI, run
[Mailpit](https://mailpit.axllent.org/) and set `SMTP_HOST=localhost`,
`SMTP_PORT=1025` and `SMTP_SECURITY=none`. Mailpit shows its inbox at
http://localhost:8025.

**Set `BASE_URL`** to the address people actually use, for example
`BASE_URL=https://tracker.example.com`. The emailed links are built from
it. If it is left at the default `http://localhost:8080`, the links only
work on the server itself. The server logs a warning at startup when
`BASE_URL` still points at localhost. After changing it, restart the server
and use **Resend** to get a link with the new address.

## Emails about requests with no assignee

The **Email notifications** section of the profile page has two
independent checkboxes:

| Checkbox | Default | Emails |
|---|---|---|
| Email me when a request I submitted, am assigned to, or am watching is updated | on | Updates on your own, assigned and watched requests |
| Email me about every request that has no assignee | off | Every request that needs someone to take it |

The second box is for whoever hands out work. When it's ticked, you get
an email when:
- someone submits a request without choosing an assignee;
- the maintenance schedule creates a request (these never have an
  assignee);
- a request's assignee is removed while it is still open. Closing a
  request is not an alert.

The email has the description and a link, so you can assign the request
or take it.

You're never emailed about a change you made yourself. Scheduled requests
are the exception, because the server made them, so the person who set up
the schedule item hears too. Emails go only to verified addresses. Anyone
involved in a request gets a single email, not one per checkbox. Admins
can see who has the alerts on in the Users page.

## Maintenance schedule

Open **Schedule** in the menu. The table lists each periodic job with its
name, description, next date, period and the last request it created. Any
logged-in user can add, edit or remove jobs. On a phone, each row is shown
as a card.

| Field | Meaning |
|---|---|
| Name | The title of each request the job creates |
| Description | The body of each request (rich text) |
| Next request on | The date the next request is created |
| Then every (months) | How far to move the date forward each time (1 to 120) |

On the job's date, the server creates a request and moves **Next request
on** forward by the period. The request is **unassigned** and at **normal**
priority. Its submitter is the person who added the job, and its page
links back to the job.
* **When the server checks.** It checks at startup and every 10 minutes.
  It also checks right after anyone saves the table, so choosing today (or
  an earlier date) creates the request immediately.
* **End-of-month dates.** A job on the 31st runs on the last day of
  shorter months, and goes back to the 31st when the month has one.
* **Missed dates.** If the server was off when a date passed, you get one
  request, not one per missed period, and the next date jumps to the
  first one after today.
* **Removing a job.** Requests it already created are kept.
* **Time zone.** Dates follow the server's local time zone. Set `TZ`, for
  example `TZ=America/New_York` in the systemd unit or the environment, if
  the server isn't in your time zone.

If you'd rather drive this from cron, `greenhouse-tracker run-schedule`
does a single check and prints what it created. The server's own check
makes this optional.

## Update emails and interested parties

Each request page has an **Interested parties** box listing who follows
the request. Any logged-in user can press **🔔 Watch** to join the list or
**🔕 Stop watching** to leave it. Requests you watch appear under
**Watching** on your dashboard, and in the "Watching" filter of the
request list.

Whenever a request changes, the app emails:
- the submitter,
- the assignee,
- the interested parties,
- the previous assignee, when the request has just been reassigned away
  from them.

A change means:
- a new question, response or note;
- a change of state, assignee or priority;
- someone pressing **I'll take this**;
- a new request created with an assignee (the assignee is told).

The email contains:
- a summary of the change ("Bob changed state from open to closed.");
- the full text of any new message;
- the current state, assignee and priority;
- a link to the request.

When the person opening the link isn't logged in, they log in (with a
password, Google, and so on) and go straight to the request. A link to a
message scrolls to that message and highlights it.

The person who made the change isn't emailed about it, and emails go only to
**verified** addresses. Anyone can turn update emails off under **Email
notifications** on their profile page. An administrator who posts on a
request they aren't involved in becomes an interested party automatically.

Emails are sent in the background, so a slow mail server never slows the
page down. Without SMTP configured, the emails are written to the server
log.

## Forgotten passwords

The login page has a **Forgot your password?** link. It works like this:
1. The user enters their email address.
2. If the account exists **and its email address is verified**, the app
   emails a link to choose a new password.
3. The link works **once** and **expires after 10 minutes**. At most one
   link is sent per minute.
4. Choosing a new password logs the user in and logs out every other
   device.

The page shows the same "check your email" message whether or not the
address has an account, so it can't be used to discover who is
registered.

An administrator can set the password of a user whose address was never
verified on the server:

```bash
cargo run --release -- set-password someone@example.com
```

It prompts for the new password.

## Sign-in providers (OAuth)

**The login page shows no "Log in with …" buttons until you configure at
least one provider.** Each provider's button appears once you set its
`*_CLIENT_ID` **and** `*_CLIENT_SECRET` in `.env` and restart the server. The
startup log line `OAuth providers enabled: …` shows which providers are
active. Register this redirect URI in the provider's console:

```
<BASE_URL>/auth/<provider>/callback
```

| Provider | `<provider>` | Env prefix | Where to create credentials | Notes |
|---|---|---|---|---|
| Google | `google` | `GOOGLE_` | Google Cloud Console → APIs & Services → Credentials → OAuth client ID (Web) | |
| Microsoft (Outlook, Microsoft 365, Entra ID) | `microsoft` | `MICROSOFT_` | Microsoft Entra admin center → App registrations | `MICROSOFT_TENANT` = `common` (default), `organizations`, `consumers` or a tenant id |
| GitHub | `github` | `GITHUB_` | GitHub → Settings → Developer settings → OAuth Apps | uses the primary *verified* email |
| GitLab (gitlab.com or self-hosted) | `gitlab` | `GITLAB_` | GitLab → Preferences → Applications (scopes `openid email profile`) | `GITLAB_BASE_URL` for self-hosted |
| Facebook | `facebook` | `FACEBOOK_` | developers.facebook.com → My Apps → Facebook Login | needs the `email` permission |
| Discord | `discord` | `DISCORD_` | discord.com/developers/applications → OAuth2 | |
| Any OpenID Connect provider (Okta, Auth0, Keycloak, Authentik, Zitadel, Azure AD B2C, …) | `oidc` | `OIDC_` | your identity provider | also set `OIDC_AUTH_URL`, `OIDC_TOKEN_URL`, `OIDC_USERINFO_URL`, `OIDC_DISPLAY_NAME` |

### Example: enabling "Log in with Google"

1. Go to <https://console.cloud.google.com/>, create (or pick) a project,
   then open **APIs & Services → OAuth consent screen**. Choose
   *External* (or *Internal* for a Google Workspace organisation), fill in
   the app name and support email, and add the scopes `openid`, `email` and
   `profile`.
2. Open **APIs & Services → Credentials → Create credentials → OAuth client
   ID → Web application**. Under **Authorised redirect URIs**, add
   `<BASE_URL>/auth/google/callback`, for example
   `https://tracker.example.com/auth/google/callback`. Google accepts
   `http://` only for `localhost`.
3. Copy the client ID and client secret into `.env`:
   ```
   GOOGLE_CLIENT_ID=1234-abc.apps.googleusercontent.com
   GOOGLE_CLIENT_SECRET=GOCSPX-...
   ```
4. Restart the server. The login and sign-up pages now show **Log in with
   Google** and **Sign up with Google**.

While the consent screen is in *Testing* mode, only the test users you list
there can sign in. Publish the app to open it to everyone.

Any provider's scopes can be overridden with `<PREFIX>_SCOPES`, and its button
label with `<PREFIX>_DISPLAY_NAME`.

*Sign in with Apple* is not built in. It needs a JWT client secret signed with
an Apple private key and a `form_post` callback. See the theory-of-operation
doc for where to add it.

**Account linking.** Signing in with a provider for the first time creates a new
account. If that email address already has a password account, the sign-in is
refused rather than linked automatically. Instead, the user logs in with the
password and clicks **Link** on the *Profile* page.

---

## Database scripts

| Command | What it does |
|---|---|
| `scripts/init_db.sh` | Creates the database if missing and applies all migrations |
| `scripts/init_db.sh --reset` | **Deletes** the database and uploads, then recreates them |
| `scripts/migrate.sh run` | Backs up the database, then applies pending migrations |
| `scripts/migrate.sh status` | Lists migrations and whether each one is applied |
| `scripts/migrate.sh revert` / `redo` | Rolls back the latest migration (`redo` re-applies it) |
| `scripts/migrate.sh new add_due_date` | Creates `migrations/<timestamp>_add_due_date/{up,down}.sql` |
| `scripts/migrate.sh schema` | Regenerates `src/schema.rs` from the database |
| `scripts/migrate.sh backup` | Copies the database to `backups/` |
| `greenhouse-tracker migrate` | Applies migrations using the copy embedded in the binary (no Diesel CLI needed on servers) |

The workflow for a schema change is: `migrate.sh new <name>`, then write
`up.sql` and `down.sql`, then `migrate.sh run` (which also updates
`src/schema.rs`), then update `src/models.rs`, then `migrate.sh redo` to test the
rollback.

## Other commands

```bash
cargo test
```

```bash
cargo run -- create-user tech@example.com "Pat Tech"
```

```bash
cargo run -- test-email you@example.com
```

```bash
cargo run -- set-password someone@example.com
```

```bash
cargo run -- run-schedule
```

`cargo test` runs the end-to-end tests: registration, issues, conversation,
photos and OAuth against a mock provider. `create-user` creates a password
account and reads the password from stdin. `test-email` checks the SMTP
settings and sends a test message. `set-password` sets a user's password
(prompted on stdin) and logs out their sessions.

## Deploying

```bash
cargo build --release
```

Copy these to the server, for example into `/opt/greenhouse-tracker/`:
- `target/release/greenhouse-tracker`
- the `static/` directory
- a `.env`

Templates and migrations are compiled into the binary. To back up, copy the
SQLite file (use `sqlite3 db ".backup file"` while the server is running)
and the `uploads/` directory.

### Running as a service (start, stop, restart)

`deploy/greenhouse-tracker.service` is a ready-made systemd unit. Edit the
user and paths in it, then:

```bash
sudo cp deploy/greenhouse-tracker.service /etc/systemd/system/
```

```bash
sudo systemctl daemon-reload
```

```bash
sudo systemctl enable --now greenhouse-tracker
```

`enable --now` starts the service and also starts it at every boot. After
that:

| Task | Command |
|---|---|
| Stop | `sudo systemctl stop greenhouse-tracker` |
| Start | `sudo systemctl start greenhouse-tracker` |
| Restart (after editing `.env` or upgrading the binary) | `sudo systemctl restart greenhouse-tracker` |
| Status | `systemctl status greenhouse-tracker` |
| Follow the log | `journalctl -u greenhouse-tracker -f` |

### Shutting down

The server shuts down cleanly on **Ctrl-C** (when running in a terminal)
and on **SIGTERM**, which is what `systemctl stop`, `docker stop` and
`kill <pid>` send. On either signal it stops accepting new connections,
lets requests in progress finish (up to 30 seconds), logs
`shut down cleanly` and exits. Avoid `kill -9`. Even that won't corrupt the
SQLite database, but it cuts off any upload or email in progress.

## Third-party code

`static/vendor/zxing-library.min.js` is
[ZXing for JavaScript](https://github.com/zxing-js/library) 0.21.3, under the
Apache-2.0 license (`static/vendor/ZXING-LICENSE`). Browsers without a native
`BarcodeDetector`, such as iOS Safari and Firefox, use it for barcode scanning.
