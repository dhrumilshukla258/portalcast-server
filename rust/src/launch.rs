//! The program as an installed package starts it: options for the settings file, the data folder and the log.
//! Without an argument that begins with `--` nothing here happens; one that is no option ends the start.
//!
//! - **First run.** The settings file is made with a secret of its own, and FIRST-RUN.txt beside it. A file that is
//!   there is never written.
//! - **The server** is this program once more, without options, with its settings in its environment and in the
//!   program's folder, where `public` is.
//! - **On Linux and macOS** it takes this process's place: systemd's signals reach it.
//! - **With `--keep`, `--log-file` or `--stop-on-stdin-end`, and on Windows,** this process stays and watches it.
//!   It ends the server by closing its stdin (`STOP_WITH_STDIN`), the one way every system has, and which also
//!   works when this process is killed. A server that has not ended after `PATIENCE` is ended.
//!
//! **Who wins**, the first that says something, as in every package before (packaging/launcher.js):
//!
//! | What | 1 | 2 | 3 |
//! |---|---|---|---|
//! | settings file | `--config` | `PORTALCAST_CONFIG` | the usual place |
//! | data folder | `--data` | `PORTALCAST_DATA` | the usual place |
//! | log file | `--log-file` | `PORTALCAST_LOG_FILE` | none |
//! | `SQLITE_DB_PATH` | the settings file | `database.db` in the data folder | – |
//! | `NODE_ENV`, `PORTALCAST_ALONE` | the settings file | `production`, `1` | – |
//! | every other setting | the settings file | the environment | – |
//!
//! So a database the file names is used whatever `--data` says, and the log says so. A relative path of one counted from
//! the folder `app` in packages before: a database that is there is used (`database_before`). When there is none where the
//! file says, the log says that too. On Windows the case of a name does not count (`without_case`).
//!
//! No value of the settings file is printed but the port and where the database is.

use crate::local_time::{Zone, zone_folders};
use crate::settings::js_trim;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::task::JoinHandle;

/// Set for a server that is to stop when its stdin ends.
const STOP_WITH_STDIN: &str = "PORTALCAST_STOP_WITH_STDIN";
const DATABASE: &str = "SQLITE_DB_PATH";
/// How long the server has to stop: longer than it takes (front.rs), shorter than the Windows app waits (10 s).
const PATIENCE: Duration = Duration::from_secs(9);
/// A run this long was a good one: the pauses begin anew.
const STEADY: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: u64 = 60;
/// How long the last lines may take: something the server started can keep its output open.
const LAST_LINES: Duration = Duration::from_secs(1);
/// The log's file becomes `<file>.1` when it has this much.
const LOG_LIMIT: u64 = 10 * 1024 * 1024;
/// A longer line is cut in parts.
const LONGEST_LINE: u64 = 64 * 1024;

const HELP: &str = "\
PortalCast Server

Usage: portalcast [options]

  --config <file>        the settings file; made on the first run
  --data <folder>        where the database, pictures and backups are
  --init-config          only make both, and say where they are
  --log-file <file>      write everything there too; at 10 MB it becomes <file>.1
  --keep                 start the server again when it ends by itself
  --stop-on-stdin-end    stop when stdin ends
  --version              the version
  --help                 this text

A path may also follow an equals sign: --data=<folder>.

With any of these, PORTALCAST_CONFIG, PORTALCAST_DATA and PORTALCAST_LOG_FILE are read too.
Without: the settings come from the environment, and the data is in the working folder.";

#[derive(Debug, Default, PartialEq)]
struct Options {
    config: Option<PathBuf>,
    data: Option<PathBuf>,
    log_file: Option<PathBuf>,
    init_config: bool,
    keep: bool,
    stop_on_stdin_end: bool,
    version: bool,
    help: bool,
}

impl Options {
    /// None: there is no option. Err: what is wrong with them.
    fn read(arguments: &[OsString]) -> Option<Result<Options, String>> {
        let has_any = arguments
            .iter()
            .any(|argument| argument.to_string_lossy().starts_with("--"));
        has_any.then(|| Options::all(arguments))
    }

    fn all(arguments: &[OsString]) -> Result<Options, String> {
        let mut options = Options::default();
        let mut rest = arguments.iter();
        while let Some(argument) = rest.next() {
            let whole = argument.to_string_lossy();
            let (name, given) = match whole.split_once('=') {
                Some((name, given)) => (name, Some(given)),
                None => (&*whole, None),
            };
            if given.is_some() && argument.to_str().is_none() {
                return Err(format!("{name} needs a space before this path, not \"=\""));
            }
            let mut path = || {
                let path = match given {
                    Some(given) => Some(PathBuf::from(given)),
                    None => rest
                        .next()
                        .filter(|next| !next.to_string_lossy().starts_with("--"))
                        .map(PathBuf::from),
                };
                let path = path.filter(|path| !path.as_os_str().is_empty());
                path.map(Some).ok_or_else(|| format!("{name} needs a path"))
            };
            match (name, given) {
                ("--config", _) => options.config = path()?,
                ("--data", _) => options.data = path()?,
                ("--log-file", _) => options.log_file = path()?,
                ("--init-config", None) => options.init_config = true,
                ("--keep", None) => options.keep = true,
                ("--stop-on-stdin-end", None) => options.stop_on_stdin_end = true,
                ("--version", None) => options.version = true,
                ("--help", None) => options.help = true,
                _ => return Err(format!("{whole} is not an option of this program")),
            }
        }
        Ok(options)
    }
}

