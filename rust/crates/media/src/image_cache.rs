//! The images this server keeps (src/content/imageCache.ts): memory first, then the cache folder,
//! then one download, however many ask at once.
//!
//! **The folder is shared with Node**, which may answer too, fills it with posters ahead of time and
//! alone removes from it (its nightly job, least recently used first). So the names are Node's:
//! `w500/<file>` and `w1280/<file>` for TMDB, `relay/<2 hex>/<sha1 of the address>` for the rest, and
//! `local/<2 hex>/<sha1>.jpg` for My Library's (local_images.rs has a memory of its own for them).
//! A file is written under a name of its own (`<name>.<pid>.<ms>-<n>.part`) and then renamed: neither
//! side reads half a file, and two that fetch the same image leave one whole copy. A read file's
//! time is set at most once a day, which is what the nightly job goes by. Names are made here from
//! checked parts, never from a request's path, so nothing outside the folder is reached.
//!
//! **Memory has one limit**: every image held, in the cache or by an answer still being sent, takes
//! its size from `limit`; the least recently used ones make room. With none to be had, or above 2 MB,
//! an image is sent from the file in pieces of 64 KB. Downloads under way are limited by whoever
//! reads them (image_relay.rs).
//!
//! A folder that does not answer (a disk asleep, a hung mount) counts as empty after 10 seconds, and
//! for half a minute after that nobody waits for it. It never holds more than 4 threads.
//!
//! An address without an image is remembered for 10 minutes. A client that leaves does not stop
//! a download: the next one to ask has it.

use crate::body::{Body, BoxError};
use crate::sniff_image::SNIFF_BYTES;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
use portalcast_base::disk;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::timeout;

/// imageCache.ts MEM_MAX_ITEM: a bigger image is never kept in memory.
const MAX_ITEM: u64 = 2 * 1024 * 1024;
/// imageCache.ts MISSING_FOR_MS.
const MISSING_FOR: Duration = Duration::from_secs(600);
const MISSING_MAX: usize = 5000;
const DAY: Duration = Duration::from_secs(24 * 3600);
/// File work at once: a disk waking from sleep holds this many blocking threads, not all of them.
const DISK_TURNS: usize = 4;
const PIECE: u64 = 64 * 1024;
/// How long work on the folder may take, and the wait for its place before that.
const DISK_WAIT: Duration = Duration::from_secs(10);
/// After that failed: nobody waits for a place this long.
const STALLED_FOR: Duration = Duration::from_secs(30);
/// One more piece of an answer already under way: a disk may have to start for it.
const PIECE_WAIT: Duration = Duration::from_secs(30);
/// A client that takes nothing for this long no longer holds its image in memory.
const CLIENT_WAIT: Duration = Duration::from_secs(60);

/// One image: its name in memory, and its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    name: String,
    /// None: the folder is not used for it.
    file: Option<PathBuf>,
    /// Whether an address without an image is remembered.
    remember_missing: bool,
}

impl Key {
    /// A TMDB image: `size` is one of the two kept, `file` a name that passed the file name check.
    pub fn tmdb(folder: &Path, size: &'static str, file: &str) -> Key {
        Key {
            name: format!("{size}/{file}"),
            file: Some(folder.join(size).join(file)),
            remember_missing: false,
        }
    }

