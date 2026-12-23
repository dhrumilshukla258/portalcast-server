//! mail.rs against a stand-in mail server on this machine, with a certificate made for each run.

use super::*;
use std::sync::Mutex;
use tokio::io::{BufReader, split};
use tokio::net::TcpListener;

const PASSWORD: &str = "pass-word \u{e9} 1234";

/// What the stand-in does.
#[derive(Clone, Default)]
struct Plan {
    /// The settings name no user and no password.
    has_no_sign_in: bool,
    /// TLS from the first byte.
    is_tls_at_once: bool,
    has_no_starttls: bool,
    /// What it offers after EHLO, once encrypted; empty: `AUTH PLAIN LOGIN`.
    auth: &'static str,
    /// The command that begins so (or "." for the letter, "" for the greeting) gets this reply.
    instead: Option<(&'static str, String)>,
    /// The connection ends at this command.
    cut_at: Option<&'static str>,
    /// No reply to this command.
    silent_at: Option<&'static str>,
    /// Said along with the answer to STARTTLS.
    injected: &'static str,
}

/// Every line the stand-in read, `[tls]` where encryption began.
type Heard = Arc<Mutex<Vec<String>>>;

#[expect(deprecated)] // as http_out.rs
fn crypto() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match u8::try_from(body.len()) {
        Ok(short) if short < 128 => out.push(short),
        Ok(short) => out.extend_from_slice(&[0x81, short]),
        Err(_) => {
            let size = u16::try_from(body.len()).unwrap();
            out.push(0x82);
            out.extend_from_slice(&size.to_be_bytes());
        }
    }
    out.extend_from_slice(&body);
    out
}

/// A certificate for `localhost` that vouches for itself, and its key.
fn certificate() -> (Vec<u8>, Vec<u8>) {
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    let random = ring::rand::SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, key.as_ref(), &random).unwrap();
    let oid = |bytes: &[u8]| der(0x06, &[bytes]);
    let signed_with = der(
        0x30,
        &[&oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02])],
    );
    let common_name = der(
        0x30,
        &[&oid(&[0x55, 0x04, 0x03]), &der(0x0c, &[b"stand-in"])],
    );
    let name = der(0x30, &[&der(0x31, &[&common_name])]);
    let valid = der(
        0x30,
        &[
            &der(0x17, &[b"200101000000Z"]),
            &der(0x17, &[b"491231235959Z"]),
        ],
    );
    let kind = der(
        0x30,
        &[
            &oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
            &oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
        ],
    );
    let public = der(
        0x30,
        &[&kind, &der(0x03, &[&[0], pair.public_key().as_ref()])],
    );
    let names = der(0x04, &[&der(0x30, &[&der(0x82, &[b"localhost"])])]);
    let extensions = der(
        0xa3,
        &[&der(
            0x30,
            &[&der(0x30, &[&oid(&[0x55, 0x1d, 0x11]), &names])],
        )],
    );
    let version = der(0xa0, &[&der(0x02, &[&[2]])]);
    let serial = der(0x02, &[&[1]]);
    let body = der(
        0x30,
        &[
            &version,
            &serial,
            &signed_with,
            &name,
            &valid,
            &name,
            &public,
            &extensions,
        ],
    );
    let signature = pair.sign(&random, &body).unwrap();
    let certificate = der(
        0x30,
        &[&body, &signed_with, &der(0x03, &[&[0], signature.as_ref()])],
    );
    (certificate, key.as_ref().to_vec())
}

fn trusting(certificate: &[u8]) -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate.to_vec().into()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(crypto())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
}

/// One mail server for one conversation: its port, whom to trust, what it heard.
async fn stand_in(plan: Plan) -> (u16, Arc<rustls::ClientConfig>, Heard) {
    let (certificate, key) = certificate();
    let client = trusting(&certificate);
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key);
    let server = rustls::ServerConfig::builder_with_provider(crypto())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.into()], key.into())
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Heard::default();
    let log = heard.clone();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut wire: Box<dyn Wire> = Box::new(tcp);
        let mut is_tls = plan.is_tls_at_once;
        if is_tls {
            let Ok(tls) = acceptor.accept(wire).await else {
                return;
            };
            wire = Box::new(tls);
        }
        let mut greets = true;
        while let Some(plain) = serve(wire, &plan, is_tls, greets, &log).await {
            let Ok(tls) = acceptor.accept(plain).await else {
                return;
            };
            log.lock().unwrap().push("[tls]".into());
            wire = Box::new(tls);
            is_tls = true;
            greets = false;
        }
    });
    (port, client, heard)
}

