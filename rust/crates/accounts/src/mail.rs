//! Sending mail: the letters (src/auth/email.ts and the test mail of src/routes/admin/settings.ts)
//! and a small SMTP client (RFC 5321) over rustls.
//!
//! - Port 465 speaks TLS from the start; every other port should offer STARTTLS. A server that does not
//!   gets a letter only when it is on this machine or a private network and no user or password is set
//!   (a relay at home), with a log line each time. A sign-in never goes out unencrypted. Certificates
//!   are checked (http_out.rs).
//! - After STARTTLS nothing said before it counts: what the server offers is asked again, and bytes
//!   it sent ahead of the handshake end the conversation.
//! - A name or an address can add no header, no recipient and no command: control characters become
//!   spaces, a name that is not plain ASCII is an encoded word (RFC 2047), an address must be one
//!   plain address, and no command with a line break in it is sent. Bodies are quoted-printable, with
//!   lines that begin with a dot stuffed. In HTML, names are escaped.
//! - Each step and the whole conversation have a time limit, a reply a size limit.
//! - A password or a reset link is in no log line, error or Debug output: `Config` and `Letter` have
//!   no Debug, and a server's reply that repeats a piece of either is left out.

use crate::auth::random_uuid;
use crate::crypto::base64;
use crate::settings::{Settings, js_trim};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Semaphore;

/// Letters waiting or being sent, and those being sent. Past the first, a letter is dropped (and
/// logged): asking for letters must not fill the memory.
static ROOM: Semaphore = Semaphore::const_new(100);
static SENDING: Semaphore = Semaphore::const_new(4);

/// A mail server's whole reply.
const MAX_REPLY: usize = 16 * 1024;
/// A name in a letter, an address in one, and a server's words in an error, in characters.
const MAX_NAME: usize = 60;
const MAX_ADDRESS: usize = 100;
const MAX_SHOWN: usize = 200;
/// Connecting to one of a server's addresses, and how many of them are tried.
const ADDRESS_WITHIN: Duration = Duration::from_secs(5);
const MAX_ADDRESSES: usize = 6;

/// Admin › Settings › Email.
pub struct Config {
    host: String,
    port: u16,
    user: String,
    password: String,
    /// "Sender"; empty: `"Portalcast" <user>`.
    from: String,
}

impl Config {
    /// None: mail is off (no server, or a user without a password or the reverse).
    pub fn from(settings: &Settings) -> Option<Config> {
        let text = |key: &str| settings.text(key).to_string();
        let port = settings.number("smtpPort");
        let config = Config {
            host: js_trim(settings.text("smtpHost")).to_string(),
            port: if (1.0..=65535.0).contains(&port) {
                port as u16
            } else {
                587
            },
            user: text("smtpUser"),
            password: text("smtpPass"),
            from: text("smtpFrom"),
        };
        let is_set =
            !config.host.is_empty() && config.user.is_empty() == config.password.is_empty();
        is_set.then_some(config)
    }

    fn has_sign_in(&self) -> bool {
        !self.user.is_empty() || !self.password.is_empty()
    }
}

/// A letter to one address.
pub struct Letter {
    /// What it is, for the log.
    what: &'static str,
    to: String,
    subject: String,
    text: String,
    html: Option<String>,
    /// What a log line must never show (the reset token).
    secret: Option<String>,
}

/// Somebody signed up and waits for the admin. The setting may name several admins, with commas or
/// semicolons between them: one letter each.
pub fn approval_requests(admins: &str, name: &str, email: &str) -> Vec<Letter> {
    let admins = admins.split([',', ';']).map(js_trim);
    let letters: Vec<Letter> = admins
        .filter(|admin| !admin.is_empty())
        .map(|admin| {
            // `Name <a@b>` too; what is no address stays, and its letter fails with that reason.
            let to = mailbox(admin).map_or(admin.to_string(), |(_, address)| address);
            approval_request(to, name, email)
        })
        .collect();
    if letters.is_empty() {
        crate::log(
            json!({ "event": "mail_skipped", "mail": "approval request", "error": "no admin email is set" }),
        );
    }
    letters
}

