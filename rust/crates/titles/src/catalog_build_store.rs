//! What the catalog build (catalog_build.rs) writes to: the snapshot file's sections, each put
//! straight at its place, and its pool of texts, which lives in the file and not in memory. In
//! memory a text is 8 bytes and a table slot; when one comes that may be there already, the file is
//! read and compared.

use sha1::{Digest, Sha1};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs::File;
use std::rc::Rc;

pub const MAGIC: &[u8; 8] = b"PCCAT01\n";
/// format.ts FORMAT.
const FORMAT: u32 = 2;
/// A section writer holds this much before it writes.
const HELD: usize = 64 << 10;
/// Pooled text written at a time.
const TAIL: usize = 512 << 10;
/// Pooled text is read back in blocks of this size, and this many are kept (4 MB: on the live
/// catalog 9 in 10 comparisons need no read).
const BLOCK: usize = 4 << 10;
const BLOCKS: usize = 1024;

pub fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

fn said<E: ToString>(e: E) -> String {
    e.to_string()
}

fn read_at(file: &File, buf: &mut [u8], at: u64) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, at).map_err(said)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let from = at + done as u64;
            let n = std::os::windows::fs::FileExt::seek_read(file, &mut buf[done..], from)
                .map_err(said)?;
            if n == 0 {
                return Err("the new snapshot file is shorter than written".into());
            }
            done += n;
        }
        Ok(())
    }
}

fn write_at(file: &File, buf: &[u8], at: u64) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_all_at(file, buf, at).map_err(said)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let to = at + done as u64;
            let n =
                std::os::windows::fs::FileExt::seek_write(file, &buf[done..], to).map_err(said)?;
            if n == 0 {
                return Err("nothing more can be written".into());
            }
            done += n;
        }
        Ok(())
    }
}

/// A section's element type: its typed array in Node.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    U8,
    U16,
    I16,
    I32,
    U32,
    F64,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::U8 => "Uint8Array",
            Kind::U16 => "Uint16Array",
            Kind::I16 => "Int16Array",
            Kind::I32 => "Int32Array",
            Kind::U32 => "Uint32Array",
            Kind::F64 => "Float64Array",
        }
    }

    fn width(self) -> u64 {
        match self {
            Kind::U8 => 1,
            Kind::U16 | Kind::I16 => 2,
            Kind::I32 | Kind::U32 => 4,
            Kind::F64 => 8,
        }
    }
}

struct Section {
    kind: Kind,
    /// Elements.
    len: u64,
    /// Place in the file; 0 until `place`.
    at: u64,
}

/// The file being written: its sections by name (the order they lie in).
pub struct Sheet {
    file: Rc<File>,
    sections: BTreeMap<String, Section>,
    /// Bytes kept for the header; the real size is known at the end (`finish`).
    reserve: u64,
    /// Where the sections placed so far end.
    end: u64,
}

impl Sheet {
    pub fn new(file: File, reserve: u64) -> Sheet {
        Sheet {
            file: Rc::new(file),
            sections: BTreeMap::new(),
            reserve,
            end: reserve,
        }
    }

    pub fn add(&mut self, name: &str, kind: Kind, len: usize) -> Result<(), String> {
        let section = Section {
            kind,
            len: len as u64,
            at: 0,
        };
        match self.sections.insert(name.to_string(), section) {
            None => Ok(()),
            Some(_) => Err(format!("section {name} twice")),
        }
    }

    /// Gives the sections added since the last call their places, in name order after all before.
    pub fn place(&mut self) -> Result<(), String> {
        let mut placing = false;
        for (name, s) in &mut self.sections {
            if s.at != 0 {
                if placing {
                    return Err(format!("section {name} was placed too early"));
                }
                continue;
            }
            placing = true;
            s.at = align8(self.end);
            self.end = s.at + s.len * s.kind.width();
        }
        Ok(())
    }

    pub fn writer(&self, name: &str, kind: Kind) -> Result<Writer, String> {
        let s = self
            .sections
            .get(name)
            .filter(|s| s.at != 0 && s.kind == kind)
            .ok_or_else(|| format!("section {name} is not laid out"))?;
        Ok(Writer {
            file: self.file.clone(),
            name: name.to_string(),
            at: s.at,
            end: s.at + s.len * kind.width(),
            held: Vec::new(),
        })
    }