/// The environment, or a test's. A variable that is set to nothing is there.
type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

#[derive(Debug, PartialEq)]
struct Places {
    config: PathBuf,
    data: PathBuf,
    log_file: Option<PathBuf>,
}

impl Places {
    fn of(options: &Options, env: Env<'_>, usual: &Path) -> Result<Places, String> {
        // Whole paths: the server has another working folder.
        let place = |option: Option<&PathBuf>, name: &str| {
            let set = || env(name).filter(|set| !set.is_empty()).map(PathBuf::from);
            let path = option.cloned().or_else(set)?;
            Some(std::path::absolute(&path).map_err(|e| format!("{}: {e}", path.display())))
        };
        let config = place(options.config.as_ref(), "PORTALCAST_CONFIG").transpose()?;
        let data = place(options.data.as_ref(), "PORTALCAST_DATA").transpose()?;
        Ok(Places {
            config: config.unwrap_or_else(|| usual.join("portalcast.env")),
            data: data.unwrap_or_else(|| usual.join("data")),
            log_file: place(options.log_file.as_ref(), "PORTALCAST_LOG_FILE").transpose()?,
        })
    }

    fn first_run(&self) -> PathBuf {
        self.config.with_file_name("FIRST-RUN.txt")
    }
}

/// Where a package keeps its files when nothing says where. The Linux packages say it.
fn usual_folder(env: Env<'_>) -> PathBuf {
    let set = |name: &str| env(name).filter(|set| !set.is_empty()).map(PathBuf::from);
    let home = || std::env::home_dir().unwrap_or_default();
    if cfg!(windows) {
        let shared = set("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        shared.join("PortalCast")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/PortalCast")
    } else {
        let shared = set("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share"));
        shared.join("portalcast")
    }
}

// ── the settings file ───────────────────────────────────────────────────────────

const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };

fn settings_text(secret: &str) -> String {
    format!(
        "# PortalCast Server configuration. Restart the server after editing.
# Full list of settings: https://github.com/dhrumilshukla258/portalcast-server/blob/main/.env.example

PORT=3000
NODE_ENV=production
JWT_SECRET={secret}

# The admin account is created in the browser on the first visit (like Jellyfin's setup).
# Optional recovery sign-in that always works: set both and restart.
# ADMIN_EMAIL=
# ADMIN_PASSWORD=

# Optional
# TMDB_API_READ_TOKEN=      (posters, backdrops, genres for Discover)
# GOOGLE_CLIENT_ID=         (Sign in with Google)
# OPENSUBTITLES_API_KEY=    (subtitle search)
# PUBLIC_BASE_URL=          (external URL when behind a reverse proxy)
"
    )
}

fn first_run_text(config: &Path) -> String {
    format!(
        "PortalCast Server — first run

Open http://localhost:3000 now and create your admin account there.
The first person to open the page creates it, so do it right after installing.
Then Admin > Overview walks you through the rest: your IPTV provider, Jellyfin,
artwork (TMDB), subtitles, users and the apps.

Settings file: {}
",
        config.display()
    )
}

/// To write files that only the server's own user reads.
fn private() -> std::fs::OpenOptions {
    let mut options = File::options();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Makes the data folder, and the settings file when there is none. Whether it was made.
fn first_run(places: &Places) -> Result<bool, String> {
    let said = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    std::fs::create_dir_all(&places.data).map_err(|e| said(&places.data, e))?;
    if places.config.is_file() {
        return Ok(false);
    }
    if let Some(folder) = places.config.parent() {
        std::fs::create_dir_all(folder).map_err(|e| said(folder, e))?;
    }
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|e| format!("the system's random source: {e}"))?;
    let secret: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let write = |options: &std::fs::OpenOptions, path: &Path, text: &str| {
        let text = text.replace('\n', LINE_END);
        let written = options.open(path).and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        });
        written.map_err(|e| said(path, e))
    };
    // The note first: a file of settings says that the first run is over.
    let note = first_run_text(&places.config);
    write(
        private().create(true).truncate(true),
        &places.first_run(),
        &note,
    )?;
    // Whole or not at all: a file cut short by a power loss would be taken for the settings from then on.
    let mut part = places.config.clone().into_os_string();
    part.push(".tmp");
    let part = PathBuf::from(part);
    write(
        private().create(true).truncate(true),
        &part,
        &settings_text(&secret),
    )?;
    std::fs::rename(&part, &places.config).map_err(|e| said(&places.config, e))?;
    Ok(true)
}

