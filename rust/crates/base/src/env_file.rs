//! The `.env` file in the working folder (or where `DOTENV_CONFIG_PATH` says), which Node reads by dotenv for what
//! its environment does not have.
//!
//! - With Node this process does not take it: where the file decides something both must agree on, the area
//!   concerned stays with Node (`only_node_has`: names only).
//! - Without Node (`PORTALCAST_ALONE=1`, in either place) the program starts itself again with what is only there
//!   in its environment (`take`), before anything reads that. The environment of a running process is never changed,
//!   and what it has wins.
//!
//! No value is logged.

use crate::settings::js_trim;
use regex::Regex;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::LazyLock;

const ALONE: &str = "PORTALCAST_ALONE";

/// Whether this server runs without Node (rust/src/alone.rs).
pub fn is_alone() -> bool {
    static IS_ALONE: LazyLock<bool> =
        LazyLock::new(|| std::env::var(ALONE).is_ok_and(|value| value == "1"));
    *IS_ALONE
}

/// What the clock both programs go by depends on.
pub const ZONE: [&str; 1] = ["TZ"];
/// What the online lists depend on: the clock, the key, the country, and how the internet is reached.
pub const ONLINE: [&str; 12] = [
    "TZ",
    "TMDB_API_READ_TOKEN",
    "CHART_COUNTRY",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "NODE_USE_ENV_PROXY",
    "NODE_EXTRA_CA_CERTS",
    "NODE_TLS_REJECT_UNAUTHORIZED",
];

/// `1`: the server runs without Node.
const ALONE: &str = "PORTALCAST_ALONE";

/// Whether this process's environment says so.
pub fn is_alone() -> bool {
    std::env::var_os(ALONE).is_some_and(|value| value == "1")
}

fn text() -> Option<String> {
    let file = std::env::var_os("DOTENV_CONFIG_PATH")
        .filter(|path| !path.is_empty())
        .map_or_else(|| PathBuf::from(".env"), PathBuf::from);
    let text = std::fs::read(file).ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

/// dotenv's own pattern of a line (17.4, lib/main.js LINE); a value in quotes may go over several.
const LINE: &str = r#"(?m)^[\s\x{FEFF}]*(?:export\s+)?([0-9A-Za-z_.-]+)(?:\s*=\s*?|:\s+?)(\s*'(?:\\'|[^'])*'|\s*"(?:\\"|[^"])*"|\s*`(?:\\`|[^`])*`|[^#\r\n]+)?\s*(?:#.*)?$"#;

/// dotenv's `parse`: names and values in the order they are written; of one given twice, both.
fn parse(text: &str) -> Vec<(String, String)> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let line = Regex::new(LINE).expect("a pattern that is right");
    let one = |found: regex::Captures<'_>| {
        let written = js_trim(found.get(2).map_or("", |value| value.as_str()));
        let quote = written.chars().next().filter(|c| "'\"`".contains(*c));
        let inner = quote.and_then(|c| written.strip_prefix(c)?.strip_suffix(c));
        let mut value = inner.unwrap_or(written).to_string();
        if quote == Some('"') {
            value = value.replace("\\n", "\n").replace("\\r", "\r");
        }
        (found[1].to_string(), value)
    };
    line.captures_iter(&text).map(one).collect()
}

/// What the file gives and the environment does not have, each name once.
fn missing(text: &str, is_in_environment: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = Vec::new();
    for (name, value) in parse(text) {
        // No environment can hold a NUL.
        if is_in_environment(&name) || value.contains('\0') {
            continue;
        }
        match all.iter_mut().find(|(known, _)| *known == name) {
            Some(known) => known.1 = value,
            None => all.push((name, value)),
        }
    }
    all
}

/// This program again, the same but for the variables that are only in the file. None: there is no need.
fn again(
    program: PathBuf,
    arguments: impl Iterator<Item = OsString>,
    text: &str,
    environment: impl Fn(&str) -> Option<OsString>,
) -> Option<Command> {
    let missing = missing(text, |name| environment(name).is_some());
    let is_alone = match environment(ALONE) {
        Some(value) => value == "1",
        None => missing
            .iter()
            .any(|(name, value)| name == ALONE && value == "1"),
    };
    if !is_alone || missing.is_empty() {
        return None;
    }
    let mut command = Command::new(program);
    command.args(arguments).envs(missing);
    Some(command)
}

/// Without Node: starts this program again in its own place, with what is only in the file. None: go on, all is there.
/// To be called before anything else reads the environment.
pub fn take() -> Option<ExitCode> {
    let text = text()?;
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => return Some(not_taken(&error)),
    };
    let arguments = std::env::args_os().skip(1);
    let command = again(program, arguments, &text, |name| std::env::var_os(name))?;
    Some(run(command))
}

fn not_taken(error: &std::io::Error) -> ExitCode {
    crate::log(serde_json::json!({ "event": "env_file_not_taken", "error": error.to_string() }));
    ExitCode::FAILURE
}

/// The same process goes on as the new program: Docker's signals reach it.
#[cfg(unix)]
fn run(mut command: Command) -> ExitCode {
    use std::os::unix::process::CommandExt;
    not_taken(&command.exec())
}