    pub fn put_u8(&self, name: &str, all: impl Iterator<Item = u8>) -> Result<(), String> {
        let mut w = self.writer(name, Kind::U8)?;
        for v in all {
            w.put(&[v])?;
        }
        w.finish()
    }

    pub fn put_i32(&self, name: &str, all: impl Iterator<Item = i32>) -> Result<(), String> {
        let mut w = self.writer(name, Kind::I32)?;
        for v in all {
            w.put(&v.to_le_bytes())?;
        }
        w.finish()
    }

    /// Positions and indexes held as u32 here and as Int32Array in the snapshot.
    pub fn put_at(&self, name: &str, all: impl Iterator<Item = u32>) -> Result<(), String> {
        self.put_i32(name, all.map(|v| v as i32))
    }

    pub fn put_u32(&self, name: &str, all: impl Iterator<Item = u32>) -> Result<(), String> {
        let mut w = self.writer(name, Kind::U32)?;
        for v in all {
            w.put(&v.to_le_bytes())?;
        }
        w.finish()
    }

    /// A pool that starts after the sections placed so far.
    pub fn pool(&self, chunk_bits: u32) -> Pool {
        Pool::new(self.file.clone(), align8(self.end), chunk_bits)
    }

    /// A closed pool's chunks and starts as sections; `place` puts them where the pool wrote.
    pub fn add_pool(&mut self, pool: &Pool) -> Result<(), String> {
        for (i, len) in pool.chunk_len.iter().enumerate() {
            self.add(&format!("pool.chunk.{i:03}"), Kind::U8, *len as usize)?;
        }
        self.add("pool.start", Kind::U32, pool.count() + 1)
    }

    /// Writes the header, moving the sections first when it needs another size than was kept for
    /// it. `head` is what the header says between its format and its checksum (`"key":value,`),
    /// `counts` its counts; returns the checksum.
    pub fn finish(mut self, head: &str, counts: &str) -> Result<String, String> {
        let header = |checksum: &str, listed: &str| {
            format!(
                "{{\"format\":{FORMAT},{head}\"checksum\":\"{checksum}\",\"counts\":{counts},\"sections\":[{listed}]}}"
            )
        };
        // format.ts: the header's size before its sections are listed, and room for them.
        let empty = header(&"0".repeat(40), "").len();
        let room = MAGIC.len() + 4 + empty + self.sections.len() * 96 + 64;
        self.move_to(align8(room as u64))?;
        self.file.set_len(self.end).map_err(said)?;

        let mut hash = Sha1::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut listed = String::new();
        for (name, s) in &self.sections {
            let bytes = s.len * s.kind.width();
            let mut done = 0;
            while done < bytes {
                let n = (buf.len() as u64).min(bytes - done) as usize;
                read_at(&self.file, &mut buf[..n], s.at + done)?;
                hash.update(&buf[..n]);
                done += n as u64;
            }
            if !listed.is_empty() {
                listed.push(',');
            }
            listed.push_str(&format!(
                "{{\"name\":\"{name}\",\"type\":\"{}\",\"offset\":{},\"length\":{}}}",
                s.kind.name(),
                s.at,
                s.len
            ));
        }
        let checksum: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let json = header(&checksum, &listed);
        let mut first = Vec::with_capacity(self.reserve as usize);
        first.extend_from_slice(MAGIC);
        first.extend_from_slice(&(json.len() as u32).to_le_bytes());
        first.extend_from_slice(json.as_bytes());
        if first.len() as u64 > self.reserve {
            return Err("snapshot header larger than reserved".into());
        }
        first.resize(self.reserve as usize, 0);
        write_at(&self.file, &first, 0)?;
        // On the disk before it gets its name: after a power loss the newest file must be a whole one.
        self.file.sync_all().map_err(said)?;
        Ok(checksum)
    }