    /// The image at an address, by the address's text as it is before it is parsed. `folder`: None
    /// when the cache is turned off.
    pub fn relay(folder: Option<&Path>, address: &str) -> Key {
        use sha1::{Digest, Sha1};
        let hash: String = Sha1::digest(address.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Key {
            file: folder.map(|f| f.join("relay").join(&hash[..2]).join(&hash)),
            name: format!("relay/{hash}"),
            remember_missing: true,
        }
    }
}

impl Key {
    /// A picture of My Library, named as Node names its scaled copies (artSizes.ts scaledArt).
    /// `address`: the signed address with the width.
    pub fn local(folder: &Path, address: &str) -> Key {
        let hash = crate::local_images::sha1(address);
        let name = format!("local/{}/{hash}.jpg", &hash[..2]);
        Key {
            file: Some(folder.join(&name)),
            name,
            remember_missing: true,
        }
    }
}

/// The cache folder: the setting `imageCacheFolder`, else `image-cache` beside the database.
pub fn folder(setting: &str, database: &Path) -> PathBuf {
    let configured = crate::settings::js_trim(setting);
    if configured.is_empty() {
        let data = database.parent().unwrap_or(Path::new("."));
        return data.join("image-cache");
    }
    std::path::absolute(configured).unwrap_or_else(|_| PathBuf::from(configured))
}

/// What a download gave.
pub enum Fetched {
    /// The bytes, and what they hold until they are counted here.
    Image(Vec<u8>, Vec<OwnedSemaphorePermit>),
    /// To be sent, and not kept: a better one may be had later.
    Passing(Vec<u8>),
    /// There is no such image, or it may not be fetched.
    Missing,
    /// No answer: asked again next time.
    Unreachable,
    /// Node may do better (the reason, for left_to_node.rs).
    Node(&'static str),
}

/// What is sent for an image.
#[derive(Clone, Debug)]
pub enum Found {
    Bytes(Bytes),
    /// Sent from the file.
    File(OnDisk),
    Missing,
    Unreachable,
    Node(&'static str),
}

#[derive(Clone, Debug)]
pub struct OnDisk {
    path: PathBuf,
    pub length: u64,
    /// Its first bytes, enough to tell what it is.
    pub head: Bytes,
}

/// Bytes and their part of the limit, given back when the last answer that sends them is done.
struct Held {
    bytes: Vec<u8>,
    _room: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

struct Entry {
    bytes: Bytes,
    used: u64,
    /// When its file's time was last set; None: not known to be.
    stamped: Option<Instant>,
}

#[derive(Default)]
struct State {
    images: HashMap<String, Entry>,
    /// Use number -> name: the first is the one used longest ago.
    order: BTreeMap<u64, String>,
    uses: u64,
    missing: HashMap<String, Instant>,
    running: HashMap<String, watch::Receiver<Option<Found>>>,
}

impl State {
    /// The image, now the last used; and whether its file's time is due.
    fn get(&mut self, name: &str) -> Option<(Bytes, bool)> {
        let entry = self.images.get_mut(name)?;
        self.uses += 1;
        self.order.remove(&entry.used);
        entry.used = self.uses;
        self.order.insert(self.uses, name.to_string());
        let due = entry.stamped.is_none_or(|at| at.elapsed() >= DAY);
        Some((entry.bytes.clone(), due))
    }

    fn put(&mut self, name: &str, bytes: Bytes) {
        if self.images.contains_key(name) {
            return;
        }
        self.uses += 1;
        self.order.insert(self.uses, name.to_string());
        let entry = Entry {
            bytes,
            used: self.uses,
            stamped: Some(Instant::now()),
        };
        self.images.insert(name.to_string(), entry);
    }

    fn drop_oldest(&mut self) -> Option<Bytes> {
        let (_, name) = self.order.pop_first()?;
        self.images.remove(&name).map(|e| e.bytes)
    }

    fn is_missing(&self, name: &str) -> bool {
        self.missing
            .get(name)
            .is_some_and(|at| at.elapsed() < MISSING_FOR)
    }