/// `NAME=value` lines, a value in quotes without them. Not as env_file.rs: here a `#` in a value belongs to it, as it
/// always did in this file.
fn parse(text: &str) -> Vec<(String, String)> {
    let one = |line: &str| {
        let line = js_trim(line);
        let (name, value) = line.split_once('=')?;
        let (name, value) = (js_trim(name), js_trim(value));
        let inner = |quote: char| {
            let rest = value.strip_prefix(quote)?;
            // A quote alone is both, and nothing is in it.
            if rest.is_empty() {
                Some(rest)
            } else {
                rest.strip_suffix(quote)
            }
        };
        let value = inner('"').or_else(|| inner('\'')).unwrap_or(value);
        // No environment can hold a NUL.
        let is_right = !name.is_empty() && !line.starts_with('#') && !line.contains('\0');
        is_right.then(|| (name.to_string(), value.to_string()))
    };
    text.lines().filter_map(one).collect()
}

/// What the server gets, over what this process's environment has: the presets, and over them the file.
fn environment(file: Vec<(String, String)>, database: &Path) -> BTreeMap<String, OsString> {
    let mut all: BTreeMap<String, OsString> = BTreeMap::new();
    all.insert("NODE_ENV".into(), "production".into());
    all.insert("PORTALCAST_ALONE".into(), "1".into());
    all.insert(DATABASE.into(), database.into());
    all.extend(file.into_iter().map(|(name, value)| (name, value.into())));
    all
}

/// On Windows `Port` and `PORT` are one variable. Of names that differ only in case the first in the order of their
/// letters counts, capitals before small ones, as Node did it for the server: a preset stays, and so does what the
/// environment has under such a name.
fn without_case(
    all: BTreeMap<String, OsString>,
    environment: &[String],
) -> BTreeMap<String, OsString> {
    let mut one: BTreeMap<String, OsString> = BTreeMap::new();
    for (name, value) in all {
        let capitals = name.to_uppercase();
        let is_later = environment
            .iter()
            .any(|known| *known < name && known.to_uppercase() == capitals);
        if !is_later {
            one.entry(capitals).or_insert(value);
        }
    }
    one
}

/// Where a relative path (or none) of the settings file led when the server ran in `app`, if a database is there.
fn database_before(set: &OsStr, folder: &Path) -> Option<PathBuf> {
    let app = folder.join("app");
    if set.is_empty() {
        let names = ["database.db", "database.sqlite"];
        return names
            .map(|name| app.join(name))
            .into_iter()
            .find(|path| path.exists());
    }
    let set = Path::new(set);
    if set.is_absolute() {
        return None;
    }
    // Step by step: `app` itself may be gone, and `..` could not leave it then.
    let mut path = app;
    for part in set.components() {
        match part {
            Component::ParentDir => {
                path.pop();
            }
            Component::CurDir => {}
            other => path.push(other),
        }
    }
    path.exists().then_some(path)
}

/// The database a server in `folder` would open for this path (db.rs), when it is not there.
fn missing_database(set: &OsStr, folder: &Path) -> Option<PathBuf> {
    let mut path = folder.join(set);
    if set.is_empty() && folder.join("database.sqlite").exists() {
        return None;
    }
    if path.is_dir() {
        path.push("database.db");
    }
    (!path.exists()).then_some(path)
}

// ── the start ───────────────────────────────────────────────────────────────────

/// None: no option was given, go on as ever. To be called before anything reads the environment.
pub fn take() -> Option<ExitCode> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    Some(match Options::read(&arguments)? {
        Ok(options) => launch(&options).unwrap_or_else(|why| {
            eprintln!("[launcher] {why}");
            ExitCode::FAILURE
        }),
        Err(why) => {
            eprintln!("{why}\n\n{HELP}");
            ExitCode::from(2)
        }
    })
}