fn approval_request(admin: String, name: &str, email: &str) -> Letter {
    let (name, email) = (given(name, MAX_NAME), given(email, MAX_ADDRESS));
    let (name_html, email_html) = (escaped(&name), escaped(&email));
    Letter {
        what: "approval request",
        to: admin,
        subject: format!("Approval Request: New User - {name}"),
        text: format!(
            "A new user has registered and is pending approval:\n\nName: {name}\nEmail: {email}\n\nPlease sign in to the Admin Panel and activate their profile."
        ),
        html: Some(format!(
            r##"<div style="font-family: sans-serif; padding: 20px; color: #333; max-width: 500px; border: 1px solid #e2e8f0; border-radius: 12px;">
      <h2 style="color: #4f46e5; margin-top: 0;">Access Request Pending</h2>
      <p>A new user has signed up and is waiting for your authorization:</p>
      <div style="background-color: #f8fafc; padding: 16px; border-radius: 8px; margin: 16px 0;">
        <p style="margin: 0 0 8px 0;"><strong>Name:</strong> {name_html}</p>
        <p style="margin: 0;"><strong>Email:</strong> {email_html}</p>
      </div>
      <p style="font-size: 14px; color: #64748b; line-height: 1.5;">
        Please log in to the portal as an administrator, go to <strong>Admin Panel -> Users</strong>, and toggle their status to <strong>Active</strong> to approve their access.
      </p>
    </div>"##
        )),
        secret: None,
    }
}

/// The admin let somebody in.
pub fn account_approved(name: &str, email: &str) -> Letter {
    let name = given(name, MAX_NAME);
    let name_html = escaped(&name);
    Letter {
        what: "account approved",
        to: email.to_string(),
        subject: "Portalcast - Your Account is Approved!".into(),
        text: format!(
            "Hello {name},\n\nGreat news! Your account request for Portalcast has been approved by the administrator.\n\nYou can now log in using your email or Google Sign-In to access the platform.\n\nEnjoy streaming!\n- Portalcast Team"
        ),
        html: Some(format!(
            r##"<div style="font-family: sans-serif; padding: 20px; color: #333; max-width: 500px; border: 1px solid #e2e8f0; border-radius: 12px;">
      <h2 style="color: #10b981; margin-top: 0;">Account Approved!</h2>
      <p>Hello {name_html},</p>
      <p>Great news! Your account request for <strong>Portalcast</strong> has been officially approved by the administrator.</p>
      <div style="background-color: #f8fafc; padding: 16px; border-radius: 8px; margin: 16px 0;">
        <p style="margin: 0; color: #334155;">
          You can now log in using your registered email credentials or via Google Sign-In to access the platform.
        </p>
      </div>
      <p style="font-size: 14px; color: #64748b; line-height: 1.5;">
        Get ready to explore the new visual theme and advanced playback engine. Your ultimate streaming experience starts here!
      </p>
      <p style="margin-top: 24px; font-size: 14px; font-weight: bold; color: #333;">
        Enjoy streaming,<br/>Portalcast Team
      </p>
    </div>"##
        )),
        secret: None,
    }
}