    fn set_missing(&mut self, name: &str) {
        if self.missing.len() >= MISSING_MAX {
            self.missing.retain(|_, at| at.elapsed() < MISSING_FOR);
        }
        if self.missing.len() >= MISSING_MAX {
            let oldest = self.missing.iter().min_by_key(|(_, at)| **at);
            if let Some(oldest) = oldest.map(|(name, _)| name.clone()) {
                self.missing.remove(&oldest);
            }
        }
        self.missing.insert(name.to_string(), Instant::now());
    }
}

pub struct ImageCache {
    state: Mutex<State>,
    /// The memory limit, in KiB.
    room: Arc<Semaphore>,
    disk: Arc<Semaphore>,
    /// When the folder last did not answer.
    stalled: Mutex<Option<Instant>>,
    disk_wait: Duration,
    client_wait: Duration,
    /// Makes the names of files being written differ.
    written: AtomicU64,
    /// Whether the folder's disk is nearly full: then images are only held in memory.
    room_on_disk: &'static disk::Room,
}

impl ImageCache {
    /// `limit`: the most bytes of images held at once, sent or kept.
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(ImageCache {
            state: Mutex::default(),
            room: Arc::new(Semaphore::new(limit / 1024)),
            disk: Arc::new(Semaphore::new(DISK_TURNS)),
            stalled: Mutex::default(),
            disk_wait: DISK_WAIT,
            client_wait: CLIENT_WAIT,
            written: AtomicU64::new(0),
            room_on_disk: &disk::PICTURES,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The image, from memory, the folder or `fetch`, which runs once however many wait.
    pub async fn get<F, Fut>(self: &Arc<Self>, key: Key, fetch: F) -> Found
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Fetched> + Send + 'static,
    {
        let mut answer = {
            let mut state = self.state();
            if let Some((bytes, due)) = state.get(&key.name) {
                // Without a free place at the disk: at the next request.
                if let (true, Some(file)) = (due, key.file)
                    && let Ok(turn) = self.disk.clone().try_acquire_owned()
                {
                    if let Some(entry) = state.images.get_mut(&key.name) {
                        entry.stamped = Some(Instant::now());
                    }
                    tokio::task::spawn_blocking(move || {
                        let _turn = turn;
                        stamp(&file);
                    });
                }
                return Found::Bytes(bytes);
            }
            if key.remember_missing && state.is_missing(&key.name) {
                return Found::Missing;
            }
            match state.running.get(&key.name) {
                Some(answer) => answer.clone(),
                None => {
                    let (tell, answer) = watch::channel(None);
                    state.running.insert(key.name.clone(), answer.clone());
                    // On its own: it goes on when the one who asked first leaves.
                    tokio::spawn(self.clone().make(key, fetch, tell));
                    answer
                }
            }
        };
        match answer.wait_for(Option::is_some).await {
            Ok(found) => found.clone().unwrap_or(Found::Unreachable),
            Err(_) => Found::Unreachable,
        }
    }

    /// Whether the image is here, so that `get` does not fetch it. It does not count as used by this.
    pub async fn has(&self, key: &Key) -> bool {
        if self.state().images.contains_key(&key.name) {
            return true;
        }
        let Some(file) = key.file.clone() else {
            return false;
        };
        let look = || std::fs::metadata(file).is_ok_and(|a| a.is_file() && a.len() > 0);
        self.on_disk(look).await.unwrap_or(false)
    }

    async fn make<F, Fut>(self: Arc<Self>, key: Key, fetch: F, tell: watch::Sender<Option<Found>>)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Fetched> + Send + 'static,
    {
        // Until this is dropped, whoever asks waits for this one (or has its answer).
        let _running = Running {
            cache: &self,
            name: &key.name,
        };
        let tell = |found| {
            let _ = tell.send(Some(found));
        };
        if let Some(file) = &key.file
            && let Some(found) = self.read(&key.name, file).await
        {
            return tell(found);
        }
        let (bytes, holds) = match fetch().await {
            Fetched::Image(bytes, holds) => (bytes, holds),
            Fetched::Missing => {
                if key.remember_missing {
                    self.state().set_missing(&key.name);
                }
                return tell(Found::Missing);
            }
            Fetched::Passing(bytes) => {
                let held = self.hold(bytes);
                return tell(held.map_or(Found::Unreachable, Found::Bytes));
            }
            Fetched::Unreachable => return tell(Found::Unreachable),
            Fetched::Node(why) => return tell(Found::Node(why)),
        };
        let length = bytes.len() as u64;
        match self.hold(bytes) {
            Ok(bytes) => {
                drop(holds);
                {
                    let mut state = self.state();
                    state.missing.remove(&key.name);
                    if length <= MAX_ITEM {
                        state.put(&key.name, bytes.clone());
                    }
                }
                tell(Found::Bytes(bytes.clone()));
                // An empty file is not kept: it would stand for the image for good.
                let is_kept = length > 0 && !self.room_on_disk.is_low();
                if let Some(file) = key.file.clone().filter(|_| is_kept) {
                    self.save(file, bytes).await;
                }
            }
            // No room: written first, then sent from the file.
            Err(bytes) => {
                let found = match key.file.clone() {
                    None => Found::Node("memory"),
                    Some(path) => {
                        let head = Bytes::copy_from_slice(&bytes[..bytes.len().min(SNIFF_BYTES)]);
                        if self.save(path.clone(), Bytes::from(bytes)).await {
                            Found::File(OnDisk { path, length, head })
                        } else {
                            Found::Node("memory")
                        }
                    }
                };
                drop(holds);
                tell(found);
            }
        }
    }

    /// Counts the bytes against the limit, dropping the least recently used until they fit.
    /// Given back when even that makes no room (answers still being sent hold it).
    pub fn hold(&self, bytes: Vec<u8>) -> Result<Bytes, Vec<u8>> {
        match self.make_room(bytes.len() as u64) {
            Some(room) => Ok(Bytes::from_owner(Held { bytes, _room: room })),
            None => Err(bytes),
        }
    }

    fn make_room(&self, length: u64) -> Option<OwnedSemaphorePermit> {
        let wanted = u32::try_from(length.div_ceil(1024).max(1)).ok()?;
        loop {
            if let Ok(room) = self.room.clone().try_acquire_many_owned(wanted) {
                return Some(room);
            }
            // Its own statement: the state is not locked while the bytes go.
            let oldest = self.state().drop_oldest();
            oldest?;
        }
    }

    /// A place for work on the folder, waited for a while; None: the disk does not answer. Then
    /// nobody waits for a place until it has had time to come back.
    async fn disk_turn(&self) -> Option<OwnedSemaphorePermit> {
        let stalled = *self.stalled.lock().unwrap_or_else(PoisonError::into_inner);
        if stalled.is_some_and(|at| at.elapsed() < STALLED_FOR) {
            return self.disk.clone().try_acquire_owned().ok();
        }
        match timeout(self.disk_wait, self.disk.clone().acquire_owned()).await {
            Ok(turn) => turn.ok(),
            Err(_) => {
                self.set_stalled();
                None
            }
        }
    }

    fn set_stalled(&self) {
        *self.stalled.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    /// Runs `work` on a blocking thread. None: no answer from the disk in time. The thread then
    /// goes on alone and keeps its place, so a hung mount never holds more than DISK_TURNS.
    async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let turn = self.disk_turn().await?;
        let ran = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            work()
        });
        match timeout(self.disk_wait, ran).await {
            Ok(done) => done.ok(),
            Err(_) => {
                self.set_stalled();
                None
            }
        }
    }