fn launch(options: &Options) -> Result<ExitCode, String> {
    if options.help {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    if options.version {
        println!("PortalCast Server {}", crate::front::VERSION);
        return Ok(ExitCode::SUCCESS);
    }
    let env = |name: &str| std::env::var_os(name);
    let places = Places::of(options, &env, &usual_folder(&env))?;
    let is_new = first_run(&places)?;
    let config = places.config.display();
    if options.init_config {
        let done = if is_new { "Created" } else { "Kept existing" };
        println!("{done} config: {config}");
        println!("Data directory: {}", places.data.display());
        return Ok(ExitCode::SUCCESS);
    }
    let text = std::fs::read(&places.config).map_err(|e| format!("{config}: {e}"))?;
    let file = parse(&String::from_utf8_lossy(&text));
    let program = std::env::current_exe().map_err(|e| format!("the program's own path: {e}"))?;
    let folder = folder_of(&program);
    let usual_database = places.data.join("database.db");
    let mut set = environment(file, &usual_database);
    if cfg!(windows) {
        let names = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
        set = without_case(set, &names.collect::<Vec<_>>());
    }
    let before = folder
        .as_deref()
        .and_then(|folder| database_before(&set[DATABASE], folder));
    if let Some(before) = before {
        set.insert(DATABASE.into(), before.into());
    }
    let is_database_named = set[DATABASE] != usual_database;
    let missing = folder.clone().or_else(|| std::env::current_dir().ok());
    let missing = missing
        .filter(|_| is_database_named)
        .and_then(|folder| missing_database(&set[DATABASE], &folder));

    let given = |name: &str| set.get(name).cloned().or_else(|| env(name));
    let shown = |name: &str| given(name).map(|value| value.to_string_lossy().into_owned());
    let database = shown(DATABASE).unwrap_or_default();
    let port = shown("PORT").unwrap_or_else(|| "3000".into());
    let own_folder = given("ZONEINFO").filter(|folder| !folder.is_empty());
    let mut folders: Vec<PathBuf> = own_folder.into_iter().map(PathBuf::from).collect();
    folders.extend(zone_folders());
    let tz = shown("TZ");
    let mut zone = Zone::of(tz.as_deref(), &folders);
    // Windows has no zone files to read a city's name from: the PC's own zone, instead of no start.
    let is_zone_unread = cfg!(windows) && tz.is_some() && zone.is_err();
    if is_zone_unread {
        set.remove("TZ");
        zone = Ok(Zone::nearest());
    }

    let output = Output::new(
        places.log_file.clone(),
        zone.unwrap_or_else(|_| Zone::nearest()),
    );
    if is_new {
        let note = places.first_run();
        output.say(&format!(
            "First run: sign-in details written to {}",
            note.display()
        ));
    }
    if is_zone_unread {
        output.say("TZ needs zone files on Windows (ZONEINFO): the PC's own time zone counts");
    }
    if is_database_named {
        let data = places.data.display();
        output.say(&format!(
            "The database is the one SQLITE_DB_PATH in the settings file names, not the one in {data}"
        ));
    }
    if let Some(missing) = missing {
        let missing = missing.display();
        output.say(&format!(
            "No database is at {missing}, where SQLITE_DB_PATH in the settings file leads: a new one is made there. \
             If yours is elsewhere, stop the server and write its whole path there"
        ));
    }
    output.say(&format!(
        "config {config} | database {database} | http://localhost:{port}"
    ));

    let command = move || {
        let mut command = Command::new(&program);
        command.envs(&set);
        if is_zone_unread {
            command.env_remove("TZ");
        }
        if let Some(folder) = &folder {
            command.current_dir(folder);
        }
        command
    };
    #[cfg(unix)]
    if !(options.keep || options.stop_on_stdin_end || places.log_file.is_some()) {
        let error = std::os::unix::process::CommandExt::exec(&mut command());
        return Err(format!("the server does not start: {error}"));
    }
    let watch = Watch {
        command: &command,
        output: Arc::new(output),
        keep: options.keep,
        pause,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    Ok(runtime.block_on(watch.run(asked_to_stop(options.stop_on_stdin_end))))
}

/// The program's folder, when the web app is in it.
fn folder_of(program: &Path) -> Option<PathBuf> {
    // A link in /usr/bin leads to it. Windows would answer with a path of another form.
    let real = if cfg!(unix) {
        std::fs::canonicalize(program).ok()
    } else {
        None
    };
    let folder = real.as_deref().unwrap_or(program).parent()?;
    let has_web_app = folder.join("public").is_dir();
    has_web_app.then(|| folder.to_path_buf())
}

// ── what is said, and the log ───────────────────────────────────────────────────

struct Output {
    file: Option<Mutex<LogFile>>,
    zone: Zone,
}

impl Output {
    /// A log that cannot be written never stops the server.
    fn new(path: Option<PathBuf>, zone: Zone) -> Output {
        let file = path.map(|path| {
            let mut file = LogFile::new(path, LOG_LIMIT);
            if let Err(error) = file.open() {
                let path = file.path.display();
                eprintln!("[launcher] cannot write the log {path}: {error}");
            }
            Mutex::new(file)
        });
        Output { file, zone }
    }

    fn say(&self, what: &str) {
        self.pass(format!("[launcher] {what}\n").as_bytes(), false);
    }

    /// A line: as it is on the console, with the local time in the file.
    fn pass(&self, line: &[u8], is_error: bool) {
        // Nobody may be listening.
        let _ = if is_error {
            std::io::stderr().write_all(line)
        } else {
            std::io::stdout().write_all(line)
        };
        if let Some(file) = &self.file {
            let mut entry = self.stamp(crate::time::now_ms()).into_bytes();
            entry.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                entry.push(b'\n');
            }
            let mut file = file.lock().unwrap_or_else(PoisonError::into_inner);
            file.write(&entry);
        }
    }

    fn stamp(&self, now: u64) -> String {
        let at = self.zone.fields(i64::try_from(now).unwrap_or(0));
        format!(
            "{}-{:02}-{:02} {:02}:{:02}:{:02} ",
            at.year, at.month, at.day, at.hour, at.minute, at.second
        )
    }
}

struct LogFile {
    path: PathBuf,
    limit: u64,
    file: Option<File>,
    /// Bytes in it; after a turn that failed, since that.
    size: u64,
}

impl LogFile {
    fn new(path: PathBuf, limit: u64) -> LogFile {
        LogFile {
            path,
            limit,
            file: None,
            size: 0,
        }
    }

    fn open(&mut self) -> std::io::Result<()> {
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let file = File::options().create(true).append(true).open(&self.path)?;
        self.size = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }

    /// A line that cannot be written is lost; the next one tries again.
    fn write(&mut self, entry: &[u8]) {
        if self.size >= self.limit {
            self.turn();
        }
        if self.file.is_none() && self.open().is_err() {
            return;
        }
        if let Some(file) = &mut self.file
            && file.write_all(entry).is_ok()
        {
            self.size += entry.len() as u64;
        }
    }

    fn turn(&mut self) {
        // Windows renames no file that is open here.
        self.file = None;
        let mut before = self.path.clone().into_os_string();
        before.push(".1");
        let is_turned = std::fs::rename(&self.path, before).is_ok();
        if self.open().is_ok() && !is_turned {
            self.size = 0;
        }
    }
}

// ── watching the server ─────────────────────────────────────────────────────────

struct Watch<'a> {
    command: &'a dyn Fn() -> Command,
    output: Arc<Output>,
    keep: bool,
    pause: fn(u32) -> Duration,
}

