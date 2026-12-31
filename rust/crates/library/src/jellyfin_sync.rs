#![allow(dead_code)] // wired by the lead
//! Reads the connected Jellyfin server's libraries into My Library's tables (src/content/library/
//! jellyfinSync.ts; jellyfin.ts, how an item is read). library_scan.rs `scan` calls it through its trait
//! `Jellyfin`, marks what was not seen and later removes it. rust/tests/cases/jellyfin-sync.json is
//! recorded from Node: the same server, the same questions, the same rows.
//!
//! A title is a row of `local_items` with root "jellyfin" and Jellyfin's id as its place, a file one of
//! `media_files` with `<item id>/<media source id>`; `remotePath` is the file's path as Jellyfin sees it.
//!
//! **Ids stay.** Watch progress and My List hang on a title's and a file's id here, and Jellyfin gives new ids
//! whenever it makes a library anew. So a file is looked for by its Jellyfin id, then by its path there, then
//! as a file of a folder library whose place ends Jellyfin's path (it is taken over, with its title), then by
//! its folder's and its own name under the same title. What Jellyfin still names elsewhere in its answer is
//! never taken away from there. **In doubt it is a new title**, never one with somebody else's progress: when
//! years or TMDB ids differ, when two could be meant, when an episode has another number.
//!
//! **What is not in an answer is gone only if the answer was whole.** All of a library is read before
//! anything is written. A question without an answer, no titles, or no files at all where some were known:
//! nothing changes. An answer with fewer items than it counts: what is in it is taken in, and nothing is
//! marked; a title that may be a known one under a new id waits for a whole answer. A title Jellyfin names is
//! never removed, also while it has no file.
//!
//! **The key** goes in headers only. No error here holds it, nor the server's address.
//!
//! Not as Node, on purpose, besides the above (Node marks everything missing after a short answer, one without
//! episodes or files, and one with new ids in another place, and makes new titles for a library with a new id):
//! - A library that is back on the server is switched on again if it was switched off here for being gone. An
//!   answer that names no library at all switches none off.
//! - Before a library is read the server is asked whether it names it: for an id it does not know it may list
//!   everything it has.
//! - A folder library's file goes to the path that begins with the least before the file's place, not to the
//!   first that ends with it. Two episodes in one file each keep their own row.
//! - A row that is the same is not written, so `probedAt` is when Jellyfin last said something new of a file.
//! - An item that is named twice counts once.

use crate::api::object;
use crate::jellyfin_relay::{ROOT, Server as Address, is_id};
use crate::kind::Kind;
use crate::library_nfo::{Actor, Nfo, is_imdb_id};
use crate::library_probe::resolution_label;
use crate::library_scan::{
    Art, Item, Jellyfin, Library, Matcher, ScanCtx, Summary, Synced, decorate, insert_row, items,
    update_row,
};
use crate::local_images::sha1;
use crate::match_rules::to_number;
use crate::settings::js_trim;
use crate::subtitle_choices::js_round;
use crate::time::sequelize_date;
use crate::upstream::{Ask, Facts, Limits, Reach, Resolver, Upstream};
use http_body_util::{BodyExt, Limited};
use hyper::Method;
use hyper::header::{self, HeaderValue};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;
use url::Url;

const DAY: u64 = 24 * 60 * 60 * 1000;
/// Items of one answer.
const PAGE: usize = 200;
/// More than any library has: a server that never comes to an end is not read for ever.
const ITEMS_MAX: usize = 1_000_000;
const PAGE_LIMIT: Duration = Duration::from_secs(60);
const LIBRARIES: &str = "/Library/VirtualFolders";
const LIBRARIES_LIMIT: Duration = Duration::from_secs(30);
const ANSWER_MAX: usize = 64 * 1024 * 1024;
const LIMITS: Limits = Limits {
    // The limits of a whole question are the shorter ones.
    first_byte: Duration::from_secs(120),
    silent: Duration::from_secs(120),
    ..Limits::IMAGES
};
const FIELDS: &str = "ProviderIds,MediaSources,Path,Overview,Genres,People,Studios,Taglines,ProductionLocations,OriginalTitle,OfficialRating,PremiereDate,DateCreated";
/// `lastScanSummary` of a library that was switched off for being gone, and not by the admin.
const GONE: &str = "Switched off: this library is no longer on the Jellyfin server";

// ── asking Jellyfin ────────────────────────────────────────────────────────────

/// The Jellyfin server: the real one, or a stand-in in tests.
pub trait Server: Sync {
    /// The JSON at `path`, which begins with "/". An error is for the admin's page and the log: it names
    /// neither the address nor the key.
    fn get(
        &self,
        path: &str,
        limit: Duration,
    ) -> impl Future<Output = Result<Value, String>> + Send;
}

/// What is said of an answer that is none.
fn refused(status: u16, path: &str) -> String {
    if matches!(status, 401 | 403) {
        return "Jellyfin refused the API key".into();
    }
    let path = path.split('?').next().unwrap_or_default();
    format!("Jellyfin answered {status} for {path}")
}

/// The server of the settings. No Debug: it holds the key.
pub struct Online {
    upstream: Arc<Upstream>,
    facts: Facts,
    address: Address,
}

impl Online {
    /// Ok(None): Jellyfin is not set up. An error: this installation reaches others in a way only Node
    /// follows (a proxy, certificates of its own), and Node has to read the libraries. `url`, `key`: the
    /// settings jellyfinUrl and jellyfinApiKey.
    pub fn new(
        resolver: Arc<Resolver>,
        facts: Facts,
        url: &str,
        key: &str,
    ) -> Result<Option<Online>, &'static str> {
        let Some(address) = Address::at(url, key) else {
            return Ok(None);
        };
        if !facts.direct || !crate::upstream::environment_is_direct() {
            return Err("proxy");
        }
        Ok(Some(Online {
            upstream: Upstream::fetching(resolver, LIMITS),
            facts,
            address,
        }))
    }

    async fn read(&self, path: &str) -> Result<Value, String> {
        let url = Url::parse(&format!("{}{path}", self.address.base));
        let url = url.map_err(|_| "its address is not usable")?;
        let mut headers = self.address.headers()?;
        for (name, value) in [
            (header::ACCEPT, "application/json"),
            (header::USER_AGENT, "node"),
            (header::ACCEPT_ENCODING, "identity"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        let ask = Ask {
            method: Method::GET,
            url: &url,
            headers,
            body: None,
            // The address is the owner's own setting.
            reach: Reach::Trusted,
            first_byte: None,
        };
        let got = self.upstream.open(ask, &self.facts).await;
        let got = got.map_err(|failed| failed.to_string())?;
        // The key goes to the server that was set up, and to no other.
        if got.status.is_redirection() {
            return Err("it sends to another address".into());
        }
        if !got.status.is_success() {
            return Err(refused(got.status.as_u16(), path));
        }
        let body = Limited::new(got.body, ANSWER_MAX).collect().await;
        let body = body.map_err(|_| "its answer broke off")?.to_bytes();
        serde_json::from_slice(&body).map_err(|_| "its answer is not readable".into())
    }
}

impl Server for Online {
    async fn get(&self, path: &str, limit: Duration) -> Result<Value, String> {
        let read = tokio::time::timeout(limit, self.read(path)).await;
        read.unwrap_or_else(|_| Err("it did not answer in time".into()))
    }
}

/// What was listed, and whether that is all there is.
struct Listed<T> {
    all: Vec<T>,
    is_whole: bool,
    /// How many came, and how many there are by the server's count.
    counts: (usize, usize),
}

/// jellyfin.ts jellyfinItems: every item of a type in a library, page by page, asked for as Node asks. Each
/// is read at once (`read`; None: not one for us), and the page forgotten.
async fn list<T>(
    server: &impl Server,
    library: &str,
    types: &str,
    read: impl Fn(&Value, &str) -> Option<T>,
) -> Result<Listed<T>, String> {
    let mut all = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // Items that were given, those without an id, and the most the server ever counted.
    let (mut given, mut odd, mut total) = (0, 0, 0);
    let mut start = 0;
    loop {
        let path = format!(
            "/Items?ParentId={library}&Recursive=true&IncludeItemTypes={types}&Fields={FIELDS}&IsMissing=false&StartIndex={start}&Limit={PAGE}&SortBy=SortName"
        );
        let page = server.get(&path, PAGE_LIMIT).await?;
        let Some(items) = page["Items"].as_array() else {
            return Err("its answer holds no list".into());
        };
        let before = seen.len() + odd;
        for item in items {
            match item["Id"].as_str().filter(|id| is_id(id)) {
                Some(id) if seen.insert(id.to_string()) => all.extend(read(item, id)),
                Some(_) => {}
                None => odd += 1,
            }
        }
        given += items.len();
        start += PAGE;
        let counted = page["TotalRecordCount"].as_u64();
        let counted = counted.map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        total = total.max(counted.unwrap_or(0));
        let is_short = items.len() < PAGE;
        let is_stuck = seen.len() + odd == before || given >= ITEMS_MAX;
        if is_short || is_stuck || counted.is_some_and(|n| given >= n) {
            // A full page is the last one only if the count says so.
            let is_end = is_short || (!is_stuck && given == total);
            return Ok(Listed {
                all,
                is_whole: is_end && seen.len() + odd >= total,
                counts: (seen.len() + odd, total),
            });
        }
    }
}

// ── reading an item ────────────────────────────────────────────────────────────

/// A text that says something.
fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|t| !t.is_empty()).map(str::to_string)
}

fn whole(v: &Value) -> Option<i64> {
    let float = || v.as_f64().filter(|n| n.fract() == 0.0).map(|n| n as i64);
    v.as_i64().or_else(float)
}