/// The link to a new password. No name: whoever made the account chose it, maybe with somebody else's
/// address. `origin`: the server's own address from its settings. Without one the
/// letter says where to put the rest, and names no address the request brought: anyone can write its
/// Host header, and the token would go there.
pub fn password_reset(email: &str, origin: Option<&str>, token: &str) -> Letter {
    let place = format!("/#/reset-password?token={token}");
    let (how, how_html, after_html) = match origin {
        Some(origin) => {
            let link = format!("{origin}{place}");
            let link_html = escaped(&link);
            (
                format!("Please use the following link to reset your password:\n\n{link}"),
                format!(
                    r##"<p>Click the button below to choose a new password. This link is valid for 1 hour:</p>
      <div style="text-align: center; margin: 24px 0;">
        <a href="{link_html}" style="background-color: #4f46e5; color: #fff; padding: 12px 24px; border-radius: 8px; text-decoration: none; font-weight: bold; display: inline-block;">Reset Password</a>
      </div>"##
                ),
                format!(
                    r##"If you're having trouble clicking the button, copy and paste the URL below into your web browser:<br/>
        <a href="{link_html}" style="color: #4f46e5;">{link_html}</a>"##
                ),
            )
        }
        None => (
            format!(
                "Please open Portalcast at the address you always use, and add this to the end of that address:\n\n{place}"
            ),
            "<p>Open Portalcast at the address you always use, and add the line below to the end of that address. It is valid for 1 hour:</p>".to_string(),
            escaped(&place),
        ),
    };
    Letter {
        what: "password reset",
        to: email.to_string(),
        subject: "Portalcast - Reset Your Password".into(),
        text: format!(
            "Hello,\n\nYou requested a password reset for your Portalcast account.\n\n{how}\n\nThis link will expire in 1 hour.\n\nIf you did not request this, you can safely ignore this email.\n\nBest regards,\nPortalcast Team"
        ),
        html: Some(format!(
            r##"<div style="font-family: sans-serif; padding: 20px; color: #333; max-width: 500px; border: 1px solid #e2e8f0; border-radius: 12px;">
      <h2 style="color: #4f46e5; margin-top: 0;">Reset Your Password</h2>
      <p>Hello,</p>
      <p>We received a request to reset the password for your account on <strong>Portalcast</strong>.</p>
      {how_html}
      <p style="font-size: 12px; color: #64748b; line-height: 1.5;">
        {after_html}
      </p>
      <hr style="border: 0; border-top: 1px solid #e2e8f0; margin: 24px 0;" />
      <p style="font-size: 12px; color: #64748b;">
        If you did not request this password reset, please ignore this email. Your password will remain unchanged.
      </p>
    </div>"##
        )),
        secret: Some(token.to_string()),
    }
}

/// What the owner has to do (owner_notices.rs), to each admin the settings name.
fn notices(settings: &Settings, subject: &str, text: &str) -> Vec<Letter> {
    let first = settings.text("adminEmail").split([',', ';']);
    let more = settings.list("adminEmails").iter().map(String::as_str);
    let mut to: Vec<String> = Vec::new();
    for admin in first.chain(more).map(js_trim).filter(|a| !a.is_empty()) {
        let address = mailbox(admin).map_or(admin.to_string(), |(_, address)| address);
        if !to.iter().any(|known| known.eq_ignore_ascii_case(&address)) {
            to.push(address);
        }
    }
    let letter = |to| Letter {
        what: "notice",
        to,
        subject: subject.into(),
        text: text.into(),
        html: None,
        secret: None,
    };
    to.into_iter().map(letter).collect()
}

/// Whether a notice can be sent at all: mail is set up, and an admin has an address.
pub fn has_owner(settings: &Settings) -> bool {
    Config::from(settings).is_some() && !notices(settings, "", "").is_empty()
}

/// Sends a notice and waits for it. Ok(false): mail is not set up, or no admin has an address. Ok(true): at least one
/// admin has it. Err: nobody has.
pub async fn tell_owner(settings: &Settings, subject: &str, text: &str) -> Result<bool, String> {
    let letters = notices(settings, subject, text);
    let Some(config) = Config::from(settings).filter(|_| !letters.is_empty()) else {
        return Ok(false);
    };
    let mut why = None;
    let mut is_told = false;
    for letter in &letters {
        match send(&config, letter).await {
            Ok(()) => is_told = true,
            Err(error) => why = Some(error.to_string()),
        }
    }
    match why {
        Some(why) if !is_told => Err(why),
        _ => Ok(true),
    }
}

/// Admin › Settings › "Send a test mail".
fn test_letter(to: &str) -> Letter {
    Letter {
        what: "test",
        to: js_trim(to).to_string(),
        subject: "PortalCast test email".into(),
        text: "Email from PortalCast works.".into(),
        html: None,
        secret: None,
    }
}

/// Sends a letter in the background: whoever asked waits for no mail server. Needs the runtime (a
/// blocking thread of it will do).
pub fn send_later(settings: &Settings, letter: Letter) {
    let what = letter.what;
    let log = move |event: &str, error: Option<&str>| {
        crate::log(json!({ "event": event, "mail": what, "error": error }));
    };
    let Some(config) = Config::from(settings) else {
        log("mail_skipped", Some("mail is not set up"));
        return;
    };
    let Ok(room) = ROOM.try_acquire() else {
        log("mail_dropped", Some("too many letters are waiting"));
        return;
    };
    tokio::spawn(async move {
        let _room = room;
        let Ok(_turn) = SENDING.acquire().await else {
            return;
        };
        match send(&config, &letter).await {
            Ok(()) => log("mail_sent", None),
            Err(error) => log("mail_failed", Some(&error.to_string())),
        }
    });
}