/// Before the next start, after so many short runs in a row.
fn pause(failures: u32) -> Duration {
    // 64 s is over the longest already.
    let seconds = 1u64 << failures.saturating_sub(1).min(6);
    Duration::from_secs(seconds.min(LONGEST_PAUSE))
}

impl Watch<'_> {
    /// Until `asked` says why it is to stop, or, without `keep`, the server ends.
    async fn run(&self, asked: impl Future<Output = &'static str>) -> ExitCode {
        let mut asked = std::pin::pin!(asked);
        let mut failures = 0;
        loop {
            let begun = Instant::now();
            let (how, code) = match Server::start(self) {
                Ok(mut server) => {
                    let ended = tokio::select! {
                        why = &mut asked => Err(why),
                        status = server.child.wait() => Ok(status),
                    };
                    let status = match ended {
                        Ok(status) => status,
                        Err(why) => {
                            self.output.say(&format!("stopping ({why})"));
                            server.stop().await;
                            return ExitCode::SUCCESS;
                        }
                    };
                    server.last_lines().await;
                    match status {
                        Ok(status) => (status.to_string(), status.code()),
                        Err(error) => (error.to_string(), None),
                    }
                }
                Err(error) => (error.to_string(), None),
            };
            if !self.keep {
                self.output.say(&format!("server exited ({how})"));
                let code = code.and_then(|code| u8::try_from(code).ok());
                return ExitCode::from(code.unwrap_or(1));
            }
            failures = if begun.elapsed() > STEADY {
                1
            } else {
                failures + 1
            };
            let pause = (self.pause)(failures);
            let seconds = pause.as_secs();
            self.output
                .say(&format!("server exited ({how}); restarting in {seconds} s"));
            tokio::select! {
                why = &mut asked => {
                    self.output.say(&format!("stopping ({why})"));
                    return ExitCode::SUCCESS;
                }
                () = tokio::time::sleep(pause) => {}
            }
        }
    }
}

struct Server {
    child: Child,
    /// Held here: tokio's `wait` closes a child's stdin, and the server stops when it closes.
    pipe: Option<ChildStdin>,
    lines: Vec<JoinHandle<()>>,
}

impl Server {
    fn start(watch: &Watch<'_>) -> std::io::Result<Server> {
        let mut command = (watch.command)();
        command.env(STOP_WITH_STDIN, "1").stdin(Stdio::piped());
        if watch.output.file.is_some() {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()?;
        let pipe = child.stdin.take();
        let mut lines = Vec::new();
        if let Some(from) = child.stdout.take() {
            lines.push(tokio::spawn(pass_on(from, false, watch.output.clone())));
        }
        if let Some(from) = child.stderr.take() {
            lines.push(tokio::spawn(pass_on(from, true, watch.output.clone())));
        }
        Ok(Server { child, pipe, lines })
    }

    async fn stop(mut self) {
        drop(self.pipe.take());
        let ended = tokio::time::timeout(PATIENCE, self.child.wait()).await;
        if ended.is_err() {
            let _ = self.child.kill().await;
        }
        self.last_lines().await;
    }

    async fn last_lines(self) {
        let lines = self.lines;
        let all = async {
            for each in lines {
                let _ = each.await;
            }
        };
        let _ = tokio::time::timeout(LAST_LINES, all).await;
    }
}

async fn pass_on(from: impl AsyncRead + Unpin, is_error: bool, output: Arc<Output>) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut part = (&mut from).take(LONGEST_LINE);
        match part.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => output.pass(&line, is_error),
        }
    }
}