fn each(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn texts(v: &Value) -> Vec<String> {
    each(v).filter_map(text).collect()
}

/// (name, role) of an item's people of one kind.
fn people(item: &Value, kind: &str) -> Vec<(String, Option<String>)> {
    each(&item["People"])
        .filter(|p| p["Type"].as_str() == Some(kind))
        .filter_map(|p| Some((text(&p["Name"])?, text(&p["Role"]))))
        .collect()
}

fn names(item: &Value, kind: &str) -> Vec<String> {
    let people = people(item, kind).into_iter();
    people.map(|(name, _)| name).collect()
}

/// jellyfin.ts nfoOf: what Jellyfin says of a title, as an NFO file would.
fn nfo_of(item: &Value) -> Nfo {
    let ids = &item["ProviderIds"];
    let either = |a: &str, b: &str| if ids[a].is_null() { &ids[b] } else { &ids[a] };
    let tmdb_id = to_number(either("Tmdb", "tmdb"));
    let title = text(&item["Name"]);
    let rating = item["CommunityRating"].as_f64();
    let year = whole(&item["ProductionYear"]).filter(|y| *y != 0);
    let ticks = item["RunTimeTicks"].as_f64().filter(|t| *t != 0.0);
    let actors = people(item, "Actor").into_iter().enumerate();
    Nfo {
        original_title: text(&item["OriginalTitle"]).filter(|t| Some(t) != title.as_ref()),
        title,
        plot: text(&item["Overview"]),
        tagline: text(&item["Taglines"][0]),
        year: year.map(|y| y.to_string()),
        premiered: text(&item["PremiereDate"]).map(|d| d.chars().take(10).collect()),
        rating: rating.map(|r| js_round(r * 10.0) / 10.0),
        mpaa: text(&item["OfficialRating"]),
        runtime: ticks.map(|t| js_round(t / 6e8) as i64),
        tmdb_id: tmdb_id
            .filter(|n| n.fract() == 0.0 && *n > 0.0 && *n < 9e15)
            .map(|n| n as i64),
        imdb_id: text(either("Imdb", "imdb")).filter(|id| is_imdb_id(id)),
        tvdb_id: text(&ids["Tvdb"]),
        genres: texts(&item["Genres"]),
        countries: texts(&item["ProductionLocations"]),
        studios: each(&item["Studios"])
            .filter_map(|s| text(&s["Name"]))
            .collect(),
        directors: names(item, "Director"),
        writers: names(item, "Writer"),
        actors: actors
            .map(|(i, (name, role))| Actor {
                name,
                role,
                order: i as f64,
            })
            .collect(),
        collection: None,
        is_locked: item["LockData"] == true,
    }
}

/// jellyfin.ts tagVersion: a short number for a picture's tag, for its signed address.
fn tag_version(tag: &str) -> i64 {
    i64::from_str_radix(&sha1(tag)[..8], 16).unwrap_or(0)
}

/// The same for an episode's picture, in `mtimeMs`.
fn still_version(tag: &str) -> i64 {
    (tag_version(tag) % 2_000_000) * 1000
}

/// jellyfin.ts artOf: which pictures Jellyfin has of a title.
fn art_of(item: &Value) -> Option<Art> {
    let poster = text(&item["ImageTags"]["Primary"]);
    let logo = text(&item["ImageTags"]["Logo"]);
    let backdrop = text(&item["BackdropImageTags"][0]);
    if poster.is_none() && logo.is_none() && backdrop.is_none() {
        return None;
    }
    let tags = [&poster, &backdrop, &logo].map(|tag| tag.as_deref().unwrap_or(""));
    Some(Art {
        version: tag_version(&tags.join("|")) % 2_000_000_000,
        poster: poster.map(|_| "Primary".into()),
        backdrop: backdrop.map(|_| "Backdrop".into()),
        logo: logo.map(|_| "Logo".into()),
        ..Art::default()
    })
}

/// One file (Jellyfin: media source) of a film or an episode, as media_files keeps it.
struct Source {
    id: String,
    /// With "/" between its folders; "": Jellyfin does not say.
    path: String,
    name: Option<String>,
    size: i64,
    container: Option<String>,
    duration: Option<f64>,
    width: Option<i64>,
    height: Option<i64>,
    video_codec: Option<String>,
    hdr: Option<&'static str>,
    audio: String,
    subtitles: String,
    sidecars: String,
}

fn hdr_of(video: &Value) -> Option<&'static str> {
    let range = text(&video["VideoRangeType"])?.to_uppercase();
    match range.as_str() {
        "HDR10" | "HDR10PLUS" => Some("HDR10"),
        "HLG" => Some("HLG"),
        range => range.starts_with("DOVI").then_some("Dolby Vision"),
    }
}

fn text_or_null(v: &Value) -> Value {
    text(v).map_or(Value::Null, Value::from)
}

fn track(stream: &Value) -> String {
    let codec = text(&stream["Codec"]).unwrap_or_default().to_lowercase();
    object(&[
        ("index", stream.get("Index").cloned()),
        ("codec", Some(codec.into())),
        ("language", Some(text_or_null(&stream["Language"]))),
        ("title", Some(text_or_null(&stream["Title"]))),
        ("channels", Some(stream["Channels"].clone())),
        ("default", Some((stream["IsDefault"] == true).into())),
        ("forced", Some((stream["IsForced"] == true).into())),
    ])
}

/// A subtitle file beside the video: Jellyfin gives it by its number. None: it has none.
fn sidecar(stream: &Value) -> Option<String> {
    let place = format!("jf:{}", whole(&stream["Index"])?);
    let format = text(&stream["Codec"]).unwrap_or_else(|| "srt".into());
    Some(object(&[
        ("relPath", Some(place.into())),
        ("language", Some(text_or_null(&stream["Language"]))),
        ("forced", Some((stream["IsForced"] == true).into())),
        ("format", Some(format.to_lowercase().into())),
    ]))
}

fn json_list(all: impl Iterator<Item = String>) -> String {
    format!("[{}]", all.collect::<Vec<_>>().join(","))
}

impl Source {
    /// jellyfin.ts fileFieldsOf.
    fn read(v: &Value) -> Option<Source> {
        let id = v["Id"].as_str().filter(|id| is_id(id))?;
        let of = |kind: &str| -> Vec<&Value> {
            let streams = each(&v["MediaStreams"]);
            streams
                .filter(|s| s["Type"].as_str() == Some(kind))
                .collect()
        };
        let videos = of("Video");
        let video = videos.first().copied().unwrap_or(&Value::Null);
        let (outside, inside): (Vec<&Value>, Vec<&Value>) = of("Subtitle")
            .into_iter()
            .partition(|s| s["IsExternal"] == true);
        let ticks = v["RunTimeTicks"].as_f64().filter(|t| *t != 0.0);
        let container = text(&v["Container"]);
        Some(Source {
            id: id.to_string(),
            path: text(&v["Path"]).unwrap_or_default().replace('\\', "/"),
            name: text(&v["Name"]),
            size: whole(&v["Size"]).unwrap_or(0),
            container: container.map(|c| c.split(',').next().unwrap_or_default().to_lowercase()),
            duration: ticks.map(|t| t / 1e7),
            width: whole(&video["Width"]),
            height: whole(&video["Height"]),
            video_codec: text(&video["Codec"]).map(|c| c.to_lowercase()),
            hdr: hdr_of(video),
            audio: json_list(of("Audio").into_iter().map(track)),
            subtitles: json_list(inside.into_iter().map(track)),
            sidecars: json_list(outside.into_iter().filter_map(sidecar)),
        })
    }

    /// The files of an item that can be played.
    fn all(item: &Value) -> Vec<Source> {
        if item["LocationType"] == "Virtual" {
            return Vec::new();
        }
        let sources = each(&item["MediaSources"]);
        sources.filter_map(Source::read).collect()
    }

    /// jellyfin.ts versionLabelOf: Jellyfin's own name for it, when there are several (`of`).
    fn label(&self, of: usize) -> Option<String> {
        if of < 2 {
            return None;
        }
        let mut name = String::new();
        let mut units = 0;
        for c in js_trim(self.name.as_deref()?).chars() {
            units += c.len_utf16();
            if units > 80 {
                break;
            }
            name.push(c);
        }
        (!name.is_empty()).then_some(name)
    }
}

/// A film or a show.
struct Title {
    id: String,
    nfo: Nfo,
    art: Option<Art>,
    /// Of a film.
    files: Vec<Source>,
}

impl Title {
    fn read(item: &Value, id: &str) -> Option<Title> {
        Some(Title {
            id: id.to_string(),
            nfo: nfo_of(item),
            art: art_of(item),
            files: Source::all(item),
        })
    }
}

struct Episode {
    id: String,
    show: String,
    season: i64,
    number: i64,
    end: Option<i64>,
    name: Option<String>,
    /// As media_files keeps it.
    nfo: String,
    /// The version of its picture.
    still: Option<i64>,
    files: Vec<Source>,
}

impl Episode {
    /// None: it has no show, or no number in it.
    fn read(item: &Value, id: &str) -> Option<Episode> {
        let nfo = nfo_of(item);
        Some(Episode {
            id: id.to_string(),
            show: text(&item["SeriesId"])?,
            season: whole(&item["ParentIndexNumber"]).unwrap_or(1),
            number: whole(&item["IndexNumber"])?,
            end: whole(&item["IndexNumberEnd"]),
            nfo: nfo.episode_json(),
            name: nfo.title,
            still: text(&item["ImageTags"]["Primary"]).map(|tag| still_version(&tag)),
            files: Source::all(item),
        })
    }
}

// ── what a library is made of ──────────────────────────────────────────────────

/// A file of an answer.
struct Found<'a> {
    source: &'a Source,
    episode: Option<&'a Episode>,
    /// `<item id>/<media source id>`
    rel: String,
    /// How many files its film or episode has.
    of: usize,
}

/// A title of an answer, with its files.
struct Given<'a> {
    title: &'a Title,
    files: Vec<Found<'a>>,
}

/// A library as Jellyfin gives it now.
struct Content {
    titles: Vec<Title>,
    episodes: Vec<Episode>,
    is_whole: bool,
    /// Of each list that is not whole: how many came, and how many there are by the server's count.
    short: Vec<(usize, usize)>,
}

impl Content {
    async fn read(server: &impl Server, library: &str, kind: Kind) -> Result<Content, String> {
        if kind == Kind::Movie {
            let films = list(server, library, "Movie", Title::read).await?;
            return Ok(Content {
                titles: films.all,
                episodes: Vec::new(),
                is_whole: films.is_whole,
                short: (!films.is_whole)
                    .then_some(films.counts)
                    .into_iter()
                    .collect(),
            });
        }
        let shows = list(server, library, "Series", Title::read).await?;
        let episodes = list(server, library, "Episode", Episode::read).await?;
        let lists = [
            (shows.is_whole, shows.counts),
            (episodes.is_whole, episodes.counts),
        ];
        let short = lists.into_iter().filter(|(is_whole, _)| !is_whole);
        Ok(Content {
            short: short.map(|(_, counts)| counts).collect(),
            titles: shows.all,
            episodes: episodes.all,
            is_whole: shows.is_whole && episodes.is_whole,
        })
    }

