//! Node reads a `.env` file from its working folder (dotenv) for what its environment does not have. This
//! process does not, and does not want to: but where that file decides something both must agree on, the
//! area concerned stays with Node. Only names are looked at here, no value is kept or logged.

use std::path::PathBuf;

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

/// The first of these names that only Node's `.env` file sets.
pub fn only_node_has(names: &[&'static str]) -> Option<&'static str> {
    let file = std::env::var_os("DOTENV_CONFIG_PATH")
        .filter(|path| !path.is_empty())
        .map_or_else(|| PathBuf::from(".env"), PathBuf::from);
    let text = std::fs::read(file).ok()?;
    let text = String::from_utf8_lossy(&text);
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
}