/// Talks until the end (None) or until encryption begins (the connection).
async fn serve(
    wire: Box<dyn Wire>,
    plan: &Plan,
    is_tls: bool,
    greets: bool,
    heard: &Heard,
) -> Option<Box<dyn Wire>> {
    let (read, mut write) = split(wire);
    let mut read = BufReader::new(read);
    let mut command = String::new();
    let mut in_letter = false;
    let mut starts = greets;
    loop {
        let at = if starts { "" } else { command.as_str() };
        let is_at = |what: &str| {
            if what.is_empty() || at.is_empty() {
                what == at
            } else {
                at.starts_with(what)
            }
        };
        let offers = match (is_tls, plan.has_no_starttls, plan.auth) {
            (false, false, _) => "STARTTLS",
            // A server that offers a sign-in without encryption, too.
            (false, true, _) | (true, _, "") => "AUTH PLAIN LOGIN",
            (true, _, auth) => auth,
        };
        let is_quiet = in_letter || (command.is_empty() && !starts);
        if !is_quiet {
            if plan.cut_at.is_some_and(is_at) {
                return None;
            }
            if plan.silent_at.is_some_and(is_at) {
                std::future::pending::<()>().await;
            }
            let answer = match &plan.instead {
                Some((what, reply)) if is_at(what) => reply.clone(),
                _ if starts => "220 stand-in".into(),
                _ if at.starts_with("EHLO") => {
                    format!("250-stand-in\r\n250-SIZE 1000000\r\n250 {offers}")
                }
                _ if at == "STARTTLS" => format!("220 go on{}", plan.injected),
                _ if at == "AUTH LOGIN" => "334 VXNlcm5hbWU6".into(),
                // LOGIN's first line is the user, its second the password.
                _ if at == base64(b"robot@example.org") => "334 UGFzc3dvcmQ6".into(),
                _ if at.starts_with("AUTH PLAIN ") || at == base64(PASSWORD.as_bytes()) => {
                    "235 welcome".into()
                }
                _ if at == "DATA" => "354 go on".into(),
                _ if at == "QUIT" => "221 bye".into(),
                _ => "250 fine".into(),
            };
            write
                .write_all(format!("{answer}\r\n").as_bytes())
                .await
                .ok()?;
            write.flush().await.ok()?;
            if at == "STARTTLS" && answer.starts_with("220") {
                return Some(Box::new(read.into_inner().unsplit(write)));
            }
            in_letter = at == "DATA" && answer.starts_with("354");
        }
        starts = false;
        let mut line = Vec::new();
        loop {
            match read.read_u8().await.ok()? {
                b'\n' => break,
                b => line.push(b),
            }
        }
        command = String::from_utf8(line).unwrap();
        // Every line ends with both, and has neither inside.
        assert_eq!(command.pop(), Some('\r'));
        assert!(!command.contains('\r'));
        heard.lock().unwrap().push(command.clone());
        if in_letter && command == "." {
            in_letter = false;
        }
    }
}

fn config(port: u16) -> Config {
    Config {
        host: "localhost".into(),
        port,
        user: "robot@example.org".into(),
        password: PASSWORD.into(),
        from: String::new(),
    }
}

const QUICK: Limits = Limits {
    step: Duration::from_millis(300),
    total: Duration::from_millis(1500),
};
const PATIENT: Limits = Limits {
    step: Duration::from_secs(20),
    total: Duration::from_secs(30),
};

async fn sent(plan: Plan, letter: &Letter, limits: &Limits) -> (Result<(), Failed>, Vec<String>) {
    let mut config = config(0);
    if plan.has_no_sign_in {
        config.user.clear();
        config.password.clear();
        config.from = "tv@example.org".into();
    }
    let (port, tls, heard) = stand_in(plan).await;
    config.port = port;
    let done = send_with(&config, letter, tls, limits).await;
    let heard = heard.lock().unwrap().clone();
    (done, heard)
}

fn refused(what: &'static str, code: u16, words: &str) -> Result<(), Failed> {
    Err(Failed::Refused(what, code, words.into()))
}