/// `POST /mail/send` on the control socket, for the letters Node still asks for:
/// `{kind: "test", to}` waits for the mail server -> `{ok: true}` or `{ok: false, error}`;
/// `{kind: "approved", name, email}` (to that person) and `{kind: "approval", name, email}` (to the
/// admin) are sent in the background -> `{ok: true}`. None: no such letter.
pub async fn control(message: &Value, settings: &Settings) -> Option<Value> {
    let text = |key: &str| message.get(key).and_then(Value::as_str);
    match text("kind")? {
        "test" => {
            let letter = test_letter(text("to")?);
            let sent = match Config::from(settings) {
                Some(config) => send(&config, &letter).await.map_err(|e| e.to_string()),
                None => {
                    Err("fill in the SMTP host, and the user and password together".to_string())
                }
            };
            return Some(match sent {
                Ok(()) => json!({ "ok": true }),
                Err(error) => json!({ "ok": false, "error": error }),
            });
        }
        "approved" => send_later(settings, account_approved(text("name")?, text("email")?)),
        "approval" => {
            let admins = settings.text("adminEmail");
            for letter in approval_requests(admins, text("name")?, text("email")?) {
                send_later(settings, letter);
            }
        }
        _ => return None,
    }
    Some(json!({ "ok": true }))
}

/// Why a letter was not sent. Nothing in it is secret.
#[derive(Debug, PartialEq)]
pub enum Failed {
    /// The sender or the recipient is not one plain address.
    Address(&'static str),
    Unreachable(String),
    /// The server offers no STARTTLS, and may not have the letter without.
    NoTls,
    Tls(String),
    /// It offers no sign-in this client knows (PLAIN, LOGIN).
    NoSignIn,
    /// What it refused, its code and its words.
    Refused(&'static str, u16, String),
    /// Not what a mail server says.
    Nonsense,
    Closed,
    Slow,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Address(whose) => write!(f, "the {whose} is not a valid email address"),
            Failed::Unreachable(why) => write!(f, "no connection to the mail server ({why})"),
            Failed::NoTls => f.write_str(
                "the mail server offers no encryption (STARTTLS) on this port; without it, mail only goes to a server on the home network that needs no user and password",
            ),
            Failed::Tls(why) => write!(f, "no secure connection to the mail server ({why})"),
            Failed::NoSignIn => {
                f.write_str("the mail server offers no password sign-in (PLAIN or LOGIN)")
            }
            Failed::Refused(what, code, text) => write!(f, "{what} refused: {code} {text}"),
            Failed::Nonsense => f.write_str("the answer was not one of a mail server"),
            Failed::Closed => f.write_str("the mail server ended the connection"),
            Failed::Slow => f.write_str("the mail server did not answer in time"),
        }
    }
}

struct Limits {
    /// Connecting, a TLS handshake, sending something, or one whole reply.
    step: Duration,
    /// The whole conversation.
    total: Duration,
}

/// Below the 60 s Node waits for a test mail.
const LIMITS: Limits = Limits {
    step: Duration::from_secs(20),
    total: Duration::from_secs(45),
};

/// Sends one letter; Ok once the mail server has taken it.
async fn send(config: &Config, letter: &Letter) -> Result<(), Failed> {
    let tls = crate::http_out::tls_config()
        .ok_or_else(|| Failed::Tls("this system has no root certificates".into()))?;
    send_with(config, letter, tls, &LIMITS).await
}

async fn send_with(
    config: &Config,
    letter: &Letter,
    tls: Arc<rustls::ClientConfig>,
    limits: &Limits,
) -> Result<(), Failed> {
    let message = compose(config, letter, std::time::SystemTime::now())?;
    let talk = conversation(config, letter, &message, tls, limits.step);
    tokio::time::timeout(limits.total, talk)
        .await
        .map_err(|_| Failed::Slow)?
}