// ── when to stop ────────────────────────────────────────────────────────────────

/// Ends when stdin does. The thread that waits for it ends with the process.
async fn stdin_ended() {
    let (tell, told) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut rest = [0; 256];
        let mut input = std::io::stdin();
        loop {
            match input.read(&mut rest) {
                Ok(n) if n > 0 => {}
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                _ => break,
            }
        }
        let _ = tell.send(());
    });
    let _ = told.await;
}

/// For the server: ends when the process that watches it closes its stdin or is gone. Never without such a one.
pub async fn stop_asked() {
    if std::env::var_os(STOP_WITH_STDIN).as_deref() != Some(OsStr::new("1")) {
        std::future::pending::<()>().await;
    }
    stdin_ended().await;
}

/// For the process that watches. Answers why.
async fn asked_to_stop(with_stdin: bool) -> &'static str {
    let app = async {
        if !with_stdin {
            std::future::pending::<()>().await;
        }
        stdin_ended().await;
    };
    tokio::select! {
        () = app => "the app closed",
        name = signal() => name,
    }
}

#[cfg(unix)]
async fn signal() -> &'static str {
    use tokio::signal::unix::SignalKind;
    async fn one(kind: SignalKind) {
        match tokio::signal::unix::signal(kind) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    }
    tokio::select! {
        () = one(SignalKind::interrupt()) => "SIGINT",
        () = one(SignalKind::terminate()) => "SIGTERM",
        () = one(SignalKind::hangup()) => "SIGHUP",
    }
}