    /// Moves every section so that the header can have `reserve` bytes.
    fn move_to(&mut self, reserve: u64) -> Result<(), String> {
        let (old, new) = (self.reserve, reserve);
        if old == new {
            return Ok(());
        }
        let total = self.end - old;
        // The file may end before the last sections do, when those are empty.
        self.file.set_len(self.end).map_err(said)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut done = 0;
        while done < total {
            let n = (buf.len() as u64).min(total - done);
            // Towards the file's end the last piece goes first, so nothing unread is written over.
            let from = if new > old { total - done - n } else { done };
            let piece = &mut buf[..n as usize];
            read_at(&self.file, piece, old + from)?;
            write_at(&self.file, piece, new + from)?;
            done += n;
        }
        for s in self.sections.values_mut() {
            s.at = s.at - old + new;
        }
        self.end = self.end - old + new;
        self.reserve = new;
        Ok(())
    }
}

/// Writes one section from its start to its end.
pub struct Writer {
    file: Rc<File>,
    name: String,
    at: u64,
    end: u64,
    held: Vec<u8>,
}

impl Writer {
    pub fn put(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.held.len() + bytes.len() > HELD {
            self.flush()?;
        }
        self.held.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        let to = self.at + self.held.len() as u64;
        if to > self.end {
            return Err(format!("section {} is longer than laid out", self.name));
        }
        write_at(&self.file, &self.held, self.at)?;
        self.at = to;
        self.held.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        self.flush()?;
        if self.at != self.end {
            return Err(format!("section {} is shorter than laid out", self.name));
        }
        Ok(())
    }
}

const PAGE_BITS: usize = 14;
const PAGE: usize = 1 << PAGE_BITS;

/// A list that grows by whole pages, so it is never copied (and held twice) to grow.
pub struct Paged<T> {
    pages: Vec<Vec<T>>,
    len: usize,
}

impl<T: Copy> Default for Paged<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> Paged<T> {
    pub fn new() -> Paged<T> {
        Paged {
            pages: Vec::new(),
            len: 0,
        }
    }

    pub fn push(&mut self, v: T) {
        if self.len.is_multiple_of(PAGE) {
            self.pages.push(Vec::with_capacity(PAGE));
        }
        if let Some(page) = self.pages.last_mut() {
            page.push(v);
        }
        self.len += 1;
    }

    pub fn count(&self) -> usize {
        self.len
    }

    pub fn get(&self, i: usize) -> T {
        self.pages[i >> PAGE_BITS][i % PAGE]
    }

    pub fn iter(&self) -> impl Iterator<Item = T> {
        self.pages.iter().flatten().copied()
    }
}

/// Texts one after another in memory: the few that are sorted or looked up by value.
#[derive(Default)]
pub struct Texts {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

impl Texts {
    pub fn push(&mut self, t: &[u8]) {
        self.bytes.extend_from_slice(t);
        self.ends.push(self.bytes.len() as u32);
    }

    pub fn count(&self) -> usize {
        self.ends.len()
    }

    pub fn get(&self, i: usize) -> &[u8] {
        let from = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.bytes[from as usize..self.ends[i] as usize]
    }
}

/// A hash for the tables here (it is not stored).
fn hash_of(bytes: &[u8]) -> u32 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    let mix = |h: u64, w: u64| {
        let m = (h ^ w).wrapping_mul(K);
        m ^ (m >> 32)
    };
    let (words, rest) = bytes.as_chunks::<8>();
    let mut h = mix(K, bytes.len() as u64);
    for w in words {
        h = mix(h, u64::from_le_bytes(*w));
    }
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    h = mix(h, u64::from_le_bytes(last));
    (mix(h, 0) >> 16) as u32
}

/// An open-addressing table of numbers from 1 (0: empty), found by hash. The owner keeps the hashes,
/// in the order of the numbers; the old table is let go before a larger one is filled.
struct Table {
    slots: Vec<u32>,
}

impl Table {
    fn new() -> Table {
        Table {
            slots: vec![0; 1 << 10],
        }
    }

    fn mask(&self) -> usize {
        self.slots.len() - 1
    }

    /// Whether `n` entries fill it (seven eighths).
    fn full(&self, n: usize) -> bool {
        n > self.slots.len() / 8 * 7
    }