    /// The image from the folder; None when it is not there, or the disk does not answer.
    async fn read(self: &Arc<Self>, name: &str, file: &Path) -> Option<Found> {
        let (me, name, path) = (self.clone(), name.to_string(), file.to_path_buf());
        self.on_disk(move || {
            let mut file = File::open(&path).ok()?;
            let about = file.metadata().ok()?;
            let length = about.len();
            if !about.is_file() || length == 0 {
                return None;
            }
            if about.modified().is_ok_and(is_due) {
                stamp(&path);
            }
            let room = (length <= MAX_ITEM).then(|| me.make_room(length)).flatten();
            let Some(room) = room else {
                let mut head = Vec::new();
                (&mut file)
                    .take(SNIFF_BYTES as u64)
                    .read_to_end(&mut head)
                    .ok()?;
                return Some(Found::File(OnDisk {
                    path,
                    length,
                    head: head.into(),
                }));
            };
            let mut bytes = Vec::with_capacity(usize::try_from(length).ok()?);
            file.take(length).read_to_end(&mut bytes).ok()?;
            let bytes = Bytes::from_owner(Held { bytes, _room: room });
            me.state().put(&name, bytes.clone());
            Some(Found::Bytes(bytes))
        })
        .await?
    }

    /// Writes the file whole, under its name only when it is complete.
    async fn save(&self, file: PathBuf, bytes: Bytes) -> bool {
        let number = self.written.fetch_add(1, Ordering::Relaxed);
        let room = self.room_on_disk;
        let saved = self.on_disk(move || {
            let mut part = file.clone().into_os_string();
            part.push(format!(
                ".{}.{}-{number}.part",
                std::process::id(),
                crate::time::now_ms()
            ));
            let part = PathBuf::from(part);
            let write = || {
                if let Some(folder) = file.parent() {
                    std::fs::create_dir_all(folder)?;
                }
                std::fs::write(&part, &bytes)?;
                std::fs::rename(&part, &file)
            };
            let written: std::io::Result<()> = write();
            if let Err(error) = &written {
                let _ = std::fs::remove_file(&part);
                room.not_written(error);
                crate::log(serde_json::json!({
                    "event": "image_not_saved",
                    "error": error.kind().to_string(),
                }));
            }
            written.is_ok()
        });
        saved.await.unwrap_or(false)
    }

