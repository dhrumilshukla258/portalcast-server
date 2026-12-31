//! The client of an M3U profile (src/providers/m3u/provider.ts): a playlist link, and maybe one to an XMLTV
//! guide, in the place of a provider. It answers in the shape of the others, so all that asks them asks
//! this one. rust/tests/cases/provider-m3u-client.json records what Node downloads and answers.
//!
//! What must stay true:
//! - **The playlist is downloaded once a day** (looked at every hour, and when somebody asks), the guide
//!   every six hours when somebody asks for it. All who wait for a download share it. What fails is
//!   not asked for again for a while (provider_brake.rs), and what was there before stays.
//! - Without a playlist, or without the guide it names, the answer is a failure, not an empty list: whoever
//!   stores answers would store that.
//! - The library is kept in the file Node keeps it in, so a restart, or a switch to the other side,
//!   downloads nothing.
//! - **A file is read as it comes**, never held whole, and read and packed away from the threads that serve
//!   requests. It may say nothing for two minutes, in the middle too, where Node waits for ever.
//! - **Links hold the account.** The one in the address (`http://user:password@…`) goes to that host as
//!   `Authorization` and nowhere else. No Debug, and the log has numbers and reasons only.
//! - It has no session: a second download disturbs nobody. So it has a start-up value of its own
//!   (`PORTALCAST_M3U=rust`, provider_side.rs), and can move to Rust and back at any time.
//!
//! Otherwise than Node:
//! - The same profile saved again keeps its library and guide; only the waits end.
//! - Only gzip is asked for, and recognised by the file's first bytes, whatever the headers say.
//! - `data:` links are not read.

use crate::provider_brake::{Brake, Failure};
use crate::provider_counts::Counts;
use crate::provider_door::{self, Op, ProviderDoor};
use crate::provider_ids::portal_id;
use crate::provider_json::quoted;
use crate::provider_m3u_parse::{self as playlist, Episode, Group, Library, Movie, Show};
use crate::provider_pace::{Clock, locked};
use crate::provider_profile::{Kind, Profile};
use crate::provider_stalker::{
    Given, Got, LinkAsk, Told, answer_of, door_answer, own_id, shared, under_way,
};
use crate::provider_values::{Js, as_number, is_true, template, text_of};
use crate::provider_wire::{Broken, Download, Downloads, Param, Trouble, WireAsk, header_text};
use crate::provider_xmltv::{self as xmltv, Guide};
use crate::provider_xtream::{PAGE, TitleAsk, given, key_of_name, page_of, slice_of};
use crate::upstream::Facts;
use bytes::Bytes;
use flate2::write::MultiGzDecoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use url::Url;

/// Many services answer only players they know.
const AGENT: &str = "VLC/3.0.20 LibVLC/3.0.20";
const HOUR_MS: u64 = 3600 * 1000;
const DAY_MS: u64 = 24 * HOUR_MS;
const GUIDE_MS: u64 = 6 * HOUR_MS;
/// The most a file may hold, unpacked.
const MAX_PLAYLIST: usize = 512 << 20;
const MAX_GUIDE: usize = 1 << 30;
const SILENT_MS: u64 = 120_000;
const GZIP: [u8; 2] = [0x1f, 0x8b];

// ---- files ----------------------------------------------------------------------------------------

/// Why a file could not be had.
#[derive(Clone, Copy, Debug)]
enum NoFile {
    Broken(Broken),
    Status(u16),
    Unread(&'static str),
    /// The profile was switched meanwhile.
    Unwanted,
}

const TOO_LARGE: NoFile = NoFile::Unread("larger than it may be");

impl NoFile {
    fn failure(self) -> Failure {
        match self {
            NoFile::Status(status) if status < 500 => Failure::Refused,
            _ => Failure::Away,
        }
    }

