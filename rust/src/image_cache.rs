//! The images this server keeps (src/content/imageCache.ts): memory first, then the cache folder,
//! then one download, however many ask at once.
//!
//! **The folder is shared with Node**, which may answer too, fills it with posters ahead of time and
//! alone removes from it (its nightly job, least recently used first). So the names are Node's:
//! `w500/<file>` and `w1280/<file>` for TMDB, `relay/<2 hex>/<sha1 of the address>` for the rest.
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
//! An address without an image is remembered for 10 minutes. A client that leaves does not stop
//! a download: the next one to ask has it.

use crate::body::{Body, BoxError};
use crate::sniff_image::SNIFF_BYTES;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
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

/// imageCache.ts MEM_MAX_ITEM: a bigger image is never kept in memory.
const MAX_ITEM: u64 = 2 * 1024 * 1024;
/// imageCache.ts MISSING_FOR_MS.
const MISSING_FOR: Duration = Duration::from_secs(600);
const MISSING_MAX: usize = 5000;
const DAY: Duration = Duration::from_secs(24 * 3600);
/// File work at once: a disk waking from sleep holds this many blocking threads, not all of them.
const DISK_TURNS: usize = 4;
const PIECE: u64 = 64 * 1024;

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
    /// When its file's time was last set.
    stamped: Instant,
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
        let due = entry.stamped.elapsed() >= DAY;
        if due {
            entry.stamped = Instant::now();
        }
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
            stamped: Instant::now(),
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
    /// Makes the names of files being written differ.
    written: AtomicU64,
}

impl ImageCache {
    /// `limit`: the most bytes of images held at once, sent or kept.
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(ImageCache {
            state: Mutex::default(),
            room: Arc::new(Semaphore::new(limit / 1024)),
            disk: Arc::new(Semaphore::new(DISK_TURNS)),
            written: AtomicU64::new(0),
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
                if let (true, Some(file)) = (due, key.file) {
                    tokio::task::spawn_blocking(move || stamp(&file));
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
                if let Some(file) = key.file.clone().filter(|_| length > 0) {
                    self.save(file, bytes).await;
                }
            }
            // No room: written first, then sent from the file.
            Err(bytes) => {
                let found = match key.file.clone() {
                    None => Found::Unreachable,
                    Some(path) => {
                        let head = Bytes::copy_from_slice(&bytes[..bytes.len().min(SNIFF_BYTES)]);
                        if self.save(path.clone(), Bytes::from(bytes)).await {
                            Found::File(OnDisk { path, length, head })
                        } else {
                            Found::Unreachable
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
    fn hold(&self, bytes: Vec<u8>) -> Result<Bytes, Vec<u8>> {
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

    /// The image from the folder; None when it is not there.
    async fn read(self: &Arc<Self>, name: &str, file: &Path) -> Option<Found> {
        let turn = self.disk.clone().acquire_owned().await.ok()?;
        let (me, name, path) = (self.clone(), name.to_string(), file.to_path_buf());
        let read = tokio::task::spawn_blocking(move || {
            let _turn = turn;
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
        });
        read.await.ok()?
    }

    /// Writes the file whole, under its name only when it is complete.
    async fn save(&self, file: PathBuf, bytes: Bytes) -> bool {
        let Ok(turn) = self.disk.clone().acquire_owned().await else {
            return false;
        };
        let number = self.written.fetch_add(1, Ordering::Relaxed);
        let saved = tokio::task::spawn_blocking(move || {
            let _turn = turn;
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
                crate::front::log(serde_json::json!({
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
        let turn = self.disk.clone().acquire_owned().await.ok()?;
        let path = image.path.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(from))?;
            std::io::Result::Ok(file)
        });
        let file = opened.await.ok()?.ok()?;
        let body = Pieces {
            disk: self.disk.clone(),
            file: Some(file),
            next: None,
            left: length,
        };
        Some(body.boxed_unsync())
    }

    /// Whether nothing is being fetched or written.
    #[cfg(test)]
    pub(crate) fn at_rest(&self) -> bool {
        self.state().running.is_empty()
    }

    /// How many images are kept, and how many bytes images hold (kept, or being sent).
    #[cfg(test)]
    pub(crate) fn held(&self, limit: usize) -> (usize, usize) {
        let free = self.room.available_permits();
        (self.state().images.len(), limit - free * 1024)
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
            me.next = Some(Box::pin(piece));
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
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A folder of this test's own, removed at its end.
    pub(crate) struct TempFolder(pub PathBuf);

    impl TempFolder {
        pub(crate) fn new(name: &str) -> Self {
            let folder =
                std::env::temp_dir().join(format!("pc-images-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            TempFolder(folder)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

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

    #[test]
    fn the_folder_is_nodes() {
        let database = Path::new("/data/database.db");
        assert_eq!(folder("  ", database), Path::new("/data/image-cache"));
        let set = folder(" /nas/images ", database);
        assert!(set.is_absolute() && set.ends_with("nas/images"));
    }
}