    /// `length` bytes of the file from `from` on, read as they are sent. None: it is gone.
    pub async fn send_file(&self, image: &OnDisk, from: u64, length: u64) -> Option<Body> {
        let path = image.path.clone();
        let opened = self.on_disk(move || {
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(from))?;
            std::io::Result::Ok(file)
        });
        let file = opened.await?.ok()?;
        let body = Pieces {
            disk: self.disk.clone(),
            file: Some(file),
            next: None,
            left: length,
        };
        Some(body.boxed_unsync())
    }

    /// Bytes as an answer's body. They go out as copies of 64 KB, so what the connection still
    /// has to send never holds the image itself; a client that takes nothing for a minute loses
    /// the rest, and its place in memory is free again.
    pub fn send_bytes(&self, bytes: Bytes) -> Body {
        let length = bytes.len() as u64;
        if length <= PIECE {
            return http_body_util::Full::new(Bytes::copy_from_slice(&bytes))
                .map_err(|never| match never {})
                .boxed_unsync();
        }
        let rest = Arc::new(Mutex::new(Rest {
            bytes: Some(bytes),
            taken: Instant::now(),
        }));
        let (watched, idle) = (Arc::downgrade(&rest), self.client_wait);
        let watch = tokio::spawn(async move {
            let mut wait = idle;
            loop {
                tokio::time::sleep(wait).await;
                let Some(rest) = watched.upgrade() else {
                    return;
                };
                let mut rest = rest.lock().unwrap_or_else(PoisonError::into_inner);
                match idle.checked_sub(rest.taken.elapsed()) {
                    Some(more) if !more.is_zero() => wait = more,
                    _ => {
                        rest.bytes = None;
                        return;
                    }
                }
            }
        });
        let body = Slices {
            rest,
            left: length,
            watch: watch.abort_handle(),
        };
        body.boxed_unsync()
    }

    /// Whether nothing is being fetched or written.
    #[cfg(any(test, feature = "testing"))]
    pub fn at_rest(&self) -> bool {
        self.state().running.is_empty()
    }