    /// Twice the size, filled again.
    fn grow(&mut self, hashes: impl Iterator<Item = u32>) {
        let size = self.slots.len() * 2;
        self.slots = Vec::new();
        self.slots = vec![0; size];
        for (i, h) in hashes.enumerate() {
            let mut k = h as usize & self.mask();
            while self.slots[k] != 0 {
                k = (k + 1) & self.mask();
            }
            self.slots[k] = i as u32 + 1;
        }
    }
}

/// Distinct texts in memory, numbered from 0 in the order first seen: words, kinds, keys.
pub struct Dict {
    texts: Texts,
    hashes: Vec<u32>,
    table: Table,
}

impl Default for Dict {
    fn default() -> Self {
        Self::new()
    }
}

impl Dict {
    pub fn new() -> Dict {
        Dict {
            texts: Texts::default(),
            hashes: Vec::new(),
            table: Table::new(),
        }
    }

    /// The number of a text, new or known.
    pub fn number(&mut self, t: &[u8]) -> usize {
        let h = hash_of(t);
        let mut k = h as usize & self.table.mask();
        loop {
            let v = self.table.slots[k] as usize;
            if v == 0 {
                break;
            }
            if self.hashes[v - 1] == h && self.texts.get(v - 1) == t {
                return v - 1;
            }
            k = (k + 1) & self.table.mask();
        }
        self.texts.push(t);
        self.hashes.push(h);
        let n = self.texts.count();
        self.table.slots[k] = n as u32;
        if self.table.full(n) {
            self.table.grow(self.hashes.iter().copied());
        }
        n - 1
    }

    pub fn count(&self) -> usize {
        self.texts.count()
    }

    pub fn get(&self, i: usize) -> &[u8] {
        self.texts.get(i)
    }
}

/// The snapshot's texts (builder.ts chunkStore and intern): each distinct text once, numbered from 1
/// in the order first seen, back to back in chunks of 2^bits bytes that no text crosses.
pub struct Pool {
    file: Rc<File>,
    bits: u32,
    /// Where each chunk lies in the file.
    chunk_at: Vec<u64>,
    /// How much of each finished chunk is used.
    chunk_len: Vec<u64>,
    /// Bytes used of the last chunk.
    used: u64,
    /// Per text: its hash and its global start.
    hashes: Paged<u32>,
    starts: Paged<u32>,
    table: Table,
    /// Text not written yet, and its place.
    tail: Vec<u8>,
    tail_at: u64,
    /// Blocks read back: per slot the block's number and how much of it was there to read.
    block_no: Vec<u64>,
    block_len: Vec<usize>,
    blocks: Vec<u8>,
}

impl Pool {
    fn new(file: Rc<File>, at: u64, bits: u32) -> Pool {
        Pool {
            file,
            bits,
            chunk_at: vec![at],
            chunk_len: Vec::new(),
            used: 0,
            hashes: Paged::new(),
            starts: Paged::new(),
            table: Table::new(),
            tail: Vec::new(),
            tail_at: at,
            block_no: vec![u64::MAX; BLOCKS],
            block_len: vec![0; BLOCKS],
            blocks: vec![0; BLOCKS * BLOCK],
        }
    }

    /// Ids given out, 0 (NULL) included.
    pub fn count(&self) -> usize {
        self.starts.count() + 1
    }

    /// Global position after the last text.
    fn end(&self) -> u64 {
        ((self.chunk_at.len() as u64 - 1) << self.bits) + self.used
    }

    /// The id of a text, new or known.
    pub fn intern(&mut self, t: &[u8]) -> Result<u32, String> {
        let h = hash_of(t);
        let mut k = h as usize & self.table.mask();
        loop {
            let id = self.table.slots[k];
            if id == 0 {
                break;
            }
            if self.hashes.get(id as usize - 1) == h && self.same(id, t)? {
                return Ok(id);
            }
            k = (k + 1) & self.table.mask();
        }
        let start = self.append(t)?;
        self.hashes.push(h);
        self.starts.push(start);
        let id = self.starts.count() as u32;
        self.table.slots[k] = id;
        if self.table.full(id as usize) {
            self.table.grow(self.hashes.iter());
        }
        Ok(id)
    }