    /// The titles with their files, in Jellyfin's order; each file once.
    fn given(&self) -> Vec<Given<'_>> {
        let mut of_show: HashMap<&str, Vec<&Episode>> = HashMap::new();
        for episode in &self.episodes {
            of_show.entry(&episode.show).or_default().push(episode);
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut all = Vec::with_capacity(self.titles.len());
        for title in &self.titles {
            let mut owners = vec![(&title.id, &title.files, None)];
            for episode in of_show.get(title.id.as_str()).into_iter().flatten() {
                owners.push((&episode.id, &episode.files, Some(*episode)));
            }
            let mut files = Vec::new();
            for (owner, sources, episode) in owners {
                for source in sources {
                    let rel = format!("{owner}/{}", source.id);
                    if seen.insert(rel.clone()) {
                        files.push(Found {
                            source,
                            episode,
                            rel,
                            of: sources.len(),
                        });
                    }
                }
            }
            all.push(Given { title, files });
        }
        all
    }
}

// ── what is known already ──────────────────────────────────────────────────────

/// A row of media_files.
struct KnownFile {
    id: i64,
    item: i64,
    rel: String,
    /// Its path in Jellyfin; "" of a folder library's.
    remote: String,
    numbers: Numbers,
}

/// An episode's season and number; None: a film's file.
type Numbers = Option<(i64, i64)>;

/// Rows that come from Jellyfin, by what Jellyfin calls them. Files as places in `Known::files`.
#[derive(Default)]
struct Shelf {
    titles: HashMap<String, i64>,
    by_rel: HashMap<String, usize>,
    /// Two episodes may be in one file.
    by_path: HashMap<String, Vec<usize>>,
}

#[derive(Default)]
struct Known {
    files: Vec<KnownFile>,
    items: HashMap<i64, Item>,
    /// This library's.
    own: Shelf,
    /// Those of Jellyfin libraries that are switched off: one that is renamed there gets another id. Only a
    /// library that is on takes titles from one that is off, so none goes back and forth.
    off: Shelf,
    /// Files of folder libraries, by their names in small letters.
    folders: HashMap<String, Vec<usize>>,
}

/// A folder library's file below its folder, written as Jellyfin writes paths.
fn below(rel: &str) -> String {
    rel.replace('\\', "/").trim_start_matches('/').to_string()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The last folder and the name.
fn tail(path: &str) -> Option<&str> {
    let mut slashes = path.rmatch_indices('/');
    slashes.next()?;
    Some(slashes.next().map_or(path, |(at, _)| &path[at + 1..]))
}

impl Known {
    fn read(c: &Connection, library: &Library) -> rusqlite::Result<Known> {
        let kind = match library.kind {
            Kind::Movie => "movies",
            Kind::Series => "series",
        };
        let off = format!(
            "root = 'jellyfin' AND libraryId != ?1 AND libraryId IN (SELECT id FROM libraries WHERE source = 'jellyfin' AND enabled = 0 AND kind = '{kind}')
             AND EXISTS (SELECT 1 FROM libraries WHERE id = ?1 AND enabled = 1)"
        );
        let folders = format!(
            "root != 'jellyfin' AND libraryId != ?1 AND libraryId IN (SELECT id FROM libraries WHERE source IS NOT 'jellyfin' AND kind = '{kind}')"
        );
        let mut known = Known::default();
        known.own = known.shelf(c, "root = 'jellyfin' AND libraryId = ?1", library.id)?;
        known.off = known.shelf(c, &off, library.id)?;
        for at in known.add(c, &folders, library.id)? {
            let name = file_name(&below(&known.files[at].rel)).to_lowercase();
            known.folders.entry(name).or_default().push(at);
        }
        Ok(known)
    }

    /// Reads the titles and files of a condition; the places of the files.
    fn add(
        &mut self,
        c: &Connection,
        condition: &str,
        library: i64,
    ) -> rusqlite::Result<Range<usize>> {
        let first = self.files.len();
        let mut read = c.prepare(&format!(
            "SELECT id, itemId, relPath, remotePath, season, episode FROM media_files WHERE {condition} ORDER BY id"
        ))?;
        let mut rows = read.query([library])?;
        while let Some(r) = rows.next()? {
            self.files.push(KnownFile {
                id: r.get(0)?,
                item: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                rel: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                remote: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                numbers: r.get::<_, Option<i64>>(4)?.zip(r.get(5)?),
            });
        }
        for item in items(c, condition, [library])? {
            self.items.insert(item.id, item);
        }
        Ok(first..self.files.len())
    }

    /// The same of rows that come from Jellyfin, which are not here yet.
    fn shelf(&mut self, c: &Connection, condition: &str, library: i64) -> rusqlite::Result<Shelf> {
        let had: HashSet<i64> = self.items.keys().copied().collect();
        let mut shelf = Shelf::default();
        for at in self.add(c, condition, library)? {
            let file = &self.files[at];
            shelf.by_rel.insert(file.rel.clone(), at);
            if !file.remote.is_empty() {
                let same = shelf.by_path.entry(file.remote.clone());
                same.or_default().push(at);
            }
        }
        for item in self.items.values().filter(|i| !had.contains(&i.id)) {
            // Of two rows for one title the older one has what viewers did.
            let oldest = shelf.titles.entry(item.rel.clone()).or_insert(item.id);
            *oldest = item.id.min(*oldest);
        }
        Ok(shelf)
    }
}

// ── which row is whose ─────────────────────────────────────────────────────────

/// What a file is known by when its library is in another place: its title's name and year, its `tail`, and
/// which episode it is.
type Mark<'a> = (&'a str, Option<&'a str>, &'a str, Numbers);

impl Found<'_> {
    fn numbers(&self) -> Numbers {
        self.episode.map(|e| (e.season, e.number))
    }
}

/// Whether a known title is certainly another one than this.
fn is_other(item: &Item, title: &Title) -> bool {
    let years = item.year.as_ref().zip(title.nfo.year.as_ref());
    let ids = item.hint.zip(title.nfo.tmdb_id);
    years.is_some_and(|(a, b)| a != b) || ids.is_some_and(|(a, b)| a != b)
}

/// Whether the folder in front of a file is the file's own, as `Dune (2021)/` is of `Dune.mkv`.
fn is_own_folder(front: &str, file: &str) -> bool {
    let folder = file_name(front.trim_end_matches('/')).to_lowercase();
    let name = file.rsplit_once('.').map_or(file, |(name, _)| name);
    folder.starts_with(&name.to_lowercase())
}

/// What becomes of a title of the answer.
struct Plan {
    /// Its row; None: a new one, unless it is held.
    item: Option<i64>,
    /// It has no name, or may be a known title under a new id, and the answer is not whole: not now.
    is_held: bool,
    /// Its files' rows, as places in `Known::files`; None: a new one.
    files: Vec<Option<usize>>,
}

struct Planner<'a> {
    known: &'a Known,
    is_whole: bool,
    // What the answer names: nothing of this is taken from where it is.
    titles: HashSet<&'a str>,
    files: HashSet<&'a str>,
    /// How many of its files have the same path and are the same episode.
    paths: HashMap<(&'a str, Numbers), usize>,
    /// How many of its files have the same mark.
    marks: HashMap<Mark<'a>, usize>,
    /// The folder libraries' files it has, by its files' `rel`.
    in_folders: HashMap<&'a str, usize>,
    /// Files of its that end like a folder library's, whether they are that one or not.
    like_folders: HashSet<&'a str>,
    // What came from Jellyfin before, and the answer does not name.
    /// None: several files have it.
    lost_files: HashMap<Mark<'a>, Option<usize>>,
    lost_titles: HashMap<&'a str, Vec<i64>>,
    used_files: HashSet<usize>,
    used_items: HashSet<i64>,
}