    /// How many images are kept, and how many bytes images hold (kept, or being sent).
    #[cfg(any(test, feature = "testing"))]
    pub fn held(&self, limit: usize) -> (usize, usize) {
        let free = self.room.available_permits();
        (self.state().images.len(), limit - free * 1024)
    }
}

/// What of an answer is still to be sent.
struct Rest {
    /// None: all taken, or given up.
    bytes: Option<Bytes>,
    /// When the client last took a piece.
    taken: Instant,
}

/// An image sent from memory (send_bytes).
struct Slices {
    rest: Arc<Mutex<Rest>>,
    left: u64,
    watch: tokio::task::AbortHandle,
}

impl Drop for Slices {
    fn drop(&mut self) {
        self.watch.abort();
    }
}

impl hyper::body::Body for Slices {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        if me.left == 0 {
            return Poll::Ready(None);
        }
        let mut rest = me.rest.lock().unwrap_or_else(PoisonError::into_inner);
        rest.taken = Instant::now();
        let Some(bytes) = &mut rest.bytes else {
            me.left = 0;
            return Poll::Ready(Some(Err("the client took nothing for too long".into())));
        };
        let piece = bytes.split_to(bytes.len().min(PIECE as usize));
        if bytes.is_empty() {
            rest.bytes = None;
        }
        me.left -= piece.len() as u64;
        Poll::Ready(Some(Ok(Frame::data(Bytes::copy_from_slice(&piece)))))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// Takes a download off the list when it ends, also by a panic.
struct Running<'a> {
    cache: &'a ImageCache,
    name: &'a str,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.cache.state().running.remove(self.name);
    }
}

fn is_due(modified: SystemTime) -> bool {
    modified.elapsed().is_ok_and(|age| age >= DAY)
}

/// Marks a file used, for the nightly job. Not allowed or gone: no matter.
fn stamp(file: &Path) {
    let now = SystemTime::now();
    let times = std::fs::FileTimes::new()
        .set_accessed(now)
        .set_modified(now);
    let _ = File::options()
        .write(true)
        .open(file)
        .and_then(|f| f.set_times(times));
}

type Piece = std::io::Result<(File, Bytes)>;

/// A file sent in pieces, one in memory at a time.
struct Pieces {
    disk: Arc<Semaphore>,
    /// None while a piece is read.
    file: Option<File>,
    next: Option<Pin<Box<dyn Future<Output = Piece> + Send>>>,
    left: u64,
}

async fn read_piece(disk: Arc<Semaphore>, mut file: File, length: u64) -> Piece {
    let turn = disk.acquire_owned().await.map_err(std::io::Error::other)?;
    let read = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
        (&mut file).take(length).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != length {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok((file, Bytes::from(bytes)))
    });
    read.await.map_err(std::io::Error::other)?
}

impl hyper::body::Body for Pieces {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let me = self.get_mut();
        if me.next.is_none() {
            let Some(file) = me.file.take().filter(|_| me.left > 0) else {
                return Poll::Ready(None);
            };
            let piece = read_piece(me.disk.clone(), file, me.left.min(PIECE));
            me.next = Some(Box::pin(async move {
                // The answer has begun: all that is left is to break it off.
                let late = std::io::Error::from(std::io::ErrorKind::TimedOut);
                timeout(PIECE_WAIT, piece).await.unwrap_or(Err(late))
            }));
        }
        let Some(next) = &mut me.next else {
            return Poll::Ready(None);
        };
        let Poll::Ready(read) = next.as_mut().poll(cx) else {
            return Poll::Pending;
        };
        me.next = None;
        Poll::Ready(Some(match read {
            Ok((file, bytes)) => {
                me.left -= bytes.len() as u64;
                me.file = Some(file);
                Ok(Frame::data(bytes))
            }
            Err(error) => Err(error.into()),
        }))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use portalcast_base::testing::TempFolder;
    use std::sync::atomic::AtomicUsize;

    fn image(length: usize) -> Fetched {
        Fetched::Image(vec![7; length], Vec::new())
    }