    /// chunkStore's add: the text's global start.
    fn append(&mut self, t: &[u8]) -> Result<u32, String> {
        let chunk = 1u64 << self.bits;
        let n = t.len() as u64;
        if n > chunk {
            return Err(format!(
                "a text of {n} bytes is longer than a snapshot chunk"
            ));
        }
        if self.tail.len() >= TAIL {
            self.flush()?;
        }
        if self.used + n > chunk || self.used == chunk {
            // The chunk ends where it is used to; the next one starts 8-byte aligned in the file.
            let ends = self.chunk_at[self.chunk_len.len()] + self.used;
            let next = align8(ends);
            self.chunk_len.push(self.used);
            self.chunk_at.push(next);
            self.tail
                .extend_from_slice(&[0u8; 8][..(next - ends) as usize]);
            self.used = 0;
        }
        let start = u32::try_from(self.end()).map_err(|_| "more than 4 GB of text")?;
        self.tail.extend_from_slice(t);
        self.used += n;
        Ok(start)
    }

    fn flush(&mut self) -> Result<(), String> {
        write_at(&self.file, &self.tail, self.tail_at)?;
        self.tail_at += self.tail.len() as u64;
        self.tail.clear();
        Ok(())
    }

    /// Where a text lies in the file, and its length. It ends where the next one starts, or where its
    /// chunk does.
    fn place(&self, id: u32) -> (u64, usize) {
        let i = id as usize - 1;
        let start = u64::from(self.starts.get(i));
        let next = if i + 1 < self.starts.count() {
            u64::from(self.starts.get(i + 1))
        } else {
            self.end()
        };
        let c = (start >> self.bits) as usize;
        let within = start & ((1 << self.bits) - 1);
        let used = self.chunk_len.get(c).copied().unwrap_or(1 << self.bits);
        let len = (next - start).min(used - within);
        (self.chunk_at[c] + within, len as usize)
    }

    /// Gives `len` bytes at `at` to `each` in pieces, until it says no.
    fn pieces(
        &mut self,
        at: u64,
        len: usize,
        mut each: impl FnMut(&[u8]) -> bool,
    ) -> Result<(), String> {
        if at >= self.tail_at {
            // Texts are written whole, so one is in the file or here, never both.
            let from = (at - self.tail_at) as usize;
            each(&self.tail[from..from + len]);
            return Ok(());
        }
        let mut done = 0;
        while done < len {
            let from = at + done as u64;
            let no = from / BLOCK as u64;
            let within = (from % BLOCK as u64) as usize;
            let n = (BLOCK - within).min(len - done);
            let slot = (no % BLOCKS as u64) as usize;
            let held = slot * BLOCK;
            if self.block_no[slot] != no || self.block_len[slot] < within + n {
                let start = no * BLOCK as u64;
                let there = (self.tail_at - start).min(BLOCK as u64) as usize;
                self.block_no[slot] = u64::MAX;
                read_at(&self.file, &mut self.blocks[held..held + there], start)?;
                self.block_no[slot] = no;
                self.block_len[slot] = there;
            }
            if !each(&self.blocks[held + within..held + within + n]) {
                return Ok(());
            }
            done += n;
        }
        Ok(())
    }

    fn same(&mut self, id: u32, t: &[u8]) -> Result<bool, String> {
        let (at, len) = self.place(id);
        if len != t.len() {
            return Ok(false);
        }
        let mut rest = t;
        let mut same = true;
        self.pieces(at, len, |piece| {
            let (now, later) = rest.split_at(piece.len());
            rest = later;
            same = now == piece;
            same
        })?;
        Ok(same)
    }

    /// A text, into `out` (NULL is empty).
    pub fn read(&mut self, id: u32, out: &mut Vec<u8>) -> Result<(), String> {
        out.clear();
        if id == 0 {
            return Ok(());
        }
        let (at, len) = self.place(id);
        self.pieces(at, len, |piece| {
            out.extend_from_slice(piece);
            true
        })
    }

    /// Byte order of two texts (NULL as an empty one).
    pub fn order(&mut self, a: u32, b: u32) -> Result<Ordering, String> {
        if a == b {
            return Ok(Ordering::Equal);
        }
        let (mut x, mut y) = (Vec::new(), Vec::new());
        self.read(a, &mut x)?;
        self.read(b, &mut y)?;
        Ok(x.cmp(&y))
    }