#[cfg(not(unix))]
async fn signal() -> &'static str {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
    "Ctrl+C"
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: [&str; 8] = [
        "--config",
        "--data",
        "--init-config",
        "--log-file",
        "--keep",
        "--stop-on-stdin-end",
        "--version",
        "--help",
    ];

    fn options(words: &[&str]) -> Option<Result<Options, String>> {
        Options::read(&words.iter().map(OsString::from).collect::<Vec<_>>())
    }

    fn own_folder(name: &str) -> PathBuf {
        let name = format!("pc-launch-{name}-{}", std::process::id());
        let folder = crate::db::test_folder().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    fn nothing(_: &str) -> Option<OsString> {
        None
    }

    #[test]
    fn options_are_read_and_nothing_happens_without() {
        assert_eq!(options(&[]), None);
        assert_eq!(options(&["catalog-build", "x"]), None);
        let got = options(&["--config", "a b", "--data", "d", "--keep"]);
        let want = Options {
            config: Some("a b".into()),
            data: Some("d".into()),
            keep: true,
            ..Options::default()
        };
        assert_eq!(got, Some(Ok(want)));
        let got = options(&["--data=/x=y"]).unwrap().unwrap();
        assert_eq!(got.data, Some("/x=y".into()));
        for wrong in [
            &["--config"][..],
            &["--data", "--keep"],
            &["--log-file", ""],
            &["--keep", "--kep"],
            &["--dta=/x"],
            &["--dta", "/x"],
            &["--data="],
            &["--keep=1"],
            &["--keep", "x"],
        ] {
            assert!(options(wrong).unwrap().is_err(), "{wrong:?}");
        }
        // Each is in the help, and is right either with a path or alone.
        for option in OPTIONS {
            assert!(HELP.contains(option), "{option}");
            let with_path = options(&[option, "x"]).unwrap().is_ok();
            let alone = options(&[option]).unwrap().is_ok();
            assert_ne!(with_path, alone, "{option}");
        }
    }

    #[test]
    fn an_option_wins_over_the_environment_for_places() {
        let usual = std::path::absolute("usual").unwrap();
        let env = |name: &str| match name {
            "PORTALCAST_CONFIG" => Some("from-env".into()),
            "PORTALCAST_DATA" => Some(OsString::new()),
            _ => None,
        };
        let none = Options::default();
        let places = Places::of(&none, &env, &usual).unwrap();
        assert_eq!(places.config, std::path::absolute("from-env").unwrap());
        assert_eq!(places.data, usual.join("data"));
        assert_eq!(places.log_file, None);
        let said = Options {
            config: Some("said".into()),
            ..none
        };
        let places = Places::of(&said, &env, &usual).unwrap();
        assert_eq!(places.config, std::path::absolute("said").unwrap());
    }

    #[test]
    fn the_settings_file_is_read_as_it_always_was() {
        let text = "\u{feff}# A=1\r\nPORT = 4000\r\nADMIN_PASSWORD=a#b c\nB=\"x=y\"\nC='z'\nD=\"\nE=\n=f\nno line\n  G=1  \n";
        let got = parse(text);
        let got: Vec<(&str, &str)> = got.iter().map(|(n, v)| (&**n, &**v)).collect();
        let want = [
            ("PORT", "4000"),
            ("ADMIN_PASSWORD", "a#b c"),
            ("B", "x=y"),
            ("C", "z"),
            ("D", ""),
            ("E", ""),
            ("G", "1"),
        ];
        assert_eq!(got, want);
    }

    /// Each pair of the table in the module's comment.
    #[test]
    fn who_wins_over_whom() {
        let usual = std::path::absolute("usual").unwrap();
        let whole = |path: &str| std::path::absolute(path).unwrap();
        let env = |name: &str| {
            name.starts_with("PORTALCAST_")
                .then(|| OsString::from(name))
        };
        let said = Options {
            config: Some("c".into()),
            data: Some("d".into()),
            log_file: Some("l".into()),
            ..Options::default()
        };
        let none = Options::default();
        let of = |config: PathBuf, data: PathBuf, log_file: Option<PathBuf>| Places {
            config,
            data,
            log_file,
        };
        assert_eq!(
            Places::of(&said, &env, &usual),
            Ok(of(whole("c"), whole("d"), Some(whole("l"))))
        );
        assert_eq!(
            Places::of(&none, &env, &usual),
            Ok(of(
                whole("PORTALCAST_CONFIG"),
                whole("PORTALCAST_DATA"),
                Some(whole("PORTALCAST_LOG_FILE"))
            ))
        );
        assert_eq!(
            Places::of(&none, &nothing, &usual),
            Ok(of(usual.join("portalcast.env"), usual.join("data"), None))
        );

        // What is in `all` replaces what the environment has; what is not there stays the environment's.
        let database = Path::new("data").join("database.db");
        let all = environment(vec![], &database);
        let names: Vec<&str> = all.keys().map(|name| &**name).collect();
        assert_eq!(names, ["NODE_ENV", "PORTALCAST_ALONE", DATABASE]);
        assert_eq!(all[DATABASE], database);
        assert_eq!(all["NODE_ENV"], "production");
        assert_eq!(all["PORTALCAST_ALONE"], "1");
        let file =
            "PORT=4000\nNODE_ENV=x\nPORTALCAST_ALONE=0\nSQLITE_DB_PATH=/big/my.db\nPORT=4001";
        let all = environment(parse(file), &database);
        for (name, value) in [
            ("PORT", "4001"),
            ("NODE_ENV", "x"),
            ("PORTALCAST_ALONE", "0"),
            (DATABASE, "/big/my.db"),
        ] {
            assert_eq!(all[name], value, "{name}");
        }
    }

    #[test]
    fn a_database_beside_the_old_server_is_found() {
        let folder = own_folder("before");
        std::fs::create_dir_all(folder.join("app")).unwrap();
        let before = |set: &str| database_before(OsStr::new(set), &folder);
        assert_eq!(before(""), None);
        let sqlite = folder.join("app").join("database.sqlite");
        std::fs::write(&sqlite, "").unwrap();
        assert_eq!(before(""), Some(sqlite));
        assert_eq!(before("my.db"), None);
        for name in ["app/database.db", "app/my.db", "other.db"] {
            std::fs::write(folder.join(name), "").unwrap();
        }
        assert_eq!(before(""), Some(folder.join("app").join("database.db")));
        assert_eq!(before("./my.db"), Some(folder.join("app").join("my.db")));
        assert_eq!(before("../other.db"), Some(folder.join("other.db")));
        let whole = folder.join("other.db");
        assert_eq!(database_before(whole.as_os_str(), &folder), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_database_that_is_not_where_it_should_be_is_said() {
        let folder = own_folder("missing");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        let missing = |set: &str| missing_database(OsStr::new(set), &folder);
        assert_eq!(missing("my.db"), Some(folder.join("my.db")));
        assert_eq!(missing("sub"), Some(folder.join("sub").join("database.db")));
        assert_eq!(missing(""), Some(folder.join("").join("database.db")));
        std::fs::write(folder.join("database.sqlite"), "").unwrap();
        std::fs::write(folder.join("my.db"), "").unwrap();
        assert_eq!(missing(""), None);
        assert_eq!(missing("my.db"), None);
        let whole = folder.join("my.db");
        assert_eq!(missing_database(whole.as_os_str(), Path::new("x")), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn on_windows_the_case_of_a_name_does_not_count() {
        let file = parse("sqlite_db_path=/other.db\nport=1\nhome=x\nTz=UTC");
        let known = ["PORT".to_string(), "Home".into(), "tz".into()];
        let all = without_case(environment(file, Path::new("own.db")), &known);
        // The preset, and what the environment has in capitals, stay; the file's `Tz` comes before its `tz`.
        assert_eq!(all[DATABASE], "own.db");
        assert!(!all.contains_key("PORT") && !all.contains_key("HOME"));
        assert_eq!(all["TZ"], "UTC");
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn the_first_run_makes_the_files_once() {
        let folder = own_folder("first");
        let places = Places {
            config: folder.join("etc/portalcast.env"),
            data: folder.join("data"),
            log_file: None,
        };
        assert_eq!(first_run(&places), Ok(true));
        assert!(places.data.is_dir());
        let text = std::fs::read_to_string(&places.config).unwrap();
        let set = parse(&text);
        let names: Vec<&str> = set.iter().map(|(name, _)| &**name).collect();
        assert_eq!(names, ["PORT", "NODE_ENV", "JWT_SECRET"]);
        assert_eq!(set[2].1.len(), 64);
        let note = std::fs::read_to_string(places.first_run()).unwrap();
        assert!(note.contains(&*places.config.to_string_lossy()));
        #[cfg(unix)]
        for file in [&places.config, &places.first_run()] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // The second time everything stays.
        assert_eq!(first_run(&places), Ok(false));
        assert_eq!(std::fs::read_to_string(&places.config).unwrap(), text);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_log_turns_over_when_it_is_full() {
        let folder = own_folder("log");
        let path = folder.join("logs/server.log");
        let read = |name: &str| std::fs::read_to_string(folder.join("logs").join(name)).unwrap();
        let mut log = LogFile::new(path.clone(), 10);
        for line in ["one\n", "two\n", "three\n", "four\n"] {
            log.write(line.as_bytes());
        }
        assert_eq!(read("server.log.1"), "one\ntwo\nthree\n");
        assert_eq!(read("server.log"), "four\n");
        // Another start goes on with it; the part before goes when it is full again.
        let mut log = LogFile::new(path, 10);
        for line in ["fifth\n", "six\n"] {
            log.write(line.as_bytes());
        }
        assert_eq!(read("server.log.1"), "four\nfifth\n");
        assert_eq!(read("server.log"), "six\n");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn lines_have_the_local_time() {
        let output = Output::new(None, Zone::from_changes(19_800, &[]));
        assert_eq!(output.stamp(1_797_897_600_000), "2026-12-22 05:30:00 ");
    }

    #[test]
    fn the_pause_grows_to_a_minute() {
        let seconds = [1, 2, 3, 6, 7, 40, 100].map(|failures| pause(failures).as_secs());
        assert_eq!(seconds, [1, 2, 4, 32, 60, 60, 60]);
    }

    #[cfg(unix)]
    mod with_a_shell {
        use super::*;

        async fn run(
            script: &str,
            log: &Path,
            keep: bool,
            asked: impl Future<Output = &'static str>,
        ) -> (String, String) {
            let command = || {
                let mut command = Command::new("sh");
                command.args(["-c", script]);
                command
            };
            let watch = Watch {
                command: &command,
                output: Arc::new(Output::new(Some(log.to_path_buf()), Zone::utc())),
                keep,
                pause: |_| Duration::from_millis(1),
            };
            let code = watch.run(asked).await;
            (format!("{code:?}"), std::fs::read_to_string(log).unwrap())
        }

        #[tokio::test]
        async fn a_server_that_ends_gives_its_code_and_its_last_lines() {
            let folder = own_folder("ends");
            let script = "echo out; echo err >&2; printf end; exit 3";
            let (code, text) =
                run(script, &folder.join("log"), false, std::future::pending()).await;
            assert_eq!(code, format!("{:?}", ExitCode::from(3)));
            for line in [" out\n", " err\n", " end\n", "server exited"] {
                assert!(text.contains(line), "{text}");
            }
            std::fs::remove_dir_all(&folder).unwrap();
        }

        #[tokio::test]
        async fn a_server_is_kept_and_stops_when_its_stdin_ends() {
            let folder = own_folder("kept");
            std::fs::create_dir_all(&folder).unwrap();
            let runs = folder.join("runs");
            let shown = runs.display();
            // It ends twice by itself; the third waits for the end of its stdin.
            let script = format!(
                "echo run >> '{shown}'; [ $(wc -l < '{shown}') -lt 3 ] && exit 1; echo x > '{shown}.ready'; cat; echo clean"
            );
            let ready = folder.join("runs.ready");
            let asked = async {
                while !ready.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                "a test"
            };
            let begun = Instant::now();
            let (code, text) = run(&script, &folder.join("log"), true, asked).await;
            assert_eq!(code, format!("{:?}", ExitCode::SUCCESS));
            assert!(
                begun.elapsed() < PATIENCE,
                "it was ended instead of stopping"
            );
            assert_eq!(text.matches("restarting in").count(), 2, "{text}");
            assert!(text.contains("stopping (a test)") && text.contains(" clean\n"));
            std::fs::remove_dir_all(&folder).unwrap();
        }
    }
}