    fn length_of(found: &Found) -> u64 {
        match found {
            Found::Bytes(b) => b.len() as u64,
            Found::File(f) => f.length,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn one_download_however_many_ask() {
        let folder = TempFolder::new("single");
        let cache = ImageCache::new(1 << 20);
        let fetches = Arc::new(AtomicUsize::new(0));
        let mut asks = tokio::task::JoinSet::new();
        for _ in 0..200 {
            let key = Key::relay(Some(&folder.0), "http://cdn.invalid/a.png");
            let (cache, fetches) = (cache.clone(), fetches.clone());
            asks.spawn(async move {
                let fetch = move || async move {
                    fetches.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    image(5000)
                };
                length_of(&cache.get(key, fetch).await)
            });
        }
        while let Some(length) = asks.join_next().await {
            assert_eq!(length.unwrap(), 5000);
        }
        assert_eq!(fetches.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_download_goes_on_without_its_first_caller() {
        let folder = TempFolder::new("leaver");
        let cache = ImageCache::new(1 << 20);
        let key = Key::tmdb(&folder.0, "w500", "abcd.jpg");
        let first = cache.get(key.clone(), || async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            image(900)
        });
        let left = tokio::time::timeout(Duration::from_millis(5), first).await;
        assert!(left.is_err());
        let second = cache.get(key, || async { Fetched::Missing }).await;
        assert_eq!(length_of(&second), 900);
    }

    /// Many different images at once, their answers all unread: the limit holds, and every one is
    /// still answered.
    #[tokio::test]
    async fn memory_stays_under_its_limit() {
        const LIMIT: usize = 1 << 20;
        let folder = TempFolder::new("limit");
        let cache = ImageCache::new(LIMIT);
        let mut answers = Vec::new();
        for round in 0..2 {
            for i in 0..40 {
                let key = Key::tmdb(&folder.0, "w500", &format!("img{i}.jpg"));
                let found = cache.get(key, || async { image(100_000) }).await;
                assert_eq!(length_of(&found), 100_000, "round {round}, image {i}");
                let (_, bytes) = cache.held(LIMIT);
                assert!(bytes <= LIMIT, "{bytes} bytes");
                answers.push(found);
            }
        }
        let from_file = answers.iter().find_map(|a| match a {
            Found::File(f) => Some(f.clone()),
            _ => None,
        });
        let file = from_file.expect("some are sent from the file");
        let body = cache.send_file(&file, 10, 80_000).await.unwrap();
        let bytes = body.collect().await.unwrap().to_bytes();
        assert_eq!(bytes, vec![7; 80_000]);
        // The answers are sent: the memory is there again.
        drop(answers);
        let key = Key::tmdb(&folder.0, "w500", "last.jpg");
        let last = cache.get(key, || async { image(1000) }).await;
        assert!(matches!(last, Found::Bytes(_)));
    }

    #[tokio::test]
    async fn missing_is_remembered_and_unreachable_is_not() {
        let cache = ImageCache::new(1 << 20);
        let key = Key::relay(None, "http://cdn.invalid/none.png");
        let first = cache.get(key.clone(), || async { Fetched::Unreachable });
        assert!(matches!(first.await, Found::Unreachable));
        let second = cache.get(key.clone(), || async { Fetched::Missing });
        assert!(matches!(second.await, Found::Missing));
        let third = cache.get(key, || async { image(10) });
        assert!(matches!(third.await, Found::Missing));
    }

    /// A download that panics does not leave its image waited for forever.
    #[tokio::test]
    async fn a_panic_ends_the_wait() {
        let cache = ImageCache::new(1 << 20);
        let key = Key::relay(None, "http://cdn.invalid/p.png");
        async fn broken() -> Fetched {
            panic!("in a test")
        }
        let broken = cache.get(key.clone(), broken);
        assert!(matches!(broken.await, Found::Unreachable));
        let next = cache.get(key, || async { image(10) }).await;
        assert_eq!(length_of(&next), 10);
    }

    /// A cache whose waits are short.
    fn impatient(limit: usize) -> Arc<ImageCache> {
        let mut cache = ImageCache::new(limit);
        let inner = Arc::get_mut(&mut cache).unwrap();
        inner.disk_wait = Duration::from_millis(50);
        inner.client_wait = Duration::from_millis(200);
        cache
    }

    /// Every place at the disk taken, as by a mount that hangs.
    async fn hang(cache: &ImageCache) -> OwnedSemaphorePermit {
        let all = u32::try_from(DISK_TURNS).unwrap();
        cache.disk.clone().acquire_many_owned(all).await.unwrap()
    }

    /// A file's time is not set while the disk hangs, and no thread waits to do it; it is set by
    /// the next request after that.
    #[tokio::test]
    async fn a_kept_image_does_not_wait_for_the_disk() {
        let folder = TempFolder::new("due");
        let cache = impatient(1 << 20);
        let key = Key::tmdb(&folder.0, "w500", "abcd.jpg");
        cache.get(key.clone(), || async { image(100) }).await;
        while !cache.at_rest() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cache.state().images.get_mut(&key.name).unwrap().stamped = None;
        let hung = hang(&cache).await;
        let found = cache.get(key.clone(), || async { Fetched::Missing }).await;
        assert_eq!(length_of(&found), 100);
        assert!(cache.state().images[&key.name].stamped.is_none());
        drop(hung);
        cache.get(key.clone(), || async { Fetched::Missing }).await;
        assert!(cache.state().images[&key.name].stamped.is_some());
    }

    /// A folder that hangs counts as empty, and only the first one waits to find out.
    #[tokio::test]
    async fn a_hung_folder_is_an_empty_one() {
        let folder = TempFolder::new("hung");
        let cache = impatient(1 << 20);
        let _hung = hang(&cache).await;
        let started = Instant::now();
        for i in 0..100 {
            let key = Key::tmdb(&folder.0, "w500", &format!("img{i}.jpg"));
            let found = cache.get(key, || async { image(100) }).await;
            assert_eq!(length_of(&found), 100);
        }
        // Waiting each time would take 100 times as long.
        assert!(started.elapsed() < 50 * cache.disk_wait);
    }

    /// It is still shown, and kept again once there is room.
    #[tokio::test]
    async fn a_full_disk_gets_no_images() {
        static ROOM: disk::Room = disk::Room::new();
        let folder = TempFolder::new("full");
        let mut cache = ImageCache::new(1 << 20);
        Arc::get_mut(&mut cache).unwrap().room_on_disk = &ROOM;
        ROOM.not_written(&std::io::ErrorKind::StorageFull.into());
        for (name, is_kept) in [("abcd.jpg", false), ("efgh.jpg", true)] {
            let key = Key::tmdb(&folder.0, "w500", name);
            let found = cache.get(key, || async { image(100) }).await;
            assert_eq!(length_of(&found), 100);
            while !cache.at_rest() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(folder.0.join("w500").join(name).exists(), is_kept, "{name}");
            ROOM.looked(None);
        }
    }

    #[tokio::test]
    async fn an_image_with_no_room_and_no_file_is_nodes() {
        const LENGTH: usize = 150 * 1024;
        let cache = impatient(200 * 1024);
        let get = |name: &str| {
            let key = Key::relay(None, name);
            cache.get(key, || async { image(LENGTH) })
        };
        let first = get("http://cdn.invalid/1.png").await;
        assert_eq!(length_of(&first), LENGTH as u64);
        let second = get("http://cdn.invalid/2.png").await;
        assert!(matches!(second, Found::Node("memory")));
        drop(first);
        let third = get("http://cdn.invalid/2.png").await;
        assert_eq!(length_of(&third), LENGTH as u64);
        // A folder that cannot be written is the same: here a file has its name.
        let folder = TempFolder::new("unwritable");
        std::fs::write(folder.0.join("w500"), "a file").unwrap();
        let key = Key::tmdb(&folder.0, "w500", "abcd.jpg");
        let fourth = cache.get(key, || async { image(LENGTH) }).await;
        assert!(matches!(fourth, Found::Node("memory")));
    }

    #[tokio::test]
    async fn a_client_that_takes_nothing_holds_nothing() {
        const LIMIT: usize = 1 << 20;
        let cache = impatient(LIMIT);
        let bytes = cache.hold(vec![7; 300_000]).unwrap();
        let mut quick = cache.send_bytes(bytes.clone());
        let mut slow = cache.send_bytes(bytes);
        assert!(slow.frame().await.unwrap().is_ok());
        let mut taken = 0;
        while let Some(piece) = quick.frame().await {
            taken += piece.unwrap().into_data().unwrap().len();
            // Longer than the wait in all, but never at once.
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        assert_eq!(taken, 300_000);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(cache.held(LIMIT).1, 0);
        assert!(slow.frame().await.unwrap().is_err());
        assert!(slow.frame().await.is_none());
    }

    #[test]
    fn the_folder_is_nodes() {
        let database = Path::new("/data/database.db");
        assert_eq!(folder("  ", database), Path::new("/data/image-cache"));
        let set = folder(" /nas/images ", database);
        assert!(set.is_absolute() && set.ends_with("nas/images"));
    }
}