async fn conversation(
    config: &Config,
    letter: &Letter,
    message: &Message,
    tls: Arc<rustls::ClientConfig>,
    step: Duration,
) -> Result<(), Failed> {
    let host = config.host.trim_start_matches('[').trim_end_matches(']');
    let found = within(step, tokio::net::lookup_host((host, config.port))).await?;
    let tcp = connected(in_order(found.collect())).await?;
    let _ = tcp.set_nodelay(true);
    // Where the connection leads, not what a name server says.
    let is_near = tcp
        .peer_addr()
        .is_ok_and(|peer| crate::private_address::is_not_public(peer.ip()));
    let plain: Box<dyn Wire> = Box::new(tcp);
    let (wire, later) = if config.port == 465 {
        (secured(plain, host, tls, step).await?, None)
    } else {
        let upgrade = Upgrade {
            host,
            tls,
            may_stay_plain: is_near && !config.has_sign_in(),
        };
        (plain, Some(upgrade))
    };
    after_connecting(config, letter, message, wire, later, step).await
}

/// IPv4 first: where IPv6 is set up but leads nowhere, its addresses only cost time.
fn in_order(mut addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addresses.sort_by_key(SocketAddr::is_ipv6);
    addresses.truncate(MAX_ADDRESSES);
    addresses
}

/// The first of these addresses that answers.
async fn connected(addresses: Vec<SocketAddr>) -> Result<tokio::net::TcpStream, Failed> {
    let mut failed = Failed::Unreachable("its name has no address".into());
    for address in addresses {
        match within(ADDRESS_WITHIN, tokio::net::TcpStream::connect(address)).await {
            Ok(tcp) => return Ok(tcp),
            Err(why) => failed = why,
        }
    }
    Err(failed)
}

/// How a connection that begins unencrypted goes on.
struct Upgrade<'a> {
    host: &'a str,
    tls: Arc<rustls::ClientConfig>,
    may_stay_plain: bool,
}

/// `starttls`: None when the connection is encrypted already.
async fn after_connecting(
    config: &Config,
    letter: &Letter,
    message: &Message,
    wire: Box<dyn Wire>,
    starttls: Option<Upgrade<'_>>,
    step: Duration,
) -> Result<(), Failed> {
    let mut talk = Talk {
        wire,
        held: Vec::new(),
        step,
        secrets: secrets(config, letter),
    };
    talk.heard("the connection was", &[220]).await?;
    let mut offers = talk.greet().await?;
    let mut is_encrypted = starttls.is_none();
    if let Some(upgrade) = starttls {
        if offers.iter().any(|offer| offer == "STARTTLS") {
            talk.ask("encryption was", "STARTTLS", &[220]).await?;
            // Whatever came along is not from inside the encrypted connection: somebody put it there.
            if !talk.held.is_empty() {
                return Err(Failed::Nonsense);
            }
            talk.wire = secured(talk.wire, upgrade.host, upgrade.tls, step).await?;
            offers = talk.greet().await?;
            is_encrypted = true;
        } else if upgrade.may_stay_plain {
            crate::log(json!({ "event": "mail_not_encrypted", "mail": letter.what }));
        } else {
            return Err(Failed::NoTls);
        }
    }
    if config.has_sign_in() {
        if !is_encrypted {
            return Err(Failed::NoTls);
        }
        talk.sign_in(config, &offers).await?;
    }
    let sender = format!("MAIL FROM:<{}>", message.from);
    talk.ask("the sender was", &sender, &[250]).await?;
    let recipient = format!("RCPT TO:<{}>", message.to);
    talk.ask("the recipient was", &recipient, &[250, 251])
        .await?;
    talk.ask("the message was", "DATA", &[354]).await?;
    talk.put(&stuffed(&message.data)).await?;
    talk.heard("the message was", &[250]).await?;
    // Taken: how the goodbye goes no longer matters.
    let goodbye = talk.ask("the goodbye was", "QUIT", &[221]);
    let _ = tokio::time::timeout(Duration::from_secs(2), goodbye).await;
    Ok(())
}

trait Wire: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Wire for T {}

/// The same connection, encrypted, its certificate checked against `host`.
async fn secured(
    plain: Box<dyn Wire>,
    host: &str,
    tls: Arc<rustls::ClientConfig>,
    step: Duration,
) -> Result<Box<dyn Wire>, Failed> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| Failed::Tls("the server's name cannot be checked".into()))?;
    let connector = tokio_rustls::TlsConnector::from(tls);
    Ok(Box::new(
        within(step, connector.connect(name, plain)).await?,
    ))
}