fn undone(encoded: &str) -> String {
    let joined = encoded.replace("=\r\n", "");
    let bytes = joined.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            out.push(u8::from_str_radix(&joined[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn a_letter_goes_out_after_starttls() {
    let letter = test_letter("anna@example.org");
    let (done, heard) = sent(Plan::default(), &letter, &PATIENT).await;
    assert_eq!(done, Ok(()));
    let sign_in = base64(format!("\0robot@example.org\0{PASSWORD}").as_bytes());
    let sign_in = format!("AUTH PLAIN {sign_in}");
    assert_eq!(
        heard[..8],
        [
            "EHLO [127.0.0.1]",
            "STARTTLS",
            "[tls]",
            "EHLO [127.0.0.1]",
            sign_in.as_str(),
            "MAIL FROM:<robot@example.org>",
            "RCPT TO:<anna@example.org>",
            "DATA",
        ]
    );
    let end = heard.iter().position(|l| l == ".").unwrap();
    assert_eq!(heard[end - 1], "Email from PortalCast works.");
    assert!(heard.contains(&"To: anna@example.org".to_string()));
    assert!(heard.contains(&"From: \"Portalcast\" <robot@example.org>".to_string()));
    assert_eq!(
        heard.iter().filter(|l| l.starts_with("RCPT")).count(),
        1,
        "one recipient"
    );
}

/// Port 465: the same conversation inside TLS (the port is only known to `conversation`, so the
/// handshake is made here).
#[tokio::test]
async fn tls_from_the_start() {
    let plan = Plan {
        is_tls_at_once: true,
        auth: "AUTH LOGIN",
        ..Plan::default()
    };
    let (port, tls, heard) = stand_in(plan).await;
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let wire = secured(Box::new(tcp), "localhost", tls, PATIENT.step)
        .await
        .unwrap();
    let letter = test_letter("anna@example.org");
    let config = config(465);
    let message = compose(&config, &letter, std::time::SystemTime::now())
        .ok()
        .unwrap();
    let done = after_connecting(&config, &letter, &message, wire, None, PATIENT.step).await;
    assert_eq!(done, Ok(()));
    let heard = heard.lock().unwrap().clone();
    assert_eq!(
        heard[..4],
        [
            "EHLO [127.0.0.1]".to_string(),
            "AUTH LOGIN".into(),
            base64(b"robot@example.org"),
            base64(PASSWORD.as_bytes()),
        ]
    );
}

#[tokio::test]
async fn without_encryption_nothing_secret_is_said() {
    let letter = test_letter("anna@example.org");
    let plan = Plan {
        has_no_starttls: true,
        ..Plan::default()
    };
    let (done, heard) = sent(plan, &letter, &PATIENT).await;
    assert_eq!((done, heard.len()), (Err(Failed::NoTls), 1));
    // It offers STARTTLS and then does not want it.
    let plan = Plan {
        instead: Some(("STARTTLS", "454 not now".into())),
        ..Plan::default()
    };
    let (done, heard) = sent(plan, &letter, &PATIENT).await;
    assert_eq!(done, refused("encryption was", 454, "not now"));
    assert_eq!(heard.len(), 2);
    // Somebody on the way adds a reply before encryption begins.
    let plan = Plan {
        injected: "\r\n250 AUTH PLAIN",
        ..Plan::default()
    };
    let (done, _) = sent(plan, &letter, &PATIENT).await;
    assert_eq!(done, Err(Failed::Nonsense));
}

/// A relay at home without encryption: only without a user and a password, and only near.
#[tokio::test]
async fn an_unencrypted_relay_at_home() {
    let letter = test_letter("anna@example.org");
    let plan = Plan {
        has_no_sign_in: true,
        has_no_starttls: true,
        ..Plan::default()
    };
    let (done, heard) = sent(plan.clone(), &letter, &PATIENT).await;
    assert_eq!(done, Ok(()));
    assert_eq!(heard[1], "MAIL FROM:<tv@example.org>");
    // It is encrypted where the relay can, and nobody signs in.
    let encrypting = Plan {
        has_no_starttls: false,
        ..plan.clone()
    };
    let (done, heard) = sent(encrypting, &letter, &PATIENT).await;
    assert_eq!(done, Ok(()));
    assert_eq!(heard[2], "[tls]");
    assert!(!heard.iter().any(|line| line.starts_with("AUTH")));
    // Elsewhere (`may_stay_plain` is false for a public address): refused after the greeting.
    let (port, tls, heard) = stand_in(plan).await;
    let config = Config {
        user: String::new(),
        password: String::new(),
        from: "tv@example.org".into(),
        ..config(port)
    };
    let message = compose(&config, &letter, std::time::SystemTime::now())
        .ok()
        .unwrap();
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let upgrade = Upgrade {
        host: "localhost",
        tls,
        may_stay_plain: false,
    };
    let wire: Box<dyn Wire> = Box::new(tcp);
    let done = after_connecting(
        &config,
        &letter,
        &message,
        wire,
        Some(upgrade),
        PATIENT.step,
    )
    .await;
    assert_eq!(done, Err(Failed::NoTls));
    assert_eq!(heard.lock().unwrap().len(), 1);
}

/// A server whose first address does not answer is reached by its next; IPv4 comes first.
#[tokio::test]
async fn every_address_of_a_server_is_tried() {
    let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
    let found = vec![
        at("[::1]:25"),
        at("10.0.0.1:25"),
        at("[::2]:25"),
        at("10.0.0.2:25"),
    ];
    let ordered = ["10.0.0.1:25", "10.0.0.2:25", "[::1]:25", "[::2]:25"].map(at);
    assert_eq!(in_order(found), ordered);
    assert_eq!(in_order(vec![at("10.0.0.1:25"); 50]).len(), MAX_ADDRESSES);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let open = listener.local_addr().unwrap();
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let shut = closed.local_addr().unwrap();
    drop(closed);
    let tcp = connected(vec![shut, open]).await.ok().unwrap();
    assert_eq!(tcp.peer_addr().unwrap(), open);
    assert!(connected(vec![shut]).await.is_err());
    assert!(connected(Vec::new()).await.is_err());
    // Several of them fit in the time of a whole letter.
    assert!(ADDRESS_WITHIN * 4 < LIMITS.total);
}

/// What a stranger wrote about themselves stays short and holds no link.
#[test]
fn letters_carry_no_strangers_links() {
    let lure = format!("You won! https://x.example/{} now", "y".repeat(200));
    let asked = approval_request("boss@example.org".into(), &lure, "e://x@example.org");
    let approved = account_approved(&lure, "a@example.org");
    for letter in [&asked, &approved] {
        assert!(!words(letter).contains("://") && !letter.subject.contains("://"));
        assert!(!letter.text.contains(&"y".repeat(60)));
    }
    let name = "z".repeat(MAX_NAME + 1);
    let asked = approval_request("boss@example.org".into(), &name, "e@example.org");
    assert!(asked.text.contains(&name[1..]) && !asked.text.contains(&name));
}

/// Each admin in the setting gets a letter of their own; one that is no address holds up no other.
#[test]
fn every_admin_gets_a_letter() {
    let to = |admins: &str| -> Vec<String> {
        let letters = approval_requests(admins, "N", "n@example.org");
        letters.into_iter().map(|letter| letter.to).collect()
    };
    assert_eq!(to("a@b.org"), ["a@b.org"]);
    assert_eq!(
        to(" a@b.org, c@d.org;Boss <e@f.org> ;; nonsense,"),
        ["a@b.org", "c@d.org", "e@f.org", "nonsense"]
    );
    assert!(to("").is_empty() && to(" ;, ").is_empty());
}

#[tokio::test]
async fn certificates_are_checked() {
    let letter = test_letter("anna@example.org");
    // One nobody vouches for.
    let (port, _, heard) = stand_in(Plan::default()).await;
    let stranger = trusting(&certificate().0);
    let done = send_with(&config(port), &letter, stranger, &PATIENT).await;
    assert!(matches!(done, Err(Failed::Tls(_))), "{done:?}");
    assert_eq!(heard.lock().unwrap().len(), 2, "nothing after STARTTLS");
    // One for another name.
    let (port, tls, _) = stand_in(Plan::default()).await;
    let elsewhere = Config {
        host: "127.0.0.1".into(),
        ..config(port)
    };
    let done = send_with(&elsewhere, &letter, tls, &PATIENT).await;
    assert!(matches!(done, Err(Failed::Tls(_))), "{done:?}");
}

#[tokio::test]
async fn refusals_say_what_and_never_the_password() {
    let letter = password_reset("anna@example.org", None, "aaaabbbbccccdddd");
    let refusing = |at: &'static str, reply: String| Plan {
        instead: Some((at, reply)),
        ..Plan::default()
    };
    let cases = [
        ("", "554 go away", "the connection was", 554, "go away"),
        (
            "AUTH",
            "535-5.7.8 wrong\r\n535 5.7.8 password",
            "the sign-in was",
            535,
            "5.7.8 wrong 5.7.8 password",
        ),
        ("MAIL", "553 not yours", "the sender was", 553, "not yours"),
        (
            "RCPT",
            "550 no such \u{7}user",
            "the recipient was",
            550,
            "no such  user",
        ),
        (".", "554 spam", "the message was", 554, "spam"),
    ];
    for (at, reply, what, code, words) in cases {
        let (done, _) = sent(refusing(at, reply.into()), &letter, &PATIENT).await;
        assert_eq!(done, refused(what, code, words), "{at}");
    }
    // The server repeats what it was told: the password as it went out, or the link.
    let line = base64(format!("\0robot@example.org\0{PASSWORD}").as_bytes());
    let echoes = [
        (
            "AUTH",
            format!("535 bad: AUTH PLAIN {}", &line[..line.len() - 6]),
        ),
        ("AUTH", format!("535 bad: {PASSWORD}")),
        (".", "554 bad link token=aaaabbbbccccdddd".to_string()),
    ];
    for (at, reply) in echoes {
        let (done, _) = sent(refusing(at, reply), &letter, &PATIENT).await;
        let error = done.unwrap_err();
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(text.contains("something secret"), "{text}");
            assert!(!text.contains("pass-word") && !text.contains("aabbbb"));
            assert!(!text.contains(&line[..12]));
        }
    }
    // No sign-in it knows.
    let plan = Plan {
        auth: "AUTH XOAUTH2 CRAM-MD5",
        ..Plan::default()
    };
    let (done, _) = sent(plan, &letter, &PATIENT).await;
    assert_eq!(done, Err(Failed::NoSignIn));
}

#[tokio::test]
async fn slow_cut_off_and_endless_servers() {
    let letter = test_letter("anna@example.org");
    for at in ["", "EHLO", "AUTH", "RCPT", "DATA", "."] {
        let plan = Plan {
            cut_at: Some(at),
            ..Plan::default()
        };
        let (done, _) = sent(plan, &letter, &PATIENT).await;
        assert_eq!(done, Err(Failed::Closed), "cut off at {at:?}");
    }
    for at in ["", "STARTTLS", "."] {
        let plan = Plan {
            silent_at: Some(at),
            ..Plan::default()
        };
        let (done, _) = sent(plan, &letter, &QUICK).await;
        assert_eq!(done, Err(Failed::Slow), "silent at {at:?}");
    }
    // Taken, then silent: sent all the same.
    let plan = Plan {
        silent_at: Some("QUIT"),
        ..Plan::default()
    };
    let (done, _) = sent(plan, &letter, &PATIENT).await;
    assert_eq!(done, Ok(()));
    let endless = [
        "x".repeat(MAX_REPLY + 4096),
        "220-more\r\n".repeat(4000),
        "HTTP/1.1 400 Bad Request".into(),
        "220-one\r\n250 two".into(),
    ];
    for reply in endless {
        let plan = Plan {
            instead: Some(("", reply)),
            ..Plan::default()
        };
        let (done, _) = sent(plan, &letter, &PATIENT).await;
        assert_eq!(done, Err(Failed::Nonsense));
    }
}

#[test]
fn addresses_are_one_plain_address() {
    for good in ["a@b", "anna.x+tag@mail.example.org", "o'brien@example.org"] {
        assert!(is_address(good), "{good}");
    }
    let long = format!("{}@example.org", "a".repeat(65));
    for bad in [
        "",
        "anna",
        "@example.org",
        "anna@",
        "a@b.org,c@d.org",
        "a@b.org, c@d.org",
        "a@b.org c@d.org",
        "a@b@c.org",
        "a@b.org>\r\nRCPT TO:<c@d.org",
        "a@b.org\r\nBcc: c@d.org",
        "a@b.org\n",
        "<a@b.org>",
        "\"a b\"@c.org",
        "a@-b.org",
        "a@b..org",
        "a@[10.0.0.1]",
        "\u{e9}@b.org",
        "a@b\0.org",
        long.as_str(),
    ] {
        assert!(!is_address(bad), "{bad:?}");
        let letter = test_letter(&format!("x{bad}"));
        let made = compose(&config(587), &letter, std::time::SystemTime::now());
        assert_eq!(
            made.err().is_some(),
            !is_address(js_trim(&format!("x{bad}"))),
            "{bad:?}"
        );
    }
}

#[test]
fn senders_are_read() {
    let read = |from: &str, user: &str| {
        let config = Config {
            from: from.into(),
            user: user.into(),
            ..config(587)
        };
        sender(&config)
    };
    let is = |name: &str, address: &str| Some((name.to_string(), address.to_string()));
    assert_eq!(read("", "a@b.org"), is("Portalcast", "a@b.org"));
    assert_eq!(read(" ", "robot"), is("Portalcast", "robot"));
    assert_eq!(read("", "ro bot"), None);
    assert_eq!(read("c@d.org", "a@b.org"), is("", "c@d.org"));
    assert_eq!(read("<c@d.org>", "a"), is("", "c@d.org"));
    assert_eq!(read("My TV <c@d.org>", "a"), is("My TV", "c@d.org"));
    assert_eq!(
        read(r#""My \"TV\"" < c@d.org >"#, "a"),
        is("My \"TV\"", "c@d.org")
    );
    assert_eq!(read("My TV", "a@b.org"), None);
    assert_eq!(
        read("x\r\nBcc: e@f.org <c@d.org>", "a"),
        is("x  Bcc: e@f.org", "c@d.org")
    );
}

/// Names from outside: no header, no line, no markup of theirs in the letter.
#[test]
fn names_add_nothing() {
    let nasty = "Eve\r\nBcc: all@example.org\r\n\r\n<img src=\"http://x.example/\">\u{2028}\0.";
    let letter = approval_request("boss@example.org".into(), nasty, "e@x.org\nCc: y@x.org");
    let config = Config {
        from: "\"T\u{e9}l\u{e9}\" <tv@example.org>".into(),
        ..config(587)
    };
    let made = compose(&config, &letter, std::time::UNIX_EPOCH)
        .ok()
        .unwrap();
    let (head, body) = made.data.split_once("\r\n\r\n").unwrap();
    let names: Vec<&str> = head
        .split("\r\n")
        .filter(|line| !line.starts_with(' '))
        .map(|line| line.split(':').next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "From",
            "To",
            "Subject",
            "Date",
            "Message-ID",
            "MIME-Version",
            "Auto-Submitted",
            "Content-Type"
        ]
    );
    assert!(head.contains("From: =?UTF-8?B?VMOpbMOp?= <tv@example.org>\r\n"));
    assert!(head.contains("Date: Thu, 01 Jan 1970 00:00:00 +0000\r\n"));
    let rest = made.data.replace("\r\n", "");
    assert!(!rest.contains(['\r', '\n', '\0']) && rest.is_ascii());
    assert!(made.data.split("\r\n").all(|line| line.len() <= 200));
    let html = body.split("text/html").nth(1).unwrap();
    let html = undone(html.split_once("\r\n\r\n").unwrap().1);
    assert!(
        html.contains("&lt;img src=&quot;http x.example/&quot;"),
        "{html}"
    );
    assert!(!html.contains("<img"));
}

#[test]
fn long_and_foreign_headers_are_encoded_words() {
    assert_eq!(header_text("Portalcast - Hello"), "Portalcast - Hello");
    let text = "\u{17d}ofie \u{6797} ".repeat(20);
    let made = header_text(&text);
    let mut back = Vec::new();
    for word in made.split("\r\n ") {
        assert!(word.len() <= 75, "{word}");
        let inner = word
            .strip_prefix("=?UTF-8?B?")
            .and_then(|w| w.strip_suffix("?="))
            .unwrap();
        let bytes = crate::crypto::base64_decode(inner).unwrap();
        // No character is cut in two.
        back.push(String::from_utf8(bytes).unwrap());
    }
    assert_eq!(back.concat(), text);
    // Text that looks like an encoded word is encoded.
    assert!(header_text("=?UTF-8?B?QmNj?=").starts_with("=?UTF-8?B?PT9"));
}

#[test]
fn bodies_are_quoted_printable_and_dots_stuffed() {
    assert_eq!(
        quoted_printable("a=b \n\u{e9}\t\r\n.\rx"),
        "a=3Db=20\r\n=C3=A9=09\r\n.=0Dx"
    );
    let text = format!("{}\n.end \u{e9}", "word ".repeat(60));
    let made = quoted_printable(&text);
    assert!(made.split("\r\n").all(|line| line.len() <= 76));
    assert_eq!(undone(&made).replace("\r\n", "\n"), text);
    assert_eq!(
        stuffed(".\r\n..\r\na.\r\n"),
        b"..\r\n...\r\na.\r\n.\r\n".to_vec()
    );
    assert_eq!(stuffed("a"), b"a\r\n.\r\n".to_vec());
}

/// The words are Node's (accounts.json): accounts_write.rs compares the others.
#[test]
fn the_approval_letter_is_nodes() {
    let data: Value = serde_json::from_str(
        &std::fs::read_to_string(portalcast_base::testing::cases().join("accounts.json")).unwrap(),
    )
    .unwrap();
    assert_same(
        &account_approved("Anna", "anna@example.org"),
        &data["approved"],
        "",
    );
}

/// This letter says what Node's says; `token` stands where `<token>` does there.
pub(crate) fn assert_same(letter: &Letter, want: &Value, token: &str) {
    let is_hidden = |text: &str| {
        if token.is_empty() {
            text.to_string()
        } else {
            text.replace(token, "<token>")
        }
    };
    assert_eq!(letter.to, want["to"].as_str().unwrap());
    assert_eq!(letter.subject, want["subject"].as_str().unwrap());
    assert_eq!(is_hidden(&letter.text), want["text"].as_str().unwrap());
    let html = letter.html.as_deref().unwrap();
    assert_eq!(is_hidden(html), want["html"].as_str().unwrap());
}

/// The reset token in a letter's link.
pub(crate) fn token_of(letter: &Letter) -> Option<&str> {
    letter.secret.as_deref()
}

/// The letter's words, for what must not be in them.
pub(crate) fn words(letter: &Letter) -> String {
    format!("{} {}", letter.text, letter.html.as_deref().unwrap_or(""))
}

#[tokio::test]
async fn the_control_call() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../../../schema/schema.sql"))
        .unwrap();
    let settings = Settings::load(&conn, None).unwrap();
    // Nothing is set up, so nothing is sent.
    let ask = async |message: Value| control(&message, &settings).await;
    let test = ask(json!({ "kind": "test", "to": "a@b.org" })).await;
    assert_eq!(
        test,
        Some(
            json!({ "ok": false, "error": "fill in the SMTP host, and the user and password together" })
        )
    );
    for kind in ["approved", "approval"] {
        let made = ask(json!({ "kind": kind, "name": "A", "email": "a@b.org" })).await;
        assert_eq!(made, Some(json!({ "ok": true })), "{kind}");
    }
    assert_eq!(ask(json!({ "kind": "approved", "name": "A" })).await, None);
    assert_eq!(ask(json!({ "kind": "other", "to": "a@b.org" })).await, None);
    assert_eq!(ask(json!({})).await, None);
}

#[test]
fn settings_are_read() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../../../schema/schema.sql"))
        .unwrap();
    let key = [7u8; 32];
    let save = |name: &str, value: Value| {
        conn.execute(
            "INSERT OR REPLACE INTO system_config (key, value, createdAt, updatedAt) VALUES (?1, ?2, '', '')",
            [format!("setting:{name}"), value.to_string()],
        )
        .unwrap();
    };
    let read = || Config::from(&Settings::load(&conn, Some(&key)).unwrap());
    assert!(read().is_none());
    save("smtpHost", json!({ "v": " mail.example.org " }));
    assert!(!read().unwrap().has_sign_in(), "a relay that needs none");
    save("smtpUser", json!({ "v": "robot" }));
    assert!(read().is_none(), "no password");
    let sealed = crate::crypto::encrypt(&key, &json!(PASSWORD).to_string());
    save("smtpPass", json!({ "enc": sealed }));
    let config = read().unwrap();
    assert_eq!(
        (config.host.as_str(), config.port),
        ("mail.example.org", 587)
    );
    assert_eq!(config.password, PASSWORD);
    save("smtpPort", json!({ "v": 465 }));
    assert_eq!(read().unwrap().port, 465);
}