/// There is no such thing here: this process waits for the other.
#[cfg(not(unix))]
fn run(mut command: Command) -> ExitCode {
    match command.status() {
        Ok(status) => ExitCode::from(
            status
                .code()
                .map_or(1, |code| u8::try_from(code).unwrap_or(1)),
        ),
        Err(error) => not_taken(&error),
    }
}

/// The first of these names that only Node's `.env` file sets.
pub fn only_node_has(names: &[&'static str]) -> Option<&'static str> {
    let text = text()?;
    set_in(&text, names, |name| std::env::var_os(name).is_some())
}

fn set_in(
    text: &str,
    names: &[&'static str],
    is_in_environment: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    let set: Vec<&str> = text.lines().filter_map(name_of).collect();
    names
        .iter()
        .copied()
        .find(|name| set.contains(name) && !is_in_environment(name))
}

/// `[export ]NAME=value` or `NAME: value`; None for a comment, and for a name without a value.
fn name_of(line: &str) -> Option<&str> {
    let line = line.trim_start_matches('\u{feff}').trim();
    let line = line.strip_prefix("export ").map_or(line, str::trim_start);
    let end = line.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))?;
    let (name, rest) = line.split_at(end);
    let value = rest.trim_start().strip_prefix(['=', ':'])?;
    let is_empty = matches!(value.trim(), "" | "\"\"" | "''");
    (!name.is_empty() && !is_empty).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_only_the_file_sets_are_found() {
        let text = "\u{feff}# TZ=x\nexport TMDB_API_READ_TOKEN = abc\n  CHART_COUNTRY=\nHTTPS_PROXY: http://p\nTZ_OLD=1\nno line\n";
        let nowhere = |_: &str| false;
        assert_eq!(set_in(text, &ZONE, nowhere), None);
        assert_eq!(set_in(text, &ONLINE, nowhere), Some("TMDB_API_READ_TOKEN"));
        // What the environment has, the file does not change.
        let has_key = |name: &str| name == "TMDB_API_READ_TOKEN";
        assert_eq!(set_in(text, &ONLINE, has_key), Some("HTTPS_PROXY"));
        assert_eq!(set_in("TZ=Asia/Kolkata", &ZONE, nowhere), Some("TZ"));
        assert_eq!(set_in("", &ONLINE, nowhere), None);
    }

    #[test]
    fn lines_are_read_as_dotenv_reads_them() {
        // Each checked with dotenv 17.4.2.
        let text = "\u{feff}A=1\r\n # B=2\nexport C = two words # said\nD: x\nE='a # b'\nF=\"l1\\nl2\"\nG=\"one\ntwo\"\nH=\nI=a#b\nJ=`it's`\nK='x\\n'\nA=3\nno line\nL=a=b==\nM='open\nN.x-y=\" s \"\n";
        let got = parse(text);
        let want = [
            ("A", "1"),
            ("C", "two words"),
            ("D", "x"),
            ("E", "a # b"),
            ("F", "l1\nl2"),
            ("G", "one\ntwo"),
            ("H", ""),
            ("I", "a"),
            ("J", "it's"),
            ("K", "x\\n"),
            ("A", "3"),
            ("L", "a=b=="),
            ("M", "'open"),
            ("N.x-y", " s "),
        ];
        let got: Vec<(&str, &str)> = got.iter().map(|(n, v)| (&**n, &**v)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn without_node_the_program_gets_what_is_only_in_the_file() {
        let text = "SQLITE_DB_PATH=/data/db\nJWT_SECRET='from the file'\nPORT=1\nPORT=2\nTZ=UTC\n";
        let started = |text: &str, set: &[(&str, &str)]| {
            let environment = |name: &str| {
                let found = set.iter().find(|(known, _)| *known == name);
                found.map(|(_, value)| OsString::from(value))
            };
            let command = again(
                "program".into(),
                ["x".into()].into_iter(),
                text,
                environment,
            )?;
            assert_eq!(command.get_args().collect::<Vec<_>>(), ["x"]);
            let given = command.get_envs().map(|(name, value)| {
                let text = |text: &std::ffi::OsStr| text.to_str().unwrap().to_string();
                (text(name), text(value.unwrap()))
            });
            Some(given.collect::<Vec<_>>())
        };
        let own = |all: &[(&str, &str)]| -> Vec<(String, String)> {
            all.iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect()
        };
        // The environment wins, also with an empty value; of one given twice the last counts.
        let set = [("PORTALCAST_ALONE", "1"), ("TZ", "")];
        let want = own(&[
            ("JWT_SECRET", "from the file"),
            ("PORT", "2"),
            ("SQLITE_DB_PATH", "/data/db"),
        ]);
        assert_eq!(started(text, &set), Some(want));
        // With Node nothing changes, and the second time there is nothing left to take.
        assert_eq!(started(text, &[]), None);
        assert_eq!(started(text, &[("PORTALCAST_ALONE", "0")]), None);
        assert_eq!(started("TZ=UTC", &set), None);
        // The switch may be in the file too.
        assert!(started("PORTALCAST_ALONE=1", &[]).is_some());
        assert_eq!(
            started("PORTALCAST_ALONE=1", &[("PORTALCAST_ALONE", "0")]),
            None
        );
    }
}