/// One step with the mail server, in time.
async fn within<T>(
    limit: Duration,
    step: impl Future<Output = std::io::Result<T>>,
) -> Result<T, Failed> {
    use std::io::ErrorKind;
    let error = match tokio::time::timeout(limit, step).await {
        Err(_) => return Err(Failed::Slow),
        Ok(Ok(done)) => return Ok(done),
        Ok(Err(error)) => error,
    };
    let inner = error.get_ref();
    if let Some(why) = inner.and_then(|inner| inner.downcast_ref::<rustls::Error>()) {
        return Err(Failed::Tls(why.to_string()));
    }
    Err(match error.kind() {
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe => Failed::Closed,
        _ => Failed::Unreachable(error.to_string()),
    })
}

/// A conversation under way.
struct Talk {
    wire: Box<dyn Wire>,
    /// Read, not yet part of a reply.
    held: Vec<u8>,
    step: Duration,
    /// What no error may show.
    secrets: Vec<String>,
}

/// A reply's lines: each one's code and words.
type Lines = Vec<(u16, String)>;

impl Talk {
    async fn put(&mut self, bytes: &[u8]) -> Result<(), Failed> {
        within(self.step, write(&mut self.wire, bytes)).await
    }

    /// The next reply, which must have one of these codes; `what` was refused otherwise.
    async fn heard(&mut self, what: &'static str, wanted: &[u16]) -> Result<Vec<String>, Failed> {
        let lines = within(self.step, read_reply(&mut self.wire, &mut self.held)).await?;
        let lines = lines.ok_or(Failed::Nonsense)?;
        let code = lines.first().map_or(0, |(code, _)| *code);
        if lines.iter().any(|(other, _)| *other != code) {
            return Err(Failed::Nonsense);
        }
        let lines: Vec<String> = lines.into_iter().map(|(_, words)| words).collect();
        if wanted.contains(&code) {
            return Ok(lines);
        }
        Err(Failed::Refused(what, code, self.fit_to_show(&lines)))
    }

    async fn ask(
        &mut self,
        what: &'static str,
        command: &str,
        wanted: &[u16],
    ) -> Result<Vec<String>, Failed> {
        // Checked where each command is made; whatever gets here, one command stays one.
        if command.contains(['\r', '\n', '\0']) {
            return Err(Failed::Nonsense);
        }
        self.put(format!("{command}\r\n").as_bytes()).await?;
        self.heard(what, wanted).await
    }

    /// Says hello; what the server offers, in capitals.
    async fn greet(&mut self) -> Result<Vec<String>, Failed> {
        // No name of this machine: the address literal clients without a public name use.
        let lines = self
            .ask("the greeting was", "EHLO [127.0.0.1]", &[250])
            .await?;
        let offers = lines.iter().skip(1);
        Ok(offers
            .map(|line| line.trim().to_ascii_uppercase())
            .collect())
    }

    /// Only called once the connection is encrypted.
    async fn sign_in(&mut self, config: &Config, offers: &[String]) -> Result<(), Failed> {
        const WHAT: &str = "the sign-in was";
        let ways: Vec<&str> = offers
            .iter()
            .filter_map(|offer| offer.strip_prefix("AUTH"))
            .flat_map(|ways| ways.split([' ', '=']))
            .collect();
        let (user, password) = (&config.user, &config.password);
        // PLAIN puts a zero byte between the two.
        let fits_plain = !user.contains('\0') && !password.contains('\0');
        if ways.contains(&"PLAIN") && fits_plain {
            let line = format!("AUTH PLAIN {}", plain_sign_in(config));
            self.ask(WHAT, &line, &[235]).await?;
        } else if ways.contains(&"LOGIN") {
            self.ask(WHAT, "AUTH LOGIN", &[334]).await?;
            self.ask(WHAT, &base64(user.as_bytes()), &[334]).await?;
            self.ask(WHAT, &base64(password.as_bytes()), &[235]).await?;
        } else {
            return Err(Failed::NoSignIn);
        }
        Ok(())
    }