impl<'a> Planner<'a> {
    fn new(known: &'a Known, given: &'a [Given<'a>], is_whole: bool) -> Self {
        let mut planner = Planner {
            known,
            is_whole,
            titles: HashSet::new(),
            files: HashSet::new(),
            paths: HashMap::new(),
            marks: HashMap::new(),
            in_folders: HashMap::new(),
            like_folders: HashSet::new(),
            lost_files: HashMap::new(),
            lost_titles: HashMap::new(),
            used_files: HashSet::new(),
            used_items: HashSet::new(),
        };
        let mut names: HashMap<String, Vec<(&'a Title, &'a Found<'a>)>> = HashMap::new();
        let mut paths: HashSet<&str> = HashSet::new();
        for Given { title, files } in given {
            planner.titles.insert(&title.id);
            for file in files {
                planner.files.insert(&file.rel);
                let path = file.source.path.as_str();
                paths.insert(path);
                *planner.paths.entry((path, file.numbers())).or_default() += 1;
                if let Some(mark) = Self::mark(title, file) {
                    *planner.marks.entry(mark).or_default() += 1;
                }
                let name = file_name(path).to_lowercase();
                if known.folders.contains_key(&name) {
                    names.entry(name).or_default().push((*title, file));
                }
            }
        }
        for shelf in [&known.own, &known.off] {
            for at in shelf.by_rel.values() {
                let file = &known.files[*at];
                let is_named = planner.files.contains(file.rel.as_str())
                    || paths.contains(file.remote.as_str());
                if let (Some(item), Some(tail), false) =
                    (known.items.get(&file.item), tail(&file.remote), is_named)
                {
                    let mark = (item.name.as_str(), item.year.as_deref(), tail, file.numbers);
                    let lost = planner.lost_files.entry(mark);
                    lost.and_modify(|one| *one = None).or_insert(Some(*at));
                }
            }
            for id in shelf.titles.values() {
                let item = known.items.get(id);
                if let Some(item) = item.filter(|i| !planner.titles.contains(i.rel.as_str())) {
                    let lost = planner.lost_titles.entry(&item.name);
                    lost.or_default().push(*id);
                }
            }
        }
        for (name, files) in &names {
            for at in &known.folders[name] {
                planner.give(*at, files);
            }
        }
        planner
    }

    fn mark(title: &'a Title, file: &Found<'a>) -> Option<Mark<'a>> {
        let nfo = &title.nfo;
        let tail = tail(&file.source.path)?;
        Some((
            nfo.title.as_deref()?,
            nfo.year.as_deref(),
            tail,
            file.numbers(),
        ))
    }

    /// Gives a folder library's file to the one of `files` it is: whose path has the least in front of the
    /// file's place. Of several files that end the same path the one with the longest place has it.
    fn give(&mut self, at: usize, files: &[(&'a Title, &'a Found<'a>)]) {
        let known = self.known;
        let file = &known.files[at];
        let place = below(&file.rel);
        if place.is_empty() {
            return;
        }
        let fronts = files.iter().filter_map(|(title, found)| {
            let front = found.source.path.strip_suffix(place.as_str())?;
            let is_end = front.is_empty() || front.ends_with('/');
            is_end.then_some((front, *title, *found))
        });
        let fronts: Vec<(&str, &'a Title, &'a Found<'a>)> = fronts.collect();
        self.like_folders
            .extend(fronts.iter().map(|(_, _, found)| found.rel.as_str()));
        let least = fronts.iter().map(|(front, ..)| front.len()).min();
        let mut nearest: Vec<_> = fronts
            .into_iter()
            .filter(|(front, ..)| Some(front.len()) == least)
            .collect();
        // Several items for one file: the same episode.
        if nearest.len() > 1 {
            let is_same =
                |found: &Found<'_>| found.episode.is_some() && found.numbers() == file.numbers;
            nearest.retain(|(_, _, found)| is_same(found));
        }
        let ([(front, title, found)], Some(item)) = (&nearest[..], known.items.get(&file.item))
        else {
            return;
        };
        let is_sure = item.year.is_some() && item.year == title.nfo.year;
        let is_nested = !place.contains('/') && is_own_folder(front, &place);
        if is_other(item, title) || (is_nested && !is_sure) {
            return;
        }
        let had = self.in_folders.get(found.rel.as_str());
        if had.is_none_or(|had| place.len() > below(&known.files[*had].rel).len()) {
            self.in_folders.insert(&found.rel, at);
        }
    }

    /// The row of a file whose library is in another place now, with other ids.
    fn by_mark(&self, title: &Title, file: &Found<'_>) -> Option<usize> {
        let mark = Planner::mark(title, file)?;
        if !self.is_whole || self.marks.get(&mark) != Some(&1) {
            return None;
        }
        let at = self.lost_files.get(&mark).copied().flatten()?;
        let item = self.known.items.get(&self.known.files[at].item)?;
        (!is_other(item, title)).then_some(at)
    }

    /// The row with a file's path, which the answer has under no id of its own; of one with several episodes
    /// the same episode's.
    fn by_path(&self, shelf: &Shelf, file: &Found<'_>) -> Option<usize> {
        let (path, numbers) = (file.source.path.as_str(), file.numbers());
        if self.paths.get(&(path, numbers)) != Some(&1) {
            return None;
        }
        let rows = shelf.by_path.get(path)?.iter().copied().filter(|at| {
            let row = &self.known.files[*at];
            row.numbers == numbers && !self.files.contains(row.rel.as_str())
        });
        let rows: Vec<usize> = rows.collect();
        match rows[..] {
            [one] => Some(one),
            _ => None,
        }
    }

    /// The row of a file (see the top).
    fn file(&self, title: &Title, file: &Found<'_>) -> Option<usize> {
        let Known { own, off, .. } = self.known;
        let is_free = |at: &usize| !self.used_files.contains(at);
        let by_id = |shelf: &Shelf| shelf.by_rel.get(&file.rel).copied().filter(is_free);
        let by_path = |shelf: &Shelf| self.by_path(shelf, file).filter(is_free);
        // A title that is here keeps to its own library.
        let is_new = !own.titles.contains_key(&title.id);
        let in_off = || {
            is_new
                .then(|| by_id(off).or_else(|| by_path(off)))
                .flatten()
        };
        by_id(own)
            .or_else(|| by_path(own))
            .or_else(in_off)
            .or_else(|| self.in_folders.get(file.rel.as_str()).copied())
            .or_else(|| self.by_mark(title, file).filter(is_free))
    }

    /// Whether a title's row may become another title's.
    fn is_free(&self, item: &Item, kind: Kind) -> bool {
        let is_named = item.root == ROOT && self.titles.contains(item.rel.as_str());
        !is_named && item.kind == kind && !self.used_items.contains(&item.id)
    }

    fn plan(&mut self, given: &Given<'_>, kind: Kind) -> Plan {
        let (known, title) = (self.known, given.title);
        // Which path a folder library's file is only the whole answer says.
        let may_be_folders = |file: &Found<'_>| self.like_folders.contains(file.rel.as_str());
        let is_unsure = !self.is_whole
            && !known.own.titles.contains_key(&title.id)
            && given.files.iter().any(may_be_folders);
        if is_unsure {
            return Plan {
                item: None,
                is_held: true,
                files: vec![None; given.files.len()],
            };
        }
        let mut files = Vec::with_capacity(given.files.len());
        for file in &given.files {
            let row = self.file(title, file);
            self.used_files.extend(row);
            files.push(row);
        }
        let by_id = known.own.titles.get(&title.id);
        let by_id = by_id.or_else(|| known.off.titles.get(&title.id));
        let mut item = by_id.copied().filter(|id| !self.used_items.contains(id));
        if item.is_none() {
            // The title one of its files belonged to.
            let owners = files.iter().flatten().map(|at| known.files[*at].item);
            let mut owners = owners.filter_map(|id| known.items.get(&id));
            let owner = owners.find(|owner| self.is_free(owner, kind));
            item = owner.map(|owner| owner.id);
        }
        let mut is_held = false;
        if item.is_none() {
            let name = title.nfo.title.as_deref();
            let same = name.and_then(|name| self.lost_titles.get(name));
            let same = same.into_iter().flatten();
            let same: Vec<&Item> = same
                .filter_map(|id| known.items.get(id))
                .filter(|item| self.is_free(item, kind))
                .collect();
            if self.is_whole {
                // Its files were replaced by others: My List still has it.
                if let [one] = same[..]
                    && one.year == title.nfo.year
                    && !is_other(one, title)
                {
                    item = Some(one.id);
                }
            } else {
                is_held = !same.is_empty();
            }
            is_held |= name.is_none();
        }
        self.used_items.extend(item);
        Plan {
            item,
            is_held,
            files,
        }
    }
}

// ── writing ────────────────────────────────────────────────────────────────────

type Columns = Vec<(&'static str, Sql)>;

fn sql(text: Option<&str>) -> Sql {
    text.map_or(Sql::Null, |t| Sql::Text(t.to_string()))
}

/// A file's columns, but for when it was read.
fn file_columns(library: &Library, item: i64, file: &Found<'_>) -> Columns {
    let source = file.source;
    let label = source.label(file.of);
    let label = label.as_deref();
    let label = label.or_else(|| resolution_label(source.width, source.height));
    let path = Some(source.path.as_str()).filter(|p| !p.is_empty());
    let episode = file.episode;
    let still = episode.and_then(|e| e.still);
    vec![
        ("itemId", item.into()),
        ("libraryId", library.id.into()),
        ("root", sql(Some(ROOT))),
        ("relPath", sql(Some(&file.rel))),
        ("remotePath", sql(path)),
        ("size", source.size.into()),
        ("container", sql(source.container.as_deref())),
        ("duration", source.duration.into()),
        ("width", source.width.into()),
        ("height", source.height.into()),
        ("videoCodec", sql(source.video_codec.as_deref())),
        ("hdr", sql(source.hdr)),
        ("audioTracks", sql(Some(&source.audio))),
        ("subtitleTracks", sql(Some(&source.subtitles))),
        ("sidecars", sql(Some(&source.sidecars))),
        ("versionLabel", sql(label)),
        // The version of an episode's picture: its address carries it, and nothing else reads it.
        ("mtimeMs", (still.unwrap_or(0) as f64).into()),
        ("probeError", Sql::Null),
        ("keyframes", Sql::Null),
        ("missingSince", Sql::Null),
        ("season", episode.map(|e| e.season).into()),
        ("episode", episode.map(|e| e.number).into()),
        ("episodeEnd", episode.and_then(|e| e.end).into()),
        ("episodeTitle", sql(episode.and_then(|e| e.name.as_deref()))),
        ("nfo", sql(episode.map(|e| e.nfo.as_str()))),
        ("thumb", sql(still.map(|_| ROOT))),
        ("thumbSeen", Sql::Null),
    ]
}

/// A title as it is stored now.
struct Stored {
    item: Item,
    is_new: bool,
    /// It was a folder library's.
    is_adopted: bool,
    files: Vec<i64>,
}

/// A title's row and its files', in one transaction. `item`, `rows`: the rows they have already.
fn store(
    c: &mut Connection,
    library: &Library,
    given: &Given<'_>,
    item: Option<i64>,
    rows: &[Option<i64>],
    now: u64,
) -> rusqlite::Result<Stored> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // As it is now: the admin may have chosen another match since the sync began.
    let before = match item {
        Some(id) => items(&tx, "id = ?1", [id])?.pop(),
        None => None,
    };
    let (title, nfo) = (given.title, &given.title.nfo);
    let mut item = Item {
        id: 0,
        library: library.id,
        kind: library.kind,
        root: ROOT.to_string(),
        rel: title.id.clone(),
        name: nfo.title.clone().unwrap_or_default(),
        year: nfo.year.clone(),
        hint: nfo.tmdb_id,
        pin: None,
        matched: None,
        matched_at: None,
        art: title.art.clone(),
        nfo: Some(nfo.clone()),
        missing_since: None,
    };
    if let Some(b) = &before {
        if nfo.title.is_none() {
            item.name.clone_from(&b.name);
        }
        (item.id, item.pin, item.matched) = (b.id, b.pin, b.matched);
        let is_same = item.name == b.name && item.year == b.year && item.hint == b.hint;
        // One without a match is tried again under what Jellyfin calls it.
        let is_moved = b.root != ROOT || b.rel != item.rel;
        if is_same && (!is_moved || b.is_matched()) {
            item.matched_at = b.matched_at;
        }
    }
    let kind = match item.kind {
        Kind::Movie => "movie",
        Kind::Series => "series",
    };
    let (art, words) = (item.art.as_ref().map(Art::to_json), nfo.to_json());
    let mut columns: Columns = vec![
        ("libraryId", library.id.into()),
        ("kind", sql(Some(kind))),
        ("root", sql(Some(ROOT))),
        ("relPath", sql(Some(&item.rel))),
        ("name", sql(Some(&item.name))),
        ("year", sql(item.year.as_deref())),
        ("tmdbIdHint", item.hint.into()),
        ("art", sql(art.as_deref())),
        ("nfo", sql(Some(&words))),
        ("missingSince", Sql::Null),
    ];
    if before.is_some() {
        if item.matched_at.is_none() {
            columns.push(("matchedAt", Sql::Null));
        }
        update_row(&tx, "local_items", item.id.into(), &columns, now)?;
    } else {
        item.id = insert_row(&tx, "local_items", &columns, now)?;
    }
    let read_at = [("probedAt", Sql::Text(sequelize_date(now)))];
    let mut files = Vec::with_capacity(rows.len());
    for (file, row) in given.files.iter().zip(rows) {
        let mut columns = file_columns(library, item.id, file);
        files.push(if let Some(id) = *row {
            if update_row(&tx, "media_files", id.into(), &columns, now)? {
                update_row(&tx, "media_files", id.into(), &read_at, now)?;
            }
            id
        } else {
            columns.extend(read_at.clone());
            insert_row(&tx, "media_files", &columns, now)?
        });
    }
    tx.commit()?;
    Ok(Stored {
        is_new: before.is_none(),
        is_adopted: before.is_some_and(|b| b.root != ROOT),
        item,
        files,
    })
}

// ── the libraries ──────────────────────────────────────────────────────────────

/// A library on the server.
struct Remote<'a> {
    id: &'a str,
    name: Option<&'a str>,
    /// As in `libraries`.
    kind: &'static str,
}

/// jellyfin.ts jellyfinLibraries: those of films and shows. None: the answer is no list.
fn libraries_of(answer: &Value) -> Option<Vec<Remote<'_>>> {
    let all = answer.as_array()?.iter().filter_map(|folder| {
        Some(Remote {
            id: folder["ItemId"].as_str().filter(|id| is_id(id))?,
            name: folder["Name"].as_str(),
            kind: match folder["CollectionType"].as_str()? {
                "movies" => "movies",
                "tvshows" => "series",
                _ => return None,
            },
        })
    });
    Some(all.collect())
}

/// A row of `libraries` that comes from Jellyfin.
struct Row {
    id: i64,
    remote: String,
    is_on: bool,
    /// Switched off here, for being gone.
    was_gone: bool,
}

/// Jellyfin's libraries as rows: new ones added, renamed ones renamed, those that are gone switched off
/// (their titles stay) and on again when they are back.
fn store_libraries(c: &mut Connection, remote: &[Remote<'_>], now: u64) -> rusqlite::Result<()> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let known: Vec<Row> = tx
        .prepare("SELECT id, CAST(folders AS TEXT), IFNULL(enabled, 0), lastScanSummary IS ?1 FROM libraries WHERE source = 'jellyfin' ORDER BY id")?
        .query_map([GONE], |r| {
            let folders: Option<String> = r.get(1)?;
            let folders: Option<Vec<String>> = folders.and_then(|f| serde_json::from_str(&f).ok());
            Ok(Row {
                id: r.get(0)?,
                remote: folders.and_then(|f| f.into_iter().next()).unwrap_or_default(),
                is_on: r.get(2)?,
                was_gone: r.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let switch = |is_on: bool| ("enabled", Sql::Integer(is_on.into()));
    for there in remote {
        let mut columns: Columns = vec![("kind", sql(Some(there.kind)))];
        if let Some(name) = there.name {
            columns.push(("name", sql(Some(name))));
        }
        if let Some(row) = known.iter().find(|row| row.remote == there.id) {
            if !row.is_on && row.was_gone {
                columns.push(switch(true));
                // No longer switched off for being gone: an admin's switch-off must hold.
                columns.push(("lastScanSummary", Sql::Null));
            }
            update_row(&tx, "libraries", row.id.into(), &columns, now)?;
        } else {
            let folders = json!([there.id]).to_string();
            columns.extend([
                ("folders", sql(Some(&folders))),
                ("source", sql(Some(ROOT))),
                switch(true),
            ]);
            insert_row(&tx, "libraries", &columns, now)?;
        }
    }
    let gone = [switch(false), ("lastScanSummary", sql(Some(GONE)))];
    for row in known.iter().filter(|row| row.is_on) {
        if !remote.iter().any(|there| there.id == row.remote) {
            update_row(&tx, "libraries", row.id.into(), &gone, now)?;
        }
    }
    tx.commit()
}

// ── the sync ───────────────────────────────────────────────────────────────────

/// What a sync works with: library_scan.rs `scan` takes it as its `Jellyfin`.
pub struct JfCtx<'a, M, S> {
    pub scan: &'a ScanCtx<'a, M>,
    pub server: &'a S,
}

/// jellyfinSync.ts ensureJellyfinLibraries. Ok(Some): why nothing was changed, for the scan's line. An error:
/// the database's.
pub async fn ensure_libraries<M: Matcher, S: Server>(
    x: &JfCtx<'_, M, S>,
) -> Result<Option<String>, String> {
    let answer = x.server.get(LIBRARIES, LIBRARIES_LIMIT);
    let answer = answer.await;
    let remote = answer.as_ref().map_err(String::as_str).and_then(|answer| {
        let remote = libraries_of(answer);
        remote.ok_or("its answer holds no list")
    });
    let remote = match remote {
        Ok(remote) => remote,
        Err(why) => {
            crate::log(json!({ "event": "jellyfin_libraries_unread", "error": why }));
            let note = format!("Jellyfin: not reachable ({why}); nothing changed");
            return Ok(Some(note));
        }
    };
    if remote.is_empty() {
        let sql =
            "SELECT EXISTS (SELECT 1 FROM libraries WHERE source = 'jellyfin' AND enabled = 1)";
        let count = x.scan.with_db(|c| c.query_row(sql, [], |r| r.get(0)));
        let has_some: bool = count.await?;
        let note = "Jellyfin: it names no library of films or shows; nothing changed";
        return Ok(has_some.then(|| note.into()));
    }
    let now = x.scan.matcher.now_ms();
    let stored = x.scan.with_db(|c| store_libraries(c, &remote, now));
    stored.await?;
    Ok(None)
}

/// jellyfinSync.ts syncJellyfinLibrary: reads one library. The rows it saw, and whether the others are gone.
pub async fn sync<M: Matcher, S: Server>(
    x: &JfCtx<'_, M, S>,
    library: &Library,
    sum: &mut Summary,
) -> Synced {
    let mut seen = Synced::default();
    if let Err(why) = sync_into(x, library, sum, &mut seen).await {
        crate::log(
            json!({ "event": "jellyfin_library_unread", "library": library.id, "error": why }),
        );
        sum.skipped.push(format!("Jellyfin ({why})"));
        seen.is_complete = false;
    }
    seen
}

/// Whether a library's short list is to be told now: once a day. While its server's count never comes true
/// nothing of the library is ever marked missing, which somebody should see.
fn is_news(told: &Mutex<HashMap<i64, u64>>, library: i64, now: u64) -> bool {
    let day = now / DAY;
    let mut told = told.lock().unwrap_or_else(PoisonError::into_inner);
    told.insert(library, day) != Some(day)
}

/// Whether the server has this library now.
async fn is_named(server: &impl Server, library: &str) -> Result<(), String> {
    let answer = server.get(LIBRARIES, LIBRARIES_LIMIT).await?;
    let all = libraries_of(&answer).ok_or("its answer holds no list")?;
    let is_there = all.iter().any(|there| there.id == library);
    is_there
        .then_some(())
        .ok_or_else(|| "the server does not name this library".into())
}

async fn sync_into<M: Matcher, S: Server>(
    x: &JfCtx<'_, M, S>,
    library: &Library,
    sum: &mut Summary,
    seen: &mut Synced,
) -> Result<(), String> {
    let id = library.folders.first().filter(|id| is_id(id));
    let id = id.ok_or("this library has no Jellyfin id")?;
    is_named(x.server, id).await?;
    let content = Content::read(x.server, id, library.kind).await?;
    let known = x.scan.with_db(|c| Known::read(c, library)).await?;
    crate::log(json!({
        "event": "jellyfin_library_read", "library": library.id, "titles": content.titles.len(),
        "episodes": content.episodes.len(), "is_whole": content.is_whole,
    }));
    if content.titles.is_empty() && !known.own.titles.is_empty() {
        return Err("the library came back empty".into());
    }
    let given = content.given();
    if given.iter().all(|g| g.files.is_empty()) && !known.own.by_rel.is_empty() {
        let why = match library.kind {
            Kind::Movie => "its films came back without files",
            Kind::Series => "its shows came back without episodes",
        };
        return Err(why.into());
    }
    if !content.is_whole {
        static TOLD: LazyLock<Mutex<HashMap<i64, u64>>> = LazyLock::new(Mutex::default);
        if is_news(&TOLD, library.id, x.scan.matcher.now_ms()) {
            crate::log(json!({
                "event": "jellyfin_list_short", "library": library.id, "came_and_counted": content.short,
                "effect": "nothing of this library is marked missing until its list is whole",
            }));
        }
        let note = "part of Jellyfin's list, which was cut short";
        sum.skipped.push(note.into());
    }

    let mut planner = Planner::new(&known, &given, content.is_whole);
    let mut plans = Vec::with_capacity(given.len());
    // Before anything is written, so that a title that cannot be stored now is not taken for a missing one.
    for g in &given {
        let plan = planner.plan(g, library.kind);
        seen.items.extend(known.own.titles.get(&g.title.id));
        seen.items.extend(plan.item);
        let files = plan.files.iter().flatten();
        seen.files.extend(files.map(|at| known.files[*at].id));
        plans.push(plan);
    }
    let began = x.scan.matcher.now_ms();
    for (g, plan) in given.iter().zip(&plans) {
        if g.files.is_empty() || plan.is_held {
            continue;
        }
        sum.titles += 1;
        let rows = plan.files.iter().map(|at| at.map(|at| known.files[at].id));
        let rows: Vec<Option<i64>> = rows.collect();
        let now = x.scan.matcher.now_ms();
        let stored = x
            .scan
            .with_db(|c| store(c, library, g, plan.item, &rows, now));
        let done = match stored.await {
            Err(why) => Err(why),
            Ok(stored) => {
                sum.added += usize::from(stored.is_new);
                sum.adopted += usize::from(stored.is_adopted);
                seen.items.insert(stored.item.id);
                seen.files.extend(stored.files);
                let mut item = stored.item;
                let imdb = g.title.nfo.imdb_id.as_deref();
                let done = decorate(x.scan, &mut item, imdb).await;
                sum.count(&item);
                done
            }
        };
        if let Err(why) = done {
            sum.failed += 1;
            crate::log(
                json!({ "event": "library_title_failed", "library": library.id, "error": why }),
            );
        }
    }
    if content.is_whole {
        // What a folder library had of these titles and Jellyfin has not: not shown, and not removed.
        let (since, now) = (
            sequelize_date(began),
            sequelize_date(x.scan.matcher.now_ms()),
        );
        let hidden = x.scan.with_db(|c| {
            c.execute(
                "UPDATE media_files SET missingSince = ?1, updatedAt = ?2 WHERE missingSince IS NULL AND root != 'jellyfin'
                 AND itemId IN (SELECT id FROM local_items WHERE libraryId = ?3 AND root = 'jellyfin')",
                params![since, now, library.id],
            )
        });
        hidden.await?;
    }
    seen.is_complete = content.is_whole;
    Ok(())
}

impl<M: Matcher, S: Server> Jellyfin for JfCtx<'_, M, S> {
    async fn ensure_libraries(&self) -> Option<String> {
        let done = ensure_libraries(self).await;
        done.unwrap_or_else(|why| Some(format!("Jellyfin: its libraries were not stored ({why})")))
    }

    async fn sync(&self, library: &Library, sum: &mut Summary) -> Synced {
        sync(self, library, sum).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrich_run::Run;
    use crate::enrich_sources::{Got, Take, Web};
    use crate::library_probe::{Failed, Probe};
    use crate::library_scan::{ByTmdb, Disks, scan};
    use crate::list_source::Pace;
    use crate::title_clean::Rules;
    use crate::tmdb_http::{Said, stand_in_with};
    use portalcast_base::testing::fill;
    use rusqlite::types::ValueRef;
    use serde_json::Map;
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const TABLES: [(&str, &str); 9] = [
        ("libraries", "id"),
        ("local_items", "id"),
        ("media_files", "id"),
        ("content_meta", "id"),
        ("content_genres", "contentId, id"),
        ("content_countries", "contentId, id"),
        ("content_themes", "contentId, id"),
        ("people", "id"),
        ("title_people", "titleKey, rowid"),
    ];

    fn recorded() -> &'static Value {
        static ALL: LazyLock<Value> = LazyLock::new(|| {
            let file = portalcast_base::testing::cases().join("jellyfin-sync.json");
            serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
        });
        &ALL
    }

    fn list_of(v: &Value) -> &[Value] {
        v.as_array().map_or(&[], Vec::as_slice)
    }

    // ── what is outside ────────────────────────────────────────────────────────

    /// TMDB as it was recorded; what was not asked in Node is a failure.
    #[derive(Default)]
    struct Tmdb {
        now: AtomicU64,
        answers: Mutex<Vec<Value>>,
        asked: Mutex<Vec<(u64, String)>>,
    }

    impl Pace for Tmdb {
        fn now_ms(&self) -> u64 {
            self.now.load(Ordering::SeqCst)
        }

        async fn wait(&self, ms: u64) {
            self.now.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl Web for Tmdb {
        async fn tmdb(&self, path: &str) -> Said {
            let asked = (self.now_ms(), path.to_string());
            self.asked.lock().unwrap().push(asked);
            let answers = self.answers.lock().unwrap();
            let answer = answers.iter().find(|a| a["ask"] == path);
            let answer = answer.unwrap_or_else(|| panic!("Node did not ask {path}"));
            answer
                .get("json")
                .map_or(Said::Missing, |json| Said::Json(json.clone()))
        }

        fn omdb_keys(&self) -> usize {
            0
        }

        async fn omdb(&self, _: usize, _: &str) -> Got {
            Got::NoAnswer
        }

        async fn tvmaze(&self, _: &str) -> Got {
            Got::NoAnswer
        }

        async fn ratings_file(&self, _: Take<'_>) -> Result<(), String> {
            Err("away".into())
        }
    }

    /// Jellyfin: the questions Node asked, in its order, with their answers. Which libraries there are is asked
    /// before each one is read, and Node does not: the second has that answer.
    #[derive(Default)]
    struct Stand(Mutex<VecDeque<Value>>, Mutex<Value>);

    impl Stand {
        fn answer(&self, path: &str) -> Value {
            let mut answers = self.0.lock().unwrap();
            if path == LIBRARIES && answers.front().is_none_or(|a| a["ask"] != path) {
                return self.1.lock().unwrap().clone();
            }
            let answer = answers.pop_front().unwrap_or_default();
            assert_eq!(answer["ask"], path, "Node did not ask this now");
            answer
        }

        /// Whether every question was asked that there was reason to ask.
        fn is_done(&self) -> bool {
            self.0.lock().unwrap().is_empty() || self.1.lock().unwrap().get("json").is_none()
        }
    }

    impl Server for Stand {
        async fn get(&self, path: &str, _: Duration) -> Result<Value, String> {
            let answer = self.answer(path);
            if let Some(status) = answer["status"].as_u64() {
                return Err(refused(status.try_into().unwrap(), path));
            }
            match answer["error"].as_str() {
                Some(why) => Err(why.into()),
                None => Ok(answer["json"].clone()),
            }
        }
    }

    type Tables = BTreeMap<String, Vec<Map<String, Value>>>;

    /// Rows without what may differ: when they were last written, and tags' ids.
    fn comparable(table: &str, mut row: Map<String, Value>) -> Map<String, Value> {
        row.remove("updatedAt");
        row.remove("probedAt");
        if table.starts_with("content_") && table != "content_meta" {
            row.remove("id");
        }
        row
    }

    fn tables_of(v: &Value) -> Tables {
        let all = v.as_object().into_iter().flatten();
        all.map(|(table, rows)| {
            let rows = list_of(rows).iter();
            let rows = rows.map(|r| comparable(table, r.as_object().unwrap().clone()));
            (table.clone(), rows.collect())
        })
        .collect()
    }

    struct Home {
        tmdb: Tmdb,
        jellyfin: Stand,
        db: Mutex<Connection>,
        rules: Rules,
        disks: Disks,
    }

    impl Home {
        fn new() -> Home {
            let conn = Connection::open_in_memory().unwrap();
            assert!(crate::schema::prepare(&conn).failures.is_empty());
            Home {
                tmdb: Tmdb::default(),
                jellyfin: Stand::default(),
                db: Mutex::new(conn),
                rules: Rules::new(None),
                disks: Disks::default(),
            }
        }

        /// One that has read Jellyfin's libraries once.
        async fn after_the_first() -> Home {
            let home = Home::new();
            let first = &recorded()["fresh"];
            assert_eq!(home.take(first).await, first["said"]);
            home
        }

        async fn scan(&self, only: Option<i64>) -> String {
            let run = Run {
                web: &self.tmdb,
                db: &self.db,
                rules: &self.rules,
                imdb: None,
                is_tvmaze_on: false,
                omdb_a_key: 0,
            };
            let matcher = ByTmdb(&run);
            let probe: Box<Probe> = Box::new(|_| Box::pin(async { Err(Failed::NotThere) }));
            let is_streaming = || false;
            let x = ScanCtx {
                matcher: &matcher,
                db: &self.db,
                disks: &self.disks,
                probe: &*probe,
                is_streaming: &is_streaming,
            };
            let jellyfin = JfCtx {
                scan: &x,
                server: &self.jellyfin,
            };
            scan(&x, Some(&jellyfin), only).await.unwrap()
        }

        /// One recorded step.
        async fn take(&self, step: &Value) -> String {
            let now = step["now"].as_u64().unwrap();
            self.tmdb.now.store(now, Ordering::SeqCst);
            *self.tmdb.answers.lock().unwrap() = list_of(&step["asks"]).to_vec();
            self.tmdb.asked.lock().unwrap().clear();
            *self.jellyfin.0.lock().unwrap() = list_of(&step["questions"]).to_vec().into();
            let mut questions = list_of(&step["questions"]).iter();
            let libraries = questions.rfind(|q| q["ask"] == LIBRARIES);
            *self.jellyfin.1.lock().unwrap() = match libraries {
                Some(answer) => answer.clone(),
                None => json!({ "json": step["libraries"] }),
            };
            // The server was used on each of the last days (cleanup.rs `clock_is_trusted`).
            for day in 0..5 {
                let sql = "INSERT INTO security_events (kind, ip, createdAt) VALUES ('x', 'x', ?1)";
                let at = sequelize_date(now - day * DAY);
                self.db.lock().unwrap().execute(sql, [at]).unwrap();
            }
            self.scan(step["only"].as_i64()).await
        }

        fn dump(&self) -> Tables {
            let conn = self.db.lock().unwrap();
            let rows = |table: &str, order: &str| {
                let sql = format!("SELECT * FROM {table} ORDER BY {order}");
                let mut read = conn.prepare(&sql).unwrap();
                let names: Vec<String> = read.column_names().map(|c| c.to_string()).collect();
                let rows = read.query_map([], |r| {
                    let mut row = Map::new();
                    for (i, name) in names.iter().enumerate() {
                        let value = match r.get_ref(i)? {
                            ValueRef::Null => continue,
                            ValueRef::Integer(n) => json!(n),
                            // JavaScript has one kind of number.
                            ValueRef::Real(f) if f.fract() == 0.0 => json!(f as i64),
                            ValueRef::Real(f) => json!(f),
                            ValueRef::Text(s) => json!(std::str::from_utf8(s).unwrap()),
                            ValueRef::Blob(_) => panic!("a blob in {table}"),
                        };
                        row.insert(name.clone(), value);
                    }
                    Ok(comparable(table, row))
                });
                rows.unwrap().collect::<Result<_, _>>().unwrap()
            };
            let all = TABLES.iter();
            all.map(|(table, order)| ((*table).to_string(), rows(table, order)))
                .collect()
        }

        /// What is there, and shown: (titles, files).
        fn ids(&self) -> (Vec<i64>, Vec<i64>) {
            let conn = self.db.lock().unwrap();
            let of = |table: &str| {
                let sql = format!("SELECT id FROM {table} WHERE missingSince IS NULL ORDER BY id");
                let mut read = conn.prepare(&sql).unwrap();
                let ids = read.query_map([], |r| r.get(0)).unwrap();
                ids.collect::<Result<Vec<i64>, _>>().unwrap()
            };
            (of("local_items"), of("media_files"))
        }

        fn count(&self, sql: &str) -> i64 {
            let conn = self.db.lock().unwrap();
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        }

        fn execute(&self, sql: &str) {
            self.db.lock().unwrap().execute_batch(sql).unwrap();
        }
    }

    // ── against Node ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn the_same_server_gives_the_same_rows_as_in_node() {
        let (mut same, mut kept) = (0, 0);
        let mut fresh = tables_of(&recorded()["fresh"]["after"]);
        for (table, _) in TABLES {
            fresh.entry(table.to_string()).or_default();
        }
        for scenario in list_of(&recorded()["scenarios"]) {
            // Some begin before Jellyfin was connected.
            let before = &scenario["before"];
            let is_first = scenario["begins"] == true;
            let (home, mut want) = if is_first {
                let home = Home::new();
                fill(&home.db.lock().unwrap(), before);
                (home, tables_of(before))
            } else {
                (Home::after_the_first().await, fresh.clone())
            };
            for step in list_of(&scenario["steps"]) {
                let label = format!("{}, {}", scenario["name"], step["name"]);
                let had = home.ids();
                let said = home.take(step).await;
                if step["differs"] == true {
                    let keeps = list_of(&step["keeps"]);
                    for keep in keeps {
                        let all = home.dump();
                        let row = all["media_files"].iter().find(|f| f["id"] == keep[0]);
                        for (column, want) in keep[1].as_object().unwrap() {
                            let got = row.and_then(|row| row.get(column));
                            assert_eq!(got.unwrap_or(&Value::Null), want, "{label}: {keep}");
                        }
                    }
                    if keeps.is_empty() {
                        assert_eq!(home.ids(), had, "{label}: {said}");
                    }
                    kept += 1;
                    continue;
                }
                assert!(home.jellyfin.is_done(), "{label}");
                assert_eq!(said, step["said"], "{label}");
                let now = step["now"].as_u64().unwrap();
                let asked = home.tmdb.asked.lock().unwrap().clone().into_iter();
                let asked: Vec<Value> = asked.map(|(at, ask)| json!([at - now, ask])).collect();
                let asks = list_of(&step["asks"]).iter();
                let asks: Vec<Value> = asks.map(|a| json!([a["at"], a["ask"]])).collect();
                assert_eq!(asked, asks, "{label}");
                want.extend(tables_of(&step["after"]));
                let got = home.dump();
                for (table, want) in &want {
                    let got = &got[table];
                    assert_eq!(got.len(), want.len(), "{label}: {table}\n{got:?}");
                    for (got, want) in got.iter().zip(want) {
                        assert_eq!(got, want, "{label}: {table}");
                    }
                }
                same += 1;
            }
        }
        assert!(same >= 15 && kept >= 11, "{same}, {kept}");
    }

    #[test]
    fn items_are_read_as_node_reads_them() {
        let pure = &recorded()["pure"];
        for case in list_of(&pure["items"]) {
            assert_eq!(nfo_of(&case[0]).to_json(), case[1], "{}", case[0]);
            let art = art_of(&case[0]).map_or("null".into(), |art| art.to_json());
            assert_eq!(art, case[2], "{}", case[0]);
        }
        for case in list_of(&pure["sources"]) {
            let s = Source::read(&case[0]).unwrap();
            let got = json!({
                "size": s.size, "container": s.container, "duration": s.duration, "width": s.width, "height": s.height,
                "videoCodec": s.video_codec, "hdr": s.hdr, "audioTracks": s.audio, "subtitleTracks": s.subtitles, "sidecars": s.sidecars,
            });
            assert_eq!(got, case[1], "{}", case[0]);
            assert_eq!(json!([s.label(2), s.label(1)]), json!([case[2], case[3]]));
        }
        for case in list_of(&pure["stills"]) {
            assert_eq!(json!(still_version(case[0].as_str().unwrap())), case[1]);
        }
        assert!(list_of(&pure["items"]).len() >= 15 && list_of(&pure["sources"]).len() >= 12);
    }

    // ── pages ──────────────────────────────────────────────────────────────────

    /// Gives `items` items; `counted`: how many it says there are.
    struct Pages {
        items: usize,
        counted: Option<usize>,
        /// It gives the first page again and again.
        is_stuck: bool,
        asked: Mutex<Vec<String>>,
    }

    impl Server for Pages {
        async fn get(&self, path: &str, _: Duration) -> Result<Value, String> {
            self.asked.lock().unwrap().push(path.to_string());
            let start = path.split("StartIndex=").nth(1).unwrap();
            let start: usize = start.split('&').next().unwrap().parse().unwrap();
            let start = if self.is_stuck { 0 } else { start };
            let ids = (start..self.items).take(PAGE);
            let items: Vec<Value> = ids
                .map(|i| json!({ "Id": format!("{:032x}", i + 1) }))
                .collect();
            Ok(match self.counted {
                Some(n) => json!({ "Items": items, "TotalRecordCount": n }),
                None => json!({ "Items": items }),
            })
        }
    }

    #[tokio::test]
    async fn pages_are_asked_for_as_node_asks_and_a_short_list_is_noticed() {
        let films = recorded()["films"].as_str().unwrap();
        let pages = |items, counted, is_stuck| Pages {
            items,
            counted,
            is_stuck,
            asked: Mutex::default(),
        };
        let mut cases = 0;
        for case in list_of(&recorded()["pure"]["pages"]) {
            let items = usize::try_from(case[1].as_u64().unwrap()).unwrap();
            if case[0] == "no total" {
                continue;
            }
            let server = pages(items, Some(items), false);
            let got = list(&server, films, "Movie", Title::read).await.unwrap();
            assert_eq!(json!(*server.asked.lock().unwrap()), case[2], "{}", case[0]);
            assert_eq!(
                (json!(got.all.len()), got.is_whole),
                (case[3].clone(), true)
            );
            cases += 1;
        }
        assert_eq!(cases, 4);
        for (items, counted, is_stuck, questions, is_whole) in [
            (0, None, false, 1, true),
            (250, None, false, 2, true),
            (2, Some(3), false, 1, false),
            (250, Some(600), false, 2, false),
            // Counting is switched off there: 0, and the page is full.
            (200, Some(0), false, 1, false),
            (200, None, true, 2, false),
            (200, Some(900), true, 2, false),
        ] {
            let server = pages(items, counted, is_stuck);
            let got = list(&server, films, "Movie", Title::read).await.unwrap();
            let asked = server.asked.lock().unwrap().len();
            assert_eq!(
                (asked, got.is_whole),
                (questions, is_whole),
                "{items} {counted:?}"
            );
        }
    }

    // ── what is known stays ────────────────────────────────────────────────────

    /// The first step again, an hour later, with its questions changed.
    fn again(change: impl Fn(&mut Vec<Value>)) -> Value {
        let mut step = recorded()["fresh"].clone();
        step["now"] = json!(step["now"].as_u64().unwrap() + 3_600_000);
        change(step["questions"].as_array_mut().unwrap());
        step
    }

    fn items_in(question: &mut Value) -> &mut Vec<Value> {
        question["json"]["Items"].as_array_mut().unwrap()
    }

    #[tokio::test]
    async fn each_question_without_an_answer_removes_nothing() {
        // The libraries, the films, the shows, the episodes.
        for place in 0..4 {
            for wrong in [
                json!({ "error": "away" }),
                json!({ "status": 500 }),
                json!({ "json": null }),
                json!({ "json": {} }),
                json!({ "json": "<html>" }),
            ] {
                let home = Home::after_the_first().await;
                let had = home.ids();
                let step = again(|questions| {
                    let ask = questions[place]["ask"].clone();
                    questions[place] = wrong.clone();
                    questions[place]["ask"] = ask;
                    if place == 2 {
                        // Without its shows nobody asks for its episodes.
                        questions.pop();
                    }
                });
                let said = home.take(&step).await;
                assert!(said.contains("not reachable"), "{place} {wrong}: {said}");
                assert_eq!(home.ids(), had, "{place} {wrong}");
                assert_eq!(
                    home.count("SELECT COUNT(*) FROM libraries WHERE enabled = 1"),
                    2
                );
            }
        }
    }

    #[tokio::test]
    async fn the_same_again_writes_only_when_it_was() {
        let home = Home::after_the_first().await;
        let step = again(|_| {});
        home.take(&step).await;
        let since = sequelize_date(step["now"].as_u64().unwrap());
        for (table, written) in [
            ("libraries", 2),
            ("local_items", 0),
            ("media_files", 0),
            ("content_meta", 0),
        ] {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE updatedAt >= '{since}'");
            assert_eq!(home.count(&sql), written, "{table}");
        }
    }

    #[tokio::test]
    async fn a_library_is_on_again_when_it_is_back() {
        let home = Home::after_the_first().await;
        let on = || home.count("SELECT COUNT(*) FROM libraries WHERE enabled = 1");
        // None at all is no answer to go by.
        let said = home
            .take(&again(|questions| questions[0]["json"] = json!([])))
            .await;
        assert!(said.contains("nothing changed"), "{said}");
        assert_eq!(on(), 2);
        let without_films = again(|questions| {
            questions[0]["json"].as_array_mut().unwrap().remove(0);
            questions.remove(1);
        });
        let had = home.ids();
        home.take(&without_films).await;
        assert_eq!(on(), 1);
        home.take(&again(|_| {})).await;
        assert_eq!(on(), 2);
        assert_eq!(home.ids(), had);
        // One the admin switched off stays so.
        home.execute(
            "UPDATE libraries SET enabled = 0, lastScanSummary = 'x' WHERE kind = 'movies'",
        );
        home.take(&again(|questions| {
            questions.remove(1);
        }))
        .await;
        assert_eq!(on(), 1);
    }

    #[test]
    fn what_an_admin_switches_off_after_it_came_back_stays_off() {
        let home = Home::new();
        home.execute(&format!(
            "INSERT INTO libraries (name, kind, folders, source, enabled, lastScanSummary, createdAt, updatedAt) VALUES ('Films', 'movies', '[\"a\"]', '{ROOT}', 0, '{GONE}', '', '')"
        ));
        let back = [Remote {
            id: "a",
            name: Some("Films"),
            kind: "movies",
        }];
        let store = || store_libraries(&mut home.db.lock().unwrap(), &back, 5).unwrap();
        let on = || home.count("SELECT COUNT(*) FROM libraries WHERE enabled = 1");
        store();
        assert_eq!(on(), 1);
        home.execute("UPDATE libraries SET enabled = 0");
        store();
        assert_eq!(on(), 0);
    }

    /// Everything with other ids, as after the library was made anew.
    fn renumbered(question: &mut Value) {
        let text = question["json"].to_string().replace("\"0000", "\"abcd");
        question["json"] = serde_json::from_str(&text).unwrap();
    }

    #[tokio::test]
    async fn a_show_with_a_new_id_waits_for_a_whole_answer() {
        let home = Home::after_the_first().await;
        let had = home.ids();
        // Of its episodes only one that was not known.
        let step = again(|questions| {
            questions[2..].iter_mut().for_each(renumbered);
            let episodes = items_in(&mut questions[3]);
            episodes.truncate(1);
            episodes[0]["MediaSources"][0]["Path"] = "/data/shows/Lantern Bay/new.mkv".into();
        });
        let said = home.take(&step).await;
        assert!(said.contains("Shows: 0 titles, 0 new"), "{said}");
        assert_eq!(home.ids(), had);
        home.take(&again(|questions| {
            questions[2..].iter_mut().for_each(renumbered);
        }))
        .await;
        assert_eq!(home.ids(), had);
        let renamed = "SELECT COUNT(*) FROM local_items WHERE relPath LIKE 'abcd%'";
        assert_eq!(home.count(renamed), 1);
    }

    #[tokio::test]
    async fn a_film_whose_file_was_replaced_is_the_same_title() {
        let home = Home::after_the_first().await;
        let titles = home.ids().0;
        let step = again(|questions| {
            renumbered(&mut questions[1]);
            let film = &mut items_in(&mut questions[1])[0];
            film["MediaSources"][0]["Path"] = "/data/films/better/another name.mkv".into();
        });
        let said = home.take(&step).await;
        assert!(said.contains("Films: 4 titles, 0 new"), "{said}");
        assert_eq!(home.ids().0, titles);
    }

    #[tokio::test]
    async fn a_title_without_files_is_not_removed() {
        let home = Home::after_the_first().await;
        let titles = home.ids().0;
        let step = again(|questions| {
            items_in(&mut questions[1])[0]["MediaSources"] = json!([]);
        });
        for _ in 0..2 {
            home.take(&step).await;
            assert_eq!(home.ids().0, titles);
            home.execute("UPDATE media_files SET missingSince = '2026-01-01 00:00:00.000 +00:00' WHERE missingSince IS NOT NULL");
        }
        home.take(&again(|_| {})).await;
        let missing = "SELECT COUNT(*) FROM media_files WHERE missingSince IS NOT NULL";
        assert_eq!(home.count(missing), 0);
    }

    #[tokio::test]
    async fn titles_move_only_from_a_library_that_is_off_to_one_that_is_on() {
        let home = Home::after_the_first().await;
        home.execute(
            "INSERT INTO libraries (id, name, kind, source, folders, enabled, createdAt, updatedAt)
             VALUES (9, 'Other', 'movies', 'jellyfin', '[]', 1, '', '')",
        );
        let films = Library {
            id: 9,
            name: "Other".into(),
            kind: Kind::Movie,
            is_jellyfin: true,
            folders: Vec::new(),
        };
        // (whether the films' library is on, whether the other one is), and what the other may take.
        for (theirs, own, titles) in [(1, 1, 0), (1, 0, 0), (0, 0, 0), (0, 1, 4)] {
            home.execute(&format!(
                "UPDATE libraries SET enabled = {theirs} WHERE id = 1; UPDATE libraries SET enabled = {own} WHERE id = 9;"
            ));
            let known = Known::read(&home.db.lock().unwrap(), &films).unwrap();
            assert_eq!(known.off.titles.len(), titles, "{theirs} {own}");
        }
    }

    #[test]
    fn a_short_list_is_told_once_a_day() {
        let told = Mutex::default();
        let days = [(1, 5), (1, 5), (2, 5), (1, 6)];
        let news = days.map(|(library, day)| is_news(&told, library, day * DAY + 7));
        assert_eq!(news, [true, false, true, true]);
    }

    // ── the key ────────────────────────────────────────────────────────────────

    /// Answers one question with `answer`; what it was asked.
    async fn ask_once(answer: String) -> (Result<Value, String>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                assert_ne!(tcp.read_buf(&mut head).await.unwrap(), 0);
            }
            tcp.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8(head).unwrap()
        });
        let server = Online {
            upstream: stand_in_with(port, &["home.invalid"], LIMITS),
            facts: Facts::default(),
            address: Address::at("http://home.invalid:8096", "key-of-this-test").unwrap(),
        };
        let path = "/Items?ParentId=1";
        let got = server.get(path, Duration::from_secs(20)).await;
        (got, served.await.unwrap())
    }

    #[tokio::test]
    async fn the_key_is_in_headers_and_in_no_error() {
        let answer = |status: &str, more: &str, body: &str| {
            let length = body.len();
            format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{more}\r\n{body}")
        };
        let secrets = r#"{"wrong": "key-of-this-test at home.invalid"#;
        let to_itself = "Location: http://home.invalid:8096/key-of-this-test\r\n";
        for (answer, want) in [
            (answer("200 OK", "", "{\"a\":1}"), Ok(json!({ "a": 1 }))),
            (answer("200 OK", "", secrets), Err("not readable")),
            (answer("302 Found", to_itself, ""), Err("another address")),
            (
                answer("403 Forbidden", "", secrets),
                Err("refused the API key"),
            ),
            (
                answer("500 Oops", "", secrets),
                Err("Jellyfin answered 500 for /Items"),
            ),
        ] {
            let (got, head) = ask_once(answer).await;
            let (first, headers) = head.split_once("\r\n").unwrap();
            assert_eq!(first, "GET /Items?ParentId=1 HTTP/1.1");
            assert_eq!(headers.matches("key-of-this-test").count(), 2, "{headers}");
            match (got, want) {
                (Ok(got), Ok(want)) => assert_eq!(got, want),
                (Err(got), Err(want)) => {
                    assert!(got.contains(want), "{got}");
                    assert!(!got.contains("key-of") && !got.contains("home"), "{got}");
                }
                (got, want) => panic!("{got:?}, not {want:?}"),
            }
        }
    }

    #[test]
    fn without_settings_there_is_no_server_and_a_proxy_is_nodes() {
        let new = |facts: Facts, url: &str, key: &str| {
            let made = Online::new(Arc::default(), facts, url, key);
            made.map(|server| server.map(|s| s.address.base))
        };
        let direct = || Facts {
            direct: true,
            ..Facts::default()
        };
        assert_eq!(new(direct(), "", "k"), Ok(None));
        assert_eq!(new(direct(), "http://home.invalid", " "), Ok(None));
        assert_eq!(
            new(Facts::default(), "http://home.invalid", "k"),
            Err("proxy")
        );
        if crate::upstream::environment_is_direct() {
            let made = Some("http://home.invalid".to_string());
            assert_eq!(new(direct(), " http://home.invalid/ ", " k "), Ok(made));
        }
    }

    #[tokio::test]
    async fn a_film_of_another_year_in_another_place_is_new() {
        let home = Home::after_the_first().await;
        let step = again(|questions| {
            renumbered(&mut questions[1]);
            let film = &mut items_in(&mut questions[1])[1];
            film["ProductionYear"] = 2005.into();
            let path = "/srv/films/Glass Orchard (2019)/Glass Orchard (2019).mkv";
            film["MediaSources"][0]["Path"] = path.into();
        });
        let said = home.take(&step).await;
        assert!(said.contains("Films: 4 titles, 1 new"), "{said}");
    }

    /// Folder libraries' files, each of a title of its own: (place, year of the title).
    fn on_disk(files: &[(&str, Option<&str>)]) -> Known {
        let mut known = Known::default();
        for (at, (rel, year)) in files.iter().enumerate() {
            let id = at as i64;
            let name = file_name(&below(rel)).to_lowercase();
            known.folders.entry(name).or_default().push(at);
            known.files.push(KnownFile {
                id,
                item: id,
                rel: (*rel).into(),
                remote: String::new(),
                numbers: None,
            });
            let item = Item {
                id,
                library: 1,
                kind: Kind::Movie,
                root: "/media".into(),
                rel: (*rel).into(),
                name: String::new(),
                year: year.map(str::to_string),
                hint: None,
                pin: None,
                matched: None,
                matched_at: None,
                art: None,
                nfo: None,
                missing_since: None,
            };
            known.items.insert(id, item);
        }
        known
    }

    /// Which of them each path of a whole or a short answer gets, and whether its title waits.
    fn taken(known: &Known, is_whole: bool, paths: &[&str]) -> Vec<(Option<usize>, bool)> {
        let films = paths.iter().enumerate().map(|(i, path)| {
            let id = format!("{:032x}", i + 1);
            let film = json!({ "Name": "Heat", "ProductionYear": 1995, "MediaSources": [{ "Id": id, "Path": path }] });
            Title::read(&film, &id).unwrap()
        });
        let content = Content {
            titles: films.collect(),
            episodes: Vec::new(),
            is_whole,
            short: Vec::new(),
        };
        let given = content.given();
        let mut planner = Planner::new(known, &given, is_whole);
        let plans = given.iter().map(|g| planner.plan(g, Kind::Movie));
        plans.map(|plan| (plan.files[0], plan.is_held)).collect()
    }

    #[test]
    fn a_folders_file_goes_to_the_path_that_is_its_own_or_to_none() {
        let year = Some("1995");
        let (nested, loose) = ("/data/Heat (1995)/Heat.mkv", "/data/Heat.mkv");
        let get = |files: &[(&str, Option<&str>)], paths: &[&str]| -> Vec<Option<usize>> {
            let all = taken(&on_disk(files), true, paths).into_iter();
            all.map(|(at, _)| at).collect()
        };
        // Each its own, whichever comes first.
        let both = [("Heat.mkv", None), ("Heat (1995)\\Heat.mkv", None)];
        assert_eq!(get(&both, &[nested, loose]), [Some(1), Some(0)]);
        assert_eq!(get(&both, &[loose, nested]), [Some(0), Some(1)]);
        assert_eq!(get(&both[..1], &[nested, loose]), [None, Some(0)]);
        // A film's own folder is no library's, unless the year says it is the same.
        assert_eq!(get(&both[..1], &[nested]), [None]);
        assert_eq!(get(&[("Heat.mkv", year)], &[nested]), [Some(0)]);
        // Another year, two that are as near, two items for one file, another name.
        assert_eq!(get(&[("Heat.mkv", Some("1986"))], &[loose]), [None]);
        assert_eq!(
            get(&[("Heat.mkv", year)], &["/a/Heat.mkv", "/b/Heat.mkv"]),
            [None, None]
        );
        assert_eq!(get(&[("Heat.mkv", year)], &[loose, loose]), [None, None]);
        assert_eq!(
            get(&[("Heat.mkv", year)], &["/data/NoHeat.mkv", ""]),
            [None, None]
        );
        // The nearer one may be in the part that did not come.
        let short = taken(&on_disk(&both), false, &[nested, "/data/Other.mkv"]);
        assert_eq!(short, [(None, true), (None, false)]);
    }

    #[test]
    fn a_tail_is_the_last_folder_and_the_name() {
        assert_eq!(tail("/a/b/c.mkv"), Some("b/c.mkv"));
        assert_eq!(tail("b/c.mkv"), Some("b/c.mkv"));
        assert_eq!(tail("c.mkv"), None);
    }
}