    /// No text comes after this: writes what is left and lets the table go. Texts can still be read.
    pub fn close(&mut self) -> Result<(), String> {
        self.flush()?;
        self.tail = Vec::new();
        self.chunk_len.push(self.used);
        self.hashes = Paged::new();
        self.table.slots = Vec::new();
        Ok(())
    }

    /// Section pool.start: 0 for NULL, each text's start, and where the last ends.
    pub fn all_starts(&self) -> impl Iterator<Item = u32> {
        std::iter::once(0)
            .chain(self.starts.iter())
            .chain(std::iter::once(self.end() as u32))
    }
}

/// builder.ts wordIndex: the words of normalized names and each pair of neighbours joined, with the
/// items that have them. Items are added in ascending order.
pub struct WordIndex {
    words: Dict,
    /// The last item that had each word: a word counts once per item.
    last: Vec<u32>,
    pair_item: Paged<u32>,
    pair_word: Paged<u32>,
    joined: Vec<u8>,
}

impl Default for WordIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl WordIndex {
    pub fn new() -> WordIndex {
        WordIndex {
            words: Dict::new(),
            last: Vec::new(),
            pair_item: Paged::new(),
            pair_word: Paged::new(),
            joined: Vec::new(),
        }
    }

    pub fn add_name(&mut self, item: u32, norm: &str) {
        if norm.is_empty() {
            return;
        }
        for w in norm.split(' ') {
            self.add(item, w.as_bytes());
        }
        let mut joined = std::mem::take(&mut self.joined);
        for (a, b) in norm.split(' ').zip(norm.split(' ').skip(1)) {
            joined.clear();
            joined.extend_from_slice(a.as_bytes());
            joined.extend_from_slice(b.as_bytes());
            self.add(item, &joined);
        }
        self.joined = joined;
    }

    fn add(&mut self, item: u32, w: &[u8]) {
        let word = self.words.number(w);
        if word == self.last.len() {
            self.last.push(u32::MAX);
        }
        if self.last[word] != item {
            self.last[word] = item;
            self.pair_item.push(item);
            self.pair_word.push(word as u32);
        }
    }

    /// Distinct words.
    pub fn count(&self) -> usize {
        self.words.count()
    }

    /// Adds its four sections: `<prefix>.vocab`, `vocabOff`, `post` and `postOff`.
    pub fn lay_out(&self, sheet: &mut Sheet, prefix: &str) -> Result<(), String> {
        let n = self.words.count();
        let pairs = self.pair_item.count();
        sheet.add(
            &format!("{prefix}.vocab"),
            Kind::U8,
            self.words.texts.bytes.len(),
        )?;
        sheet.add(&format!("{prefix}.vocabOff"), Kind::I32, n + 1)?;
        sheet.add(&format!("{prefix}.post"), Kind::I32, pairs)?;
        sheet.add(&format!("{prefix}.postOff"), Kind::I32, n + 1)
    }

    /// Writes them: the words in byte order and each word's items. With `terms`, also the exact-term
    /// table (builder.ts termHash) as a section of that name, `term_slots` long.
    pub fn write(self, sheet: &Sheet, prefix: &str, terms: Option<&str>) -> Result<(), String> {
        let WordIndex {
            words,
            pair_item,
            pair_word,
            ..
        } = self;
        let n = words.count();
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by(|a, b| words.get(*a as usize).cmp(words.get(*b as usize)));

        let mut vocab = sheet.writer(&format!("{prefix}.vocab"), Kind::U8)?;
        let mut offsets = sheet.writer(&format!("{prefix}.vocabOff"), Kind::I32)?;
        let mut at = 0u32;
        offsets.put(&at.to_le_bytes())?;
        for w in &order {
            let w = words.get(*w as usize);
            vocab.put(w)?;
            at += w.len() as u32;
            offsets.put(&at.to_le_bytes())?;
        }
        vocab.finish()?;
        offsets.finish()?;

        if let Some(name) = terms {
            let mut table = vec![0u32; term_slots(n)];
            let mask = table.len() - 1;
            for (i, w) in order.iter().enumerate() {
                let mut h = 2_166_136_261u32;
                for c in words.get(*w as usize) {
                    h = (h ^ u32::from(*c)).wrapping_mul(16_777_619);
                }
                let mut k = h as usize & mask;
                while table[k] != 0 {
                    k = (k + 1) & mask;
                }
                table[k] = i as u32 + 1;
            }
            sheet.put_at(name, table.into_iter())?;
        }
        drop(words);

        let mut rank = vec![0u32; n];
        for (i, w) in order.iter().enumerate() {
            rank[*w as usize] = i as u32;
        }
        drop(order);
        let mut next = offsets_of(n, pair_word.iter().map(|w| rank[w as usize]));
        sheet.put_at(&format!("{prefix}.postOff"), next.iter().copied())?;
        let mut post = vec![0u32; pair_item.count()];
        for (item, word) in pair_item.iter().zip(pair_word.iter()) {
            let to = &mut next[rank[word as usize] as usize];
            post[*to as usize] = item;
            *to += 1;
        }
        sheet.put_at(&format!("{prefix}.post"), post.into_iter())
    }
}