    /// The server's words for an error, unless they repeat a piece of something secret.
    fn fit_to_show(&self, lines: &[String]) -> String {
        let text = lines.join(" ");
        if self.secrets.iter().any(|secret| repeats(&text, secret)) {
            return "(its words repeat something secret)".into();
        }
        text.chars().take(MAX_SHOWN).collect()
    }
}

async fn write(wire: &mut Box<dyn Wire>, bytes: &[u8]) -> std::io::Result<()> {
    wire.write_all(bytes).await?;
    wire.flush().await
}

/// The next whole reply; None for something else, or one without an end.
async fn read_reply(
    wire: &mut Box<dyn Wire>,
    held: &mut Vec<u8>,
) -> std::io::Result<Option<Lines>> {
    let mut lines = Lines::new();
    let mut size = 0;
    loop {
        while let Some(end) = held.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = held.drain(..=end).collect();
            size += line.len();
            let Some((code, is_last, words)) = reply_line(&line) else {
                return Ok(None);
            };
            lines.push((code, words));
            if is_last {
                return Ok(Some(lines));
            }
        }
        if size + held.len() > MAX_REPLY {
            return Ok(None);
        }
        let mut more = [0u8; 2048];
        match wire.read(&mut more).await? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => held.extend_from_slice(&more[..n]),
        }
    }
}

/// A reply's line: its code, whether it is the last, its words.
fn reply_line(line: &[u8]) -> Option<(u16, bool, String)> {
    let line = String::from_utf8_lossy(line);
    let line = line.trim_end_matches(['\r', '\n']);
    let code = line
        .get(..3)
        .filter(|c| c.bytes().all(|b| b.is_ascii_digit()))?;
    let is_last = match line.as_bytes().get(3) {
        None | Some(b' ') => true,
        Some(b'-') => false,
        Some(_) => return None,
    };
    let words = line.get(4..).unwrap_or("");
    Some((code.parse().ok()?, is_last, without_controls(words)))
}

fn plain_sign_in(config: &Config) -> String {
    base64(format!("\0{}\0{}", config.user, config.password).as_bytes())
}

/// Everything secret, in every form it goes out.
fn secrets(config: &Config, letter: &Letter) -> Vec<String> {
    let mut all = vec![
        config.password.clone(),
        base64(config.password.as_bytes()),
        plain_sign_in(config),
    ];
    all.extend(letter.secret.clone());
    all
}

/// Whether `text` has eight characters in a row of `secret` (all of a shorter one).
fn repeats(text: &str, secret: &str) -> bool {
    let (text, secret) = (text.as_bytes(), secret.as_bytes());
    let size = secret.len().min(8);
    size > 0
        && secret
            .windows(size)
            .any(|piece| text.windows(size).any(|t| t == piece))
}

/// A letter as it goes out.
struct Message {
    from: String,
    to: String,
    data: String,
}

fn compose(
    config: &Config,
    letter: &Letter,
    now: std::time::SystemTime,
) -> Result<Message, Failed> {
    let (name, from) = sender(config).ok_or(Failed::Address("sender"))?;
    if !is_address(&letter.to) {
        return Err(Failed::Address("recipient"));
    }
    let id_host = from.rsplit_once('@').map_or("localhost", |(_, host)| host);
    let from_header = if name.is_empty() {
        from.clone()
    } else {
        format!("{} <{from}>", header_name(&name))
    };
    let mut data = format!(
        "From: {from_header}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{}@{id_host}>\r\nMIME-Version: 1.0\r\nAuto-Submitted: auto-generated\r\n",
        letter.to,
        header_text(&letter.subject),
        // RFC 5322 wants the zone as a number.
        httpdate::fmt_http_date(now).replace("GMT", "+0000"),
        random_uuid(),
    );
    let part = |kind: &str, text: &str| {
        format!(
            "Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}\r\n",
            quoted_printable(text)
        )
    };
    match &letter.html {
        None => data.push_str(&part("plain", &letter.text)),
        Some(html) => {
            let boundary = format!("part-{}", random_uuid());
            data.push_str(&format!(
                "Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n{}--{boundary}\r\n{}--{boundary}--\r\n",
                part("plain", &letter.text),
                part("html", html),
            ));
        }
    }
    Ok(Message {
        from,
        to: letter.to.clone(),
        data,
    })
}