    /// For the log: a reason or a number, never an address.
    fn text(self) -> String {
        match self {
            NoFile::Broken(broken) => format!("{broken:?}"),
            NoFile::Status(status) => format!("status {status}"),
            NoFile::Unread(why) => why.to_string(),
            NoFile::Unwanted => "another profile".to_string(),
        }
    }
}

/// Reads a text as it comes.
trait Takes {
    fn take(&mut self, piece: &[u8]);
}

impl Takes for playlist::Reader {
    fn take(&mut self, piece: &[u8]) {
        self.push(piece);
    }
}

impl Takes for xmltv::Reader {
    fn take(&mut self, piece: &[u8]) {
        self.push(piece);
    }
}

/// A reader that gets no more than `left` bytes.
struct Within<T> {
    to: T,
    left: usize,
    is_over: bool,
}

impl<T: Takes> Write for Within<T> {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        let Some(left) = self.left.checked_sub(piece.len()) else {
            self.is_over = true;
            return Err(io::Error::other("too large"));
        };
        self.left = left;
        self.to.take(piece);
        Ok(piece.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Gives the file to `to`, unpacked when it is gzip. Blocks until the last piece has come.
fn read_all<T: Takes>(
    download: Download,
    to: T,
    most: usize,
    is_wanted: &dyn Fn() -> bool,
) -> Result<T, NoFile> {
    let mut pieces = download.pieces;
    let mut next = || match pieces.blocking_recv() {
        _ if !is_wanted() => Err(NoFile::Unwanted),
        None => Ok(None),
        Some(Err(broken)) => Err(NoFile::Broken(broken)),
        Some(Ok(piece)) => Ok(Some(piece)),
    };
    let mut first = Vec::new();
    while first.len() < GZIP.len() {
        match next()? {
            Some(piece) => first.extend_from_slice(&piece),
            None => break,
        }
    }
    let mut plain = Within {
        to,
        left: most,
        is_over: false,
    };
    if !first.starts_with(&GZIP) {
        plain.write_all(&first).map_err(|_| TOO_LARGE)?;
        while let Some(piece) = next()? {
            plain.write_all(&piece).map_err(|_| TOO_LARGE)?;
        }
        return Ok(plain.to);
    }
    let mut packed = MultiGzDecoder::new(plain);
    let mut piece = Some(Bytes::from(first));
    while let Some(bytes) = piece {
        if packed.write_all(&bytes).is_err() {
            return Err(if packed.get_ref().is_over {
                TOO_LARGE
            } else {
                NoFile::Unread("damaged gzip")
            });
        }
        piece = next()?;
    }
    let plain = packed.finish();
    let plain = plain.map_err(|_| NoFile::Unread("gzip that is cut short"))?;
    Ok(plain.to)
}

/// decodeURIComponent, as bytes; a `%` that begins nothing stays.
fn opened(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = text.get(at + 1..at + 3).filter(|_| bytes[at] == b'%');
        let hex = hex.filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    out
}

/// The link without the account in it, and that as `Authorization` has it. None: no web address.
fn parted(link: &str) -> Option<(String, Option<String>)> {
    let mut url = Url::parse(link).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if url.username().is_empty() && url.password().is_none() {
        return Some((link.to_string(), None));
    }
    let mut account = opened(url.username());
    account.push(b':');
    account.extend(opened(url.password().unwrap_or_default()));
    let account = format!("Basic {}", crate::crypto::base64(&account));
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some((url.to_string(), Some(account)))
}

/// m3u/provider.ts: `<data>/m3u/library-<the link's hash>.json`.
fn file_of(data: &Path, link: &str) -> PathBuf {
    let hash = Sha256::digest(link.as_bytes());
    let hash: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
    data.join("m3u").join(format!("library-{hash}.json"))
}

/// As Node does: whole beside the old one, then in its place.
fn save(library: &Library, file: &Path) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let beside = file.with_extension("json.tmp");
    let mut out = io::BufWriter::new(std::fs::File::create(&beside)?);
    library.write(&mut out)?;
    // On the disk before it has its name: else a power loss may leave an empty file under it.
    out.into_inner()?.sync_all()?;
    std::fs::rename(beside, file)
}

// ---- answers --------------------------------------------------------------------------------------

/// A library, and the order of its names, made when somebody first asks for it.
struct Shelf {
    library: Library,
    movies_by_name: OnceLock<Box<[u32]>>,
    shows_by_name: OnceLock<Box<[u32]>>,
}

fn by_name<'a>(names: impl Iterator<Item = &'a str>) -> Box<[u32]> {
    let mut all: Vec<(Box<[u8]>, u32)> = names.map(key_of_name).zip(0..).collect();
    // Equal names stay in their order.
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all.into_iter().map(|(_, row)| row).collect()
}

/// `value ? String(value) : undefined`.
fn filled(value: Js<'_>) -> Result<Option<String>, Trouble> {
    is_true(value).then(|| template(value)).transpose()
}

/// `Number(page) || 1`: what is no number is the first page (slice_of takes none for it).
fn number_of_page(page: Js<'_>) -> Js<'_> {
    let number = as_number(page);
    page.filter(|_| !number.is_nan() && number != 0.0)
}

/// An id as the library writes it.
fn plain_id(text: &str) -> Option<u64> {
    let id: u64 = text.parse().ok()?;
    (id.to_string() == text).then_some(id)
}

/// `{js: {cmd}}`.
fn link_json(cmd: &str) -> String {
    format!("{{\"js\":{{\"cmd\":{}}}}}", quoted(cmd))
}

fn genres(library: &Library, groups: &[Group]) -> String {
    let groups = groups.iter().map(|group| {
        let title = quoted(library.text(group.title));
        let id = group.id;
        format!(r#"{{"id":"{id}","title":{title},"number":0,"alias":{title},"censored":0}}"#)
    });
    let groups: Vec<String> = groups.collect();
    format!("{{\"js\":[{}]}}", groups.join(","))
}

/// A title: its name, address and picture, and `more` fields after those every one has.
fn title(id: u64, texts: [&str; 3], group: u64, more: &str) -> String {
    let [name, cmd, logo] = texts.map(quoted);
    format!(
        r#"{{"id":"{id}","name":{name},"cmd":{cmd},"screenshot_uri":{logo},"category_id":"{group}","time":0,"rating_imdb":"0"{more}}}"#
    )
}

/// Which titles a list is asked for, and in which order.
struct Pick {
    /// Some(None): a category no library has.
    category: Option<Option<u64>>,
    search: Option<String>,
    is_by_name: bool,
}

impl Pick {
    fn of(ask: &TitleAsk) -> Result<Pick, Trouble> {
        let category = filled(ask.category.as_deref())?;
        let category = category.filter(|category| category != "*" && category != "0");
        let search = ask.search.as_deref().filter(|search| is_true(Some(search)));
        let search = search.map(|search| text_of(Some(search))).transpose()?;
        let sort = filled(ask.sort.as_deref())?.unwrap_or_default();
        Ok(Pick {
            category: category.map(|category| plain_id(&category)),
            search: search.map(|search| search.to_lowercase()),
            is_by_name: ["alphabetic", "name"]
                .iter()
                .any(|by| sort.eq_ignore_ascii_case(by)),
        })
    }

    /// The rows of a page, and how many there are in all. `about`: a row's group and name.
    fn page<'a>(
        &self,
        len: usize,
        by_name: impl FnOnce() -> &'a [u32],
        about: impl Fn(usize) -> (u64, &'a str),
        page: Js<'_>,
    ) -> (usize, Vec<usize>) {
        let order = self.is_by_name.then(by_name);
        let row = |at: usize| order.map_or(at, |order| order[at] as usize);
        if self.category.is_none() && self.search.is_none() {
            return (len, slice_of(len, page).map(row).collect());
        }
        let is_in = |row: &usize| {
            let (group, name) = about(*row);
            let is_named = |search: &String| name.to_lowercase().contains(search);
            self.category.is_none_or(|wanted| wanted == Some(group))
                && self.search.as_ref().is_none_or(is_named)
        };
        let rows: Vec<usize> = (0..len).map(row).filter(is_in).collect();
        (rows.len(), rows[slice_of(rows.len(), page)].to_vec())
    }
}

/// A page of a list, as every answer with titles has it.
fn titles(total: usize, titles: impl Iterator<Item = String>) -> String {
    let titles: Vec<String> = titles.collect();
    page_of(total, PAGE as usize, &titles)
}

/// All there is, on one page.
fn whole(titles: impl Iterator<Item = String>) -> String {
    let titles: Vec<String> = titles.collect();
    page_of(titles.len(), titles.len(), &titles)
}

impl Shelf {
    fn new(library: Library) -> Shelf {
        Shelf {
            library,
            movies_by_name: OnceLock::new(),
            shows_by_name: OnceLock::new(),
        }
    }

    fn channels(&self) -> String {
        let library = &self.library;
        let text = |span| quoted(library.text(span));
        whole(library.channels.iter().enumerate().map(|(i, c)| {
            format!(
                r#"{{"id":"{}","name":{},"cmd":{},"number":{},"logo":{},"tv_genre_id":"{}","censored":"0"}}"#,
                c.id,
                text(c.name),
                text(c.url),
                i + 1,
                text(c.logo),
                library.live_groups[c.group as usize].id
            )
        }))
    }

    fn group_of(&self, show: &Show) -> u64 {
        self.library.series_groups[show.group as usize].id
    }

    fn movie(&self, movie: &Movie) -> String {
        let library = &self.library;
        let texts = [movie.name, movie.url, movie.logo].map(|span| library.text(span));
        let group = library.movie_groups[movie.group as usize].id;
        title(movie.id, texts, group, "")
    }

    fn show(&self, show: &Show) -> String {
        let library = &self.library;
        let texts = [library.text(show.name), "", library.text(show.logo)];
        let more = r#","series":[],"is_series":1"#;
        title(show.id, texts, self.group_of(show), more)
    }

    fn season(&self, show: &Show, number: u32) -> String {
        let name = format!("Season {number}");
        let texts = [&*name, "", self.library.text(show.logo)];
        let more = r#","series":[],"is_season":1"#;
        title(number.into(), texts, self.group_of(show), more)
    }

    fn episode(&self, episode: &Episode) -> String {
        let library = &self.library;
        let show = &library.shows[episode.show as usize];
        let logo = match library.text(episode.logo) {
            "" => library.text(show.logo),
            logo => logo,
        };
        let texts = [library.text(episode.name), library.text(episode.url), logo];
        let more = format!(
            r#","series":[],"is_episode":1,"series_number":{},"episode_number":{}"#,
            episode.season, episode.number
        );
        title(episode.id, texts, self.group_of(show), &more)
    }

    fn movies(&self, ask: &TitleAsk) -> Result<String, Trouble> {
        let library = &self.library;
        let one = |found: Option<String>| {
            let found: Vec<String> = found.into_iter().collect();
            Ok(page_of(found.len(), 1, &found))
        };
        if let Some(id) = filled(ask.movie.as_deref())? {
            // "Which file is this episode": `movieId` is a show's then.
            return one(match filled(ask.episode.as_deref())? {
                Some(id) => library.episode(&id).map(|episode| self.episode(episode)),
                None => library.movie(&id).map(|movie| self.movie(movie)),
            });
        }
        let about = |row: usize| {
            let movie = &library.movies[row];
            let group = library.movie_groups[movie.group as usize].id;
            (group, library.text(movie.name))
        };
        let by_name = || self.movies_by_name();
        let page = number_of_page(ask.page.as_deref());
        let (total, rows) = Pick::of(ask)?.page(library.movies.len(), by_name, about, page);
        let rows = rows.into_iter().map(|row| self.movie(&library.movies[row]));
        Ok(titles(total, rows))
    }

    fn series(&self, ask: &TitleAsk) -> Result<String, Trouble> {
        let library = &self.library;
        let page = number_of_page(ask.page.as_deref());
        let Some(id) = filled(ask.movie.as_deref())? else {
            let about = |row: usize| {
                let show = &library.shows[row];
                (self.group_of(show), library.text(show.name))
            };
            let by_name = || self.shows_by_name();
            let (total, rows) = Pick::of(ask)?.page(library.shows.len(), by_name, about, page);
            let rows = rows.into_iter().map(|row| self.show(&library.shows[row]));
            return Ok(titles(total, rows));
        };
        let show = library.show(&id);
        let episodes = show.map_or(&[][..], |show| library.episodes_of(show));
        if is_true(ask.season.as_deref()) {
            let season = as_number(ask.season.as_deref());
            let of_season = episodes.iter().filter(|e| f64::from(e.season) == season);
            let all: Vec<&Episode> = of_season.collect();
            let rows = all[slice_of(all.len(), page)].iter();
            return Ok(titles(all.len(), rows.map(|episode| self.episode(episode))));
        }
        let mut numbers: Vec<u32> = episodes.iter().map(|episode| episode.season).collect();
        numbers.sort_unstable();
        numbers.dedup();
        let seasons = numbers
            .into_iter()
            .filter_map(|n| Some(self.season(show?, n)));
        Ok(whole(seasons))
    }

    fn movies_by_name(&self) -> &[u32] {
        let library = &self.library;
        self.movies_by_name
            .get_or_init(|| by_name(library.movies.iter().map(|m| library.text(m.name))))
    }

    fn shows_by_name(&self) -> &[u32] {
        let library = &self.library;
        self.shows_by_name
            .get_or_init(|| by_name(library.shows.iter().map(|s| library.text(s.name))))
    }

    /// A channel's programmes; by its guide id, else by one of its names. None: there is no such channel.
    fn guide(&self, guide: &Guide, id: &str) -> Option<String> {
        let library = &self.library;
        let channel = library.channel(id)?;
        let named = |name: &str| guide.named(&name.to_lowercase());
        let (tvg_id, name) = (library.text(channel.tvg_id), library.text(channel.name));
        let tvg_name = match library.text(channel.tvg_name) {
            "" => name,
            other => other,
        };
        let key = Some(tvg_id).filter(|id| !id.is_empty() && guide.of(id).is_some());
        let key = key.or_else(|| named(tvg_name)).or_else(|| named(name));
        let programmes = key.and_then(|key| guide.of(key)).unwrap_or_default();
        let programmes = programmes.iter().map(|programme| {
            let (start, stop) = (programme.start, programme.stop);
            let name = quoted(guide.title(programme));
            format!(r#"{{"start_timestamp":"{start}","stop_timestamp":"{stop}","name":{name}}}"#)
        });
        let programmes: Vec<String> = programmes.collect();
        Some(format!("{{\"js\":[{}]}}", programmes.join(",")))
    }
}

// ---- the client -----------------------------------------------------------------------------------

/// What outlives a profile.
struct Parts {
    files: Arc<dyn Downloads>,
    clock: Arc<dyn Clock>,
    /// The data folder.
    data: PathBuf,
    counts: Counts,
}

/// The client: of the active profile, or of none.
pub struct M3u {
    parts: Arc<Parts>,
    list: Mutex<Option<Arc<List>>>,
}

impl M3u {
    /// Without a profile it answers nothing: see `switch`. `data`: the folder the database is in.
    pub fn new(files: Arc<dyn Downloads>, clock: Arc<dyn Clock>, data: PathBuf) -> M3u {
        M3u {
            parts: Arc::new(Parts {
                files,
                clock,
                data,
                counts: Counts::default(),
            }),
            list: Mutex::new(None),
        }
    }

    /// Takes the active profile after an admin's action. Reads the saved library: on a blocking thread,
    /// inside the runtime.
    pub fn switch(&self, profile: Option<Profile>) {
        self.take(profile, true);
    }

    /// The same when the server starts: said again, it changes nothing.
    pub fn start(&self, profile: Option<Profile>) {
        self.take(profile, false);
    }

    fn take(&self, profile: Option<Profile>, by_hand: bool) {
        let mut current = locked(&self.list);
        let profile = profile.filter(|profile| profile.kind == Kind::M3u);
        if let (Some(list), Some(profile)) = (&*current, &profile)
            && list.is_that_of(profile)
        {
            list.slot.store(profile.slot, Ordering::Release);
            if by_hand {
                list.forget();
            }
            return;
        }
        if let Some(old) = current.take() {
            old.closed.store(true, Ordering::Release);
        }
        *current = profile.map(|profile| List::start(&self.parts, profile));
    }

    /// Whom questions go to; None: the active profile is no playlist. Hold it for one need only.
    pub fn list(&self) -> Option<Arc<List>> {
        locked(&self.list).clone()
    }

    pub fn counts(&self) -> &Counts {
        &self.parts.counts
    }
}

impl ProviderDoor for M3u {
    /// TMDB's questions are not for a playlist: whoever wires this asks elsewhere.
    async fn ask_provider(&self, op: Op, args: Value) -> provider_door::Answer {
        use provider_door::Answer;
        let Some(list) = self.list() else {
            return Answer::Failed(None);
        };
        let got = match op {
            Op::Movies => list.movies(TitleAsk::from_args(&args)).await,
            Op::Series => list.series(TitleAsk::from_args(&args)).await,
            Op::MovieLink => list.movie_link(LinkAsk::from_args(&args)).await,
            Op::SeriesLink => list.series_link(LinkAsk::from_args(&args)).await,
            Op::Expiry => Ok(list.expiry()),
            Op::TmdbSeason | Op::TmdbSeasonCount => return Answer::Failed(None),
        };
        door_answer(got)
    }
}

type ShelfTold = Told<Option<Arc<Shelf>>>;
type GuideTold = Told<Option<Arc<Guide>>>;

#[derive(Default)]
struct State {
    shelf: Option<Arc<Shelf>>,
    loading: Option<ShelfTold>,
    brake: Brake,
    guide: Option<Arc<Guide>>,
    guide_loading: Option<GuideTold>,
    guide_brake: Brake,
    last_asked_at: Option<u64>,
}

/// A profile's playlist.
pub struct List {
    parts: Arc<Parts>,
    profile: Profile,
    facts: Arc<Facts>,
    slot: AtomicU64,
    file: PathBuf,
    closed: AtomicBool,
    state: Mutex<State>,
}

/// What Node kept, or this side before. None: nothing, or nothing that reads.
fn saved(file: &Path) -> Option<Arc<Shelf>> {
    let text = std::fs::read_to_string(file).ok()?;
    let library = Library::read(&text);
    if library.is_none() {
        crate::log(json!({ "event": "m3u_library_not_read" }));
    }
    library.map(|library| Arc::new(Shelf::new(library)))
}

impl List {
    fn start(parts: &Arc<Parts>, profile: Profile) -> Arc<List> {
        let file = file_of(&parts.data, &profile.m3u_url);
        let list = Arc::new(List {
            parts: parts.clone(),
            facts: Arc::new(profile.facts()),
            slot: AtomicU64::new(profile.slot),
            profile,
            closed: AtomicBool::new(false),
            state: Mutex::new(State {
                shelf: saved(&file),
                ..State::default()
            }),
            file,
        });
        let (weak, clock) = (Arc::downgrade(&list), parts.clock.clone());
        tokio::spawn(async move {
            loop {
                clock.sleep(HOUR_MS).await;
                let Some(list) = weak.upgrade().filter(|list| list.is_open()) else {
                    return;
                };
                list.look_at_age();
            }
        });
        list
    }

    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    pub fn slot(&self) -> u64 {
        self.slot.load(Ordering::Acquire)
    }

    fn is_open(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
    }

    fn is_that_of(&self, profile: &Profile) -> bool {
        let mine = &self.profile;
        mine.m3u_url == profile.m3u_url
            && mine.xmltv_url == profile.xmltv_url
            && mine.user_agent == profile.user_agent
            && mine.is_direct == profile.is_direct
    }

    fn is_old(&self, state: &State) -> bool {
        let wall = self.parts.clock.wall();
        let built_at = state.shelf.as_ref().map(|shelf| shelf.library.built_at);
        built_at.is_none_or(|at| wall.saturating_sub(at) > DAY_MS)
    }

    // ---- downloads ------------------------------------------------------------------------------

    /// The hourly look, whether or not anybody watches.
    fn look_at_age(self: &Arc<Self>) {
        let mut state = self.state();
        self.renew_old(&mut state);
    }

    /// Downloads the playlist again in the background, when it is a day old.
    fn renew_old(self: &Arc<Self>, state: &mut State) {
        if self.is_old(state) && state.brake.check(self.parts.clock.now()).is_ok() {
            drop(self.load(state));
        }
    }

    /// The download under way, or a new one. None: the profile has no link.
    fn load(self: &Arc<Self>, state: &mut State) -> Option<ShelfTold> {
        if let Some(told) = under_way(state.loading.as_ref()) {
            return Some(told);
        }
        if self.profile.m3u_url.is_empty() {
            return None;
        }
        let me = self.clone();
        let told = shared(async move { me.load_library().await });
        state.loading = Some(told.clone());
        Some(told)
    }

    /// The library, waited for when there is none yet.
    async fn shelf(self: &Arc<Self>) -> Result<Arc<Shelf>, Trouble> {
        const NONE: Trouble = Trouble::Unreadable("the playlist could not be loaded");
        let told = {
            let mut state = self.state();
            if !self.is_open() {
                return Err(Trouble::Switched);
            }
            let now = self.parts.clock.now();
            state.last_asked_at = Some(now);
            if let Some(shelf) = state.shelf.clone() {
                self.renew_old(&mut state);
                return Ok(shelf);
            }
            state.brake.check(now)?;
            self.load(&mut state).ok_or(NONE)?
        };
        if let Some(shelf) = answer_of(told).await.flatten() {
            return Ok(shelf);
        }
        if !self.is_open() {
            return Err(Trouble::Switched);
        }
        self.state().brake.check(self.parts.clock.now())?;
        Err(NONE)
    }

    /// Asks for a file; `read` gets it on a thread of its own, with whether it is still wanted.
    async fn file<T: Send + 'static>(
        self: &Arc<Self>,
        link: &str,
        kind: &'static str,
        read: impl FnOnce(Download, &dyn Fn() -> bool) -> Result<T, NoFile> + Send + 'static,
    ) -> Result<T, NoFile> {
        let (url, account) = parted(link).ok_or(NoFile::Unread("the link is no web address"))?;
        let agent = match header_text(&self.profile.user_agent) {
            agent if agent.is_empty() => AGENT.to_string(),
            agent => agent,
        };
        let mut headers = vec![
            ("Accept", "*/*".to_string()),
            ("User-Agent", agent),
            ("Accept-Encoding", "gzip".into()),
        ];
        headers.extend(account.map(|account| ("Authorization", account)));
        headers.push(("Host", String::new()));
        headers.push(("Connection", "keep-alive".into()));
        self.parts.counts.asked(kind);
        let download = self.parts.files.open(WireAsk {
            url,
            headers,
            timeout_ms: SILENT_MS,
            facts: self.facts.clone(),
        });
        let download = download.await.map_err(NoFile::Broken)?;
        if !(200..300).contains(&download.status) {
            return Err(NoFile::Status(download.status));
        }
        if !matches!(&*download.coding, "" | "identity" | "gzip" | "x-gzip") {
            return Err(NoFile::Unread("a coding nobody asked for"));
        }
        let me = self.clone();
        let read = tokio::task::spawn_blocking(move || read(download, &|| me.is_open()));
        read.await
            .unwrap_or(Err(NoFile::Unread("reading it was given up")))
    }

    async fn load_library(self: &Arc<Self>) -> Option<Arc<Shelf>> {
        let clock = self.parts.clock.clone();
        let (began, file) = (clock.now(), self.file.clone());
        let read = move |download: Download, is_wanted: &dyn Fn() -> bool| {
            let reader = playlist::Reader::default();
            let reader = read_all(download, reader, MAX_PLAYLIST, is_wanted)?;
            let library = reader.finish(clock.wall()).map_err(NoFile::Unread)?;
            if let Err(error) = save(&library, &file) {
                // It is there until the next start.
                crate::log(json!({
                    "event": "m3u_library_not_saved", "error": error.kind().to_string(),
                }));
            }
            Ok(Arc::new(Shelf::new(library)))
        };
        let got = self.file(&self.profile.m3u_url, "m3u playlist", read).await;
        let now = self.parts.clock.now();
        let mut state = self.state();
        match got {
            Ok(shelf) => {
                let library = &shelf.library;
                crate::log(json!({
                    "event": "m3u_playlist", "channels": library.channels.len(),
                    "movies": library.movies.len(), "series": library.shows.len(),
                    "episodes": library.episodes.len(), "ms": now - began,
                    "held_mb": library.held() >> 20,
                }));
                state.shelf = Some(shelf);
                state.brake.reset();
            }
            Err(NoFile::Unwanted) => {}
            Err(why) => {
                let is_old = self.is_old(&state);
                let wait = is_old.then(|| state.brake.failed(why.failure(), 0, now));
                log_failure("m3u_playlist_failed", why, wait);
            }
        }
        state.shelf.clone()
    }

    /// The guide, not older than six hours unless it cannot be had. None: none is named, or it cannot.
    async fn guide_now(self: &Arc<Self>) -> Option<Arc<Guide>> {
        let told = {
            let mut state = self.state();
            let (now, wall) = (self.parts.clock.now(), self.parts.clock.wall());
            let is_new = |guide: &&Arc<Guide>| wall.saturating_sub(guide.built_at) < GUIDE_MS;
            if let Some(guide) = state.guide.as_ref().filter(is_new) {
                return Some(guide.clone());
            }
            match under_way(state.guide_loading.as_ref()) {
                Some(told) => told,
                None => {
                    let link = match &*self.profile.xmltv_url {
                        "" => state.shelf.as_ref()?.library.guide_url.clone()?,
                        link => link.to_string(),
                    };
                    if state.guide_brake.check(now).is_err() {
                        return state.guide.clone();
                    }
                    let me = self.clone();
                    let told = shared(async move { me.load_guide(&link).await });
                    state.guide_loading = Some(told.clone());
                    told
                }
            }
        };
        answer_of(told).await.flatten()
    }

    async fn load_guide(self: &Arc<Self>, link: &str) -> Option<Arc<Guide>> {
        let clock = self.parts.clock.clone();
        let began = clock.now();
        let read = move |download: Download, is_wanted: &dyn Fn() -> bool| {
            let reader = xmltv::Reader::new((clock.wall() / 1000) as i64);
            let reader = read_all(download, reader, MAX_GUIDE, is_wanted)?;
            let guide = reader.finish(clock.wall()).map_err(NoFile::Unread)?;
            Ok(Arc::new(guide))
        };
        let got = self.file(link, "m3u guide", read).await;
        let now = self.parts.clock.now();
        let mut state = self.state();
        match got {
            Ok(guide) => {
                crate::log(json!({
                    "event": "m3u_guide", "channels": guide.channels(), "ms": now - began,
                    "held_mb": guide.held() >> 20,
                }));
                state.guide = Some(guide);
                state.guide_brake.reset();
            }
            Err(NoFile::Unwanted) => {}
            Err(why) => {
                let wait = state.guide_brake.failed(why.failure(), 0, now);
                log_failure("m3u_guide_failed", why, Some(wait));
            }
        }
        state.guide.clone()
    }

    // ---- questions ------------------------------------------------------------------------------

    /// What failed before may be tried again. The library and the guide stay: they are no cache.
    pub fn forget(&self) {
        let mut state = self.state();
        state.brake.reset();
        state.guide_brake.reset();
    }

    pub fn is_idle(&self, ms: u64) -> bool {
        let now = self.parts.clock.now();
        let asked = self.state().last_asked_at;
        asked.is_none_or(|at| now.saturating_sub(at) > ms)
    }

    /// For how long the playlist and the guide are not downloaded, and why (`Brake::left`).
    pub fn waits(&self) -> [Option<(u64, &'static str)>; 2] {
        let (state, now) = (self.state(), self.parts.clock.now());
        [state.brake.left(now), state.guide_brake.left(now)]
    }

    /// Whether the playlist's server refuses the link, as often as is no accident.
    pub fn refused(&self) -> Option<&'static str> {
        self.state().brake.refused()
    }

    /// The first page of the playlist's server, and what may be asked for from here.
    pub fn server(&self) -> Option<(Url, &Facts)> {
        let url = Url::parse(&self.profile.m3u_url).ok()?.join("/").ok()?;
        let mut url = Some(url).filter(|url| url.has_host())?;
        url.set_username("").ok()?;
        url.set_password(None).ok()?;
        Some((url, &self.facts))
    }

    pub fn token(&self) -> Given {
        plain(self.slot(), "\"m3u\"".into())
    }

    pub fn expiry(&self) -> Given {
        plain(self.slot(), "null".into())
    }

    /// An answer made of the library, away from the threads that serve requests: it may be 50,000 channels.
    async fn answer(
        self: &Arc<Self>,
        make: impl FnOnce(&Shelf) -> Result<String, Trouble> + Send + 'static,
    ) -> Got {
        let slot = self.slot();
        let shelf = self.shelf().await?;
        let made = tokio::task::spawn_blocking(move || Ok(given(slot, make(&shelf)?)));
        made.await
            .unwrap_or(Err(Trouble::Unreadable("the answer was given up")))
    }

    pub async fn channel_groups(self: &Arc<Self>) -> Got {
        self.answer(|shelf| Ok(genres(&shelf.library, &shelf.library.live_groups)))
            .await
    }

    pub async fn channels(self: &Arc<Self>) -> Got {
        self.answer(|shelf| Ok(shelf.channels())).await
    }

    pub async fn movie_groups(self: &Arc<Self>) -> Got {
        self.answer(|shelf| Ok(genres(&shelf.library, &shelf.library.movie_groups)))
            .await
    }

    pub async fn series_groups(self: &Arc<Self>) -> Got {
        self.answer(|shelf| Ok(genres(&shelf.library, &shelf.library.series_groups)))
            .await
    }

    pub async fn movies(self: &Arc<Self>, ask: TitleAsk) -> Got {
        let ask = ask.own(self.slot());
        self.answer(move |shelf| shelf.movies(&ask)).await
    }

    pub async fn series(self: &Arc<Self>, ask: TitleAsk) -> Got {
        let ask = ask.own(self.slot());
        self.answer(move |shelf| shelf.series(&ask)).await
    }

    /// A channel's programmes: from memory, so whoever fetches the whole guide needs no pauses.
    pub async fn guide(self: &Arc<Self>, channel: &str) -> Got {
        let slot = self.slot();
        let id = portal_id(channel, slot);
        let shelf = self.shelf().await?;
        let none = || plain(slot, r#"{"js":[]}"#.into());
        if shelf.library.channel(&id).is_none() {
            return Ok(none());
        }
        let Some(guide) = self.guide_now().await else {
            if !self.is_open() {
                return Err(Trouble::Switched);
            }
            self.state().guide_brake.check(self.parts.clock.now())?;
            return Ok(none()); // the playlist names no guide
        };
        let json = shelf.guide(&guide, &id);
        Ok(json.map_or_else(none, |json| plain(slot, json)))
    }

    /// A channel's address is its command.
    pub fn channel_link(&self, cmd: &str) -> Given {
        let cmd = quoted(cmd);
        let json = format!(r#"{{"js":{{"id":"0","name":"","cmd":{cmd}}}}}"#);
        plain(self.slot(), json)
    }

    pub fn command_link(&self, cmd: &str) -> Given {
        plain(self.slot(), link_json(cmd))
    }

    pub async fn movie_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let slot = self.slot();
        let id = own_id(ask.id, slot);
        let shelf = self.shelf().await?;
        let movie = text_in(&id).and_then(|id| shelf.library.movie(id));
        let url = movie.map_or("", |movie| shelf.library.text(movie.url));
        Ok(plain(slot, link_json(url)))
    }

    /// `id` is the episode's.
    pub async fn series_link(self: &Arc<Self>, ask: LinkAsk) -> Got {
        let slot = self.slot();
        let id = own_id(ask.id, slot);
        let shelf = self.shelf().await?;
        let episode = text_in(&id).and_then(|id| shelf.library.episode(id));
        let url = episode.map_or("", |episode| shelf.library.text(episode.url));
        Ok(plain(slot, link_json(url)))
    }
}

fn text_in(id: &Param) -> Option<&str> {
    match id {
        Param::Text(text) => Some(text),
        _ => None,
    }
}

/// An answer without ids in it. Node still refuses one that is not of its profile's range (rust.ts `list`).
fn plain(slot: u64, json: String) -> Given {
    Given {
        json: json.into(),
        slot,
    }
}

fn log_failure(event: &str, why: NoFile, wait: Option<u64>) {
    crate::log(json!({
        "event": event, "why": why.text(), "next_try_in_ms": wait,
    }));
}

#[cfg(test)]
#[path = "provider_m3u_tests.rs"]
mod tests;

#[cfg(all(test, feature = "measure"))]
#[path = "provider_m3u_measure.rs"]
mod measure;