/// The size of the exact-term table: the first power of two at least twice the terms.
pub fn term_slots(terms: usize) -> usize {
    (terms * 2).next_power_of_two()
}

/// Where each of `n` groups starts when their members lie one group after another, and where the last
/// ends.
pub fn offsets_of(n: usize, groups: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut offsets = vec![0u32; n + 1];
    for g in groups {
        offsets[g as usize + 1] += 1;
    }
    let mut sum = 0;
    for o in &mut offsets {
        sum += *o;
        *o = sum;
    }
    offsets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> (std::path::PathBuf, File) {
        let path = crate::db::test_folder().join(format!("pc-build-{name}-{}", std::process::id()));
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        (path, file)
    }

    /// More text than is held in memory, in small chunks: each is found again under its first number.
    #[test]
    fn a_text_is_kept_once() {
        let (path, file) = scratch("pool");
        let sheet = Sheet::new(file, 1000);
        let mut pool = sheet.pool(13);
        let text = |i: u32| format!("{i}:{}", "z".repeat((i % 97) as usize * 50));
        for i in 0..2000 {
            assert_eq!(pool.intern(text(i).as_bytes()), Ok(i + 1));
        }
        assert_eq!(pool.intern(b""), Ok(2001));
        for i in (0..2000).rev() {
            assert_eq!(pool.intern(text(i).as_bytes()), Ok(i + 1));
        }
        assert_eq!(pool.intern(b""), Ok(2001));
        assert_eq!(pool.order(1, 2), Ok(Ordering::Less));
        assert_eq!(pool.order(0, 2001), Ok(Ordering::Equal));
        assert!(pool.intern(&[b'x'; 8193]).is_err());
        pool.close().unwrap();
        let mut out = Vec::new();
        pool.read(1998, &mut out).unwrap();
        assert_eq!(out, text(1997).as_bytes());
        assert_eq!(pool.all_starts().count(), 2003);
        drop((pool, sheet));
        std::fs::remove_file(path).unwrap();
    }

    /// The header may need more or less room than was kept: the sections move, whole.
    #[test]
    fn sections_move_when_the_header_does() {
        let mut files = Vec::new();
        for reserve in [8, 304, 3 << 20] {
            let (path, file) = scratch(&format!("move-{reserve}"));
            let mut sheet = Sheet::new(file, reserve);
            sheet.add("b", Kind::I32, 600_000).unwrap();
            sheet.add("a", Kind::U8, 3).unwrap();
            sheet.place().unwrap();
            sheet.put_i32("b", 0..600_000).unwrap();
            sheet.put_u8("a", [1, 2, 3].into_iter()).unwrap();
            assert!(sheet.put_u8("a", [1, 2].into_iter()).is_err());
            assert!(sheet.put_u8("a", [1, 2, 3, 4].into_iter()).is_err());
            assert_eq!(sheet.finish("", "{}").unwrap().len(), 40);
            files.push(std::fs::read(&path).unwrap());
            std::fs::remove_file(path).unwrap();
        }
        assert!(files[0] == files[1] && files[1] == files[2]);
    }
}