/// The sender's name and address, as the setting has them (`mailbox`); without a setting the
/// sign-in's user, which some servers know without a domain.
fn sender(config: &Config) -> Option<(String, String)> {
    let set = js_trim(&config.from);
    if set.is_empty() {
        let user = js_trim(&config.user);
        let fits = is_address(user) || is_local_part(user);
        return fits.then(|| ("Portalcast".into(), user.into()));
    }
    mailbox(set)
}

/// The name and the address of `Name <a@b>`, `"Name" <a@b>` or `a@b`.
fn mailbox(text: &str) -> Option<(String, String)> {
    let (name, address) = match text.strip_suffix('>') {
        None => ("", text),
        Some(rest) => rest.rsplit_once('<')?,
    };
    let name = name.trim();
    let name = match name.strip_prefix('"').and_then(|n| n.strip_suffix('"')) {
        Some(quoted) => quoted.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => name.to_string(),
    };
    let address = address.trim();
    is_address(address).then(|| (one_line(&name), address.to_string()))
}

/// One plain ASCII address: nothing quoted, no spaces, no list.
fn is_address(text: &str) -> bool {
    let Some((local, domain)) = text.split_once('@') else {
        return false;
    };
    let is_label = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    text.len() <= 254 && is_local_part(local) && domain.split('.').all(is_label)
}

/// What may stand before the @ without quotes (RFC 5322 dot-atom, dots not looked at closer).
fn is_local_part(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b))
}

fn without_controls(text: &str) -> String {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    text.replace(breaks, " ")
}

/// What somebody wrote about themselves, in a letter to somebody else: short, on one line, and nothing a mail
/// program makes a link of by its `://`.
fn given(text: &str, most: usize) -> String {
    let text = without_controls(text).replace("://", " ");
    let short: String = text.chars().take(most).collect();
    js_trim(&short).to_string()
}

/// A name for a header.
fn one_line(text: &str) -> String {
    let short: String = without_controls(text).chars().take(MAX_SHOWN).collect();
    short.trim().to_string()
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Text that can stand in a header as it is.
fn is_plain(text: &str) -> bool {
    text.len() <= 60 && text.bytes().all(|b| matches!(b, b' '..=b'~')) && !text.contains("=?")
}

/// A header's text: as it is, or encoded words of at most 75 characters, one a line (RFC 2047).
fn header_text(text: &str) -> String {
    let text = without_controls(text);
    if is_plain(&text) {
        return text;
    }
    let mut words = Vec::new();
    let mut piece = String::new();
    for c in text.chars() {
        if piece.len() + c.len_utf8() > 45 {
            words.push(std::mem::take(&mut piece));
        }
        piece.push(c);
    }
    words.push(piece);
    let words: Vec<String> = words
        .iter()
        .map(|word| format!("=?UTF-8?B?{}?=", base64(word.as_bytes())))
        .collect();
    words.join("\r\n ")
}

/// A name before an address: quoted, or encoded words.
fn header_name(name: &str) -> String {
    if is_plain(name) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        header_text(name)
    }
}

/// RFC 2045 quoted-printable: lines of at most 76 characters, only CR LF as line break.
fn quoted_printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 5 / 4);
    for (i, line) in text.replace("\r\n", "\n").split('\n').enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let mut width = 0;
        for (at, b) in line.bytes().enumerate() {
            let is_last = at + 1 == line.len();
            let as_it_is =
                matches!(b, b'!'..=b'<' | b'>'..=b'~') || (matches!(b, b' ' | b'\t') && !is_last);
            let needs = if as_it_is { 1 } else { 3 };
            if width + needs > 75 {
                out.push_str("=\r\n");
                width = 0;
            }
            if as_it_is {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("={b:02X}"));
            }
            width += needs;
        }
    }
    out
}

/// The message for DATA: one more dot before a line that begins with one, and the lone dot that
/// ends it.
fn stuffed(data: &str) -> Vec<u8> {
    let mut out = String::with_capacity(data.len() + 16);
    for line in data.strip_suffix("\r\n").unwrap_or(data).split("\r\n") {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out.into_bytes()
}

#[cfg(test)]
#[path = "mail_tests.rs"]
pub(crate) mod tests;
