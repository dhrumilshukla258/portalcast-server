//! The catalog snapshot file Node writes (src/content/catalog/format.ts, built by builder.ts),
//! read as Node's reader (snapshot.ts) reads it, in three tiers (owner, 2026-12-15: memory
//! decided by use):
//! 1. resident: the sections named in `Tiers::resident` (search tables, sorted ids, ranking
//!    columns) are read into memory when the file is opened;
//! 2. cached: other reads go through a cache of 16 KB file blocks, capped at
//!    `Tiers::cache_bytes`, which drops the least recently used block when full; what people
//!    open stays, the rest goes;
//! 3. the file: positional reads (no shared cursor), so the operating system's file cache
//!    keeps what is used; it is shared, and given back when memory is short.
//!
//! The file is checked once when opened. rust/tests/cases/catalog-file.json is recorded from
//! Node's reader.
//!
//! File: "PCCAT01\n" | header length (u32 LE) | header JSON | sections, 8-byte aligned, little
//! endian. Header: { format, version, builtAt, checksum, counts, sections: [{ name, type,
//! offset, length }] }; `checksum` is SHA-1 over the sections' bytes in the header's order.

// Read by the catalog routes as they move here; the tests read everything now.
#![allow(dead_code)]

use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::path::Path;
use std::sync::Mutex;

const MAGIC: &[u8; 8] = b"PCCAT01\n";
/// format.ts FORMAT.
const FORMAT: i64 = 2;
/// builder.ts INT_NULL: NULL in a whole-number column.
const INT_NULL: i32 = i32::MIN;
/// The checksum is computed over pieces this size, so the file is never held whole.
const PIECE: usize = 1 << 20;
/// The cache's unit: reads are served from whole blocks this size, aligned in the file.
const BLOCK: u64 = 16 << 10;

/// What is held in memory: the sections read whole when opened, and the cache's cap.
#[derive(Clone, Debug, Default)]
pub struct Tiers {
    /// Section names; a name ending in `*` names every section starting with the rest.
    pub resident: Vec<String>,
    /// The block cache's cap in bytes; 0 turns it off.
    pub cache_bytes: usize,
}

/// The block cache's counters, for Admin.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    /// Bytes held now.
    pub held: usize,
    pub cap: usize,
}

/// File blocks by block number, least recently used first in `order`.
#[derive(Default)]
struct Cache {
    blocks: HashMap<u64, (Box<[u8]>, u64)>,
    /// Use tick -> block number.
    order: BTreeMap<u64, u64>,
    tick: u64,
    stats: CacheStats,
}

impl Cache {
    /// Block `n`, marked as just used.
    fn get(&mut self, n: u64) -> Option<&[u8]> {
        self.tick += 1;
        let tick = self.tick;
        let (_, used) = self.blocks.get_mut(&n)?;
        self.order.remove(used);
        self.order.insert(tick, n);
        *used = tick;
        self.blocks.get(&n).map(|(b, _)| &b[..])
    }

    /// Keeps block `n`, dropping the least recently used ones past the cap.
    fn put(&mut self, n: u64, bytes: Box<[u8]>) {
        if bytes.len() > self.stats.cap {
            return;
        }
        while self.stats.held + bytes.len() > self.stats.cap {
            let Some((_, old)) = self.order.pop_first() else {
                break;
            };
            if let Some((b, _)) = self.blocks.remove(&old) {
                self.stats.held -= b.len();
            }
        }
        self.tick += 1;
        self.stats.held += bytes.len();
        self.order.insert(self.tick, n);
        self.blocks.insert(n, (bytes, self.tick));
    }
}

/// A section's element type: its typed array in Node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    U8,
    U16,
    I16,
    I32,
    U32,
    F64,
}

impl Kind {
    fn of(name: &str) -> Option<Kind> {
        Some(match name {
            "Uint8Array" => Kind::U8,
            "Uint16Array" => Kind::U16,
            "Int16Array" => Kind::I16,
            "Int32Array" => Kind::I32,
            "Uint32Array" => Kind::U32,
            "Float64Array" => Kind::F64,
            _ => return None,
        })
    }

    pub fn width(self) -> usize {
        match self {
            Kind::U8 => 1,
            Kind::U16 | Kind::I16 => 2,
            Kind::I32 | Kind::U32 => 4,
            Kind::F64 => 8,
        }
    }

    /// One element, as a JavaScript number reads it.
    fn decode(self, b: &[u8]) -> f64 {
        match self {
            Kind::U8 => f64::from(b[0]),
            Kind::U16 => f64::from(u16::from_le_bytes([b[0], b[1]])),
            Kind::I16 => f64::from(i16::from_le_bytes([b[0], b[1]])),
            Kind::I32 => f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            Kind::U32 => f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            Kind::F64 => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        }
    }
}

/// A category list of the snapshot (snapshot.ts listCategory).
#[derive(Clone, Debug, PartialEq)]
pub struct ListCategory {
    pub series: bool,
    pub id: String,
    /// Its entries: `start..end`.
    pub start: usize,
    pub end: usize,
}

/// Where a section lies in the file.
#[derive(Clone, Copy, Debug)]
pub struct Section {
    pub kind: Kind,
    offset: u64,
    pub len: usize,
}

/// Reads `buf.len()` bytes at `offset` without moving a shared cursor (safe to share).
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            let n = file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(())
    }
}

pub struct CatalogFile {
    file: File,
    size: u64,
    /// Tier 1: resident sections' bytes by their offset in the file.
    resident: BTreeMap<u64, Box<[u8]>>,
    /// Tier 2.
    cache: Mutex<Cache>,
    pub version: i64,
    pub built_at: String,
    pub counts: serde_json::Map<String, serde_json::Value>,
    sections: HashMap<String, Section>,
    /// Bytes per pool chunk (2^meta.chunkBits).
    chunk: u64,
    /// Each pool chunk's place in the file: (offset, stored length; chunks are stored trimmed).
    pool: Vec<(u64, u64)>,
    /// Where each text starts in the pool; one more entry than texts (where the last ends).
    pool_start: Section,
}

impl CatalogFile {
    /// Opens and checks a snapshot file, holding what `tiers` names; Err names what is wrong
    /// (Node rebuilds on any).
    pub fn open(path: &Path, tiers: &Tiers) -> Result<CatalogFile, String> {
        let file = File::open(path).map_err(|e| format!("cannot open: {e}"))?;
        let size = file.metadata().map_err(|e| e.to_string())?.len();
        let mut head = [0u8; 12];
        read_at(&file, &mut head, 0).map_err(|_| "not a snapshot file")?;
        if &head[..8] != MAGIC {
            return Err("not a snapshot file".into());
        }
        let len = u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as u64;
        if 12 + len > size {
            return Err("header past the end of the file".into());
        }
        let mut text = vec![0u8; len as usize];
        read_at(&file, &mut text, 12).map_err(|e| e.to_string())?;
        let header: serde_json::Value =
            serde_json::from_slice(&text).map_err(|e| format!("header: {e}"))?;
        let format = header["format"].as_i64();
        if format != Some(FORMAT) {
            return Err(format!("snapshot format {format:?}, expected {FORMAT}"));
        }
        let listed = header["sections"].as_array().ok_or("no sections")?;

        let mut hash = Sha1::new();
        let mut buf = vec![0u8; PIECE];
        let mut sections = HashMap::new();
        let mut resident = BTreeMap::new();
        let wanted = |name: &str| {
            tiers.resident.iter().any(|r| match r.strip_suffix('*') {
                Some(prefix) => name.starts_with(prefix),
                None => r == name,
            })
        };
        for s in listed {
            let name = s["name"].as_str().ok_or("a section without a name")?;
            let type_name = s["type"].as_str().ok_or("a section without a type")?;
            let kind =
                Kind::of(type_name).ok_or_else(|| format!("unknown section type {type_name}"))?;
            let offset = s["offset"].as_u64().ok_or("a section without an offset")?;
            let len = s["length"].as_u64().ok_or("a section without a length")?;
            let bytes = len
                .checked_mul(kind.width() as u64)
                .ok_or("a section too long")?;
            if offset.checked_add(bytes).is_none_or(|end| end > size) {
                return Err(format!("section {name} past the end of the file"));
            }
            if wanted(name) && bytes > 0 {
                let mut held = vec![0u8; bytes as usize];
                read_at(&file, &mut held, offset).map_err(|e| e.to_string())?;
                hash.update(&held);
                resident.insert(offset, held.into_boxed_slice());
            } else {
                let mut done = 0u64;
                while done < bytes {
                    let n = PIECE.min((bytes - done) as usize);
                    read_at(&file, &mut buf[..n], offset + done).map_err(|e| e.to_string())?;
                    hash.update(&buf[..n]);
                    done += n as u64;
                }
            }
            sections.insert(
                name.to_string(),
                Section {
                    kind,
                    offset,
                    len: len as usize,
                },
            );
        }
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if header["checksum"].as_str() != Some(digest.as_str()) {
            return Err("snapshot checksum mismatch".into());
        }

        // snapshot.ts: the pool's chunks in name order.
        let mut chunks: Vec<(&String, &Section)> = sections
            .iter()
            .filter(|(n, s)| n.starts_with("pool.chunk.") && s.kind == Kind::U8)
            .collect();
        chunks.sort_by(|a, b| a.0.cmp(b.0));
        let pool = chunks
            .into_iter()
            .map(|(_, s)| (s.offset, s.len as u64))
            .collect();
        let pool_start = match sections.get("pool.start") {
            Some(s) if s.kind == Kind::U32 && s.len > 0 => *s,
            _ => return Err("no pool starts".into()),
        };
        let mut cat = CatalogFile {
            file,
            size,
            resident,
            cache: Mutex::new(Cache {
                stats: CacheStats {
                    cap: tiers.cache_bytes,
                    ..CacheStats::default()
                },
                ..Cache::default()
            }),
            version: header["version"].as_i64().ok_or("no version")?,
            built_at: header["builtAt"].as_str().unwrap_or_default().to_string(),
            counts: header["counts"].as_object().cloned().unwrap_or_default(),
            sections,
            chunk: 0,
            pool,
            pool_start,
        };
        let bits = cat.section("meta.chunkBits")?;
        let bits = cat.num(&bits, 0)?;
        if bits >= 40.0 {
            return Err("no chunk size".into());
        }
        cat.chunk = 1u64 << bits as u32;
        Ok(cat)
    }

    /// Fills `buf` from the file at `offset`: from a resident section, else from cached blocks,
    /// else from the file (keeping the blocks read).
    fn read(&self, buf: &mut [u8], offset: u64) -> Result<(), String> {
        let end = offset
            .checked_add(buf.len() as u64)
            .filter(|&e| e <= self.size)
            .ok_or("a read past the end of the file")?;
        if let Some((&at, held)) = self.resident.range(..=offset).next_back()
            && end <= at + held.len() as u64
        {
            let from = (offset - at) as usize;
            buf.copy_from_slice(&held[from..from + buf.len()]);
            return Ok(());
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.stats.cap == 0 {
            drop(cache);
            return read_at(&self.file, buf, offset).map_err(|e| e.to_string());
        }
        let mut done = 0usize;
        while done < buf.len() {
            let at = offset + done as u64;
            let n = at / BLOCK;
            let within = (at - n * BLOCK) as usize;
            // Copies what `buf` still needs from a block; how many bytes.
            let take = |block: &[u8], buf: &mut [u8], done: usize| {
                let k = (block.len() - within).min(buf.len() - done);
                buf[done..done + k].copy_from_slice(&block[within..within + k]);
                k
            };
            if let Some(block) = cache.get(n) {
                let k = take(block, buf, done);
                cache.stats.hits += 1;
                done += k;
                continue;
            }
            cache.stats.misses += 1;
            let start = n * BLOCK;
            let mut block = vec![0u8; BLOCK.min(self.size - start) as usize];
            read_at(&self.file, &mut block, start).map_err(|e| e.to_string())?;
            let k = take(&block, buf, done);
            done += k;
            cache.put(n, block.into_boxed_slice());
        }
        Ok(())
    }

    /// The block cache's counters.
    pub fn cache_stats(&self) -> CacheStats {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).stats
    }

    /// A section by name.
    pub fn section(&self, name: &str) -> Result<Section, String> {
        self.sections
            .get(name)
            .copied()
            .ok_or_else(|| format!("snapshot has no section {name}"))
    }

    /// The raw bytes of elements `from..to` of a section: one read.
    fn bytes(&self, s: &Section, from: usize, to: usize) -> Result<Vec<u8>, String> {
        if from > to || to > s.len {
            return Err(format!("elements {from}..{to} past a section of {}", s.len));
        }
        let w = s.kind.width();
        let mut buf = vec![0u8; (to - from) * w];
        self.read(&mut buf, s.offset + (from * w) as u64)?;
        Ok(buf)
    }

    /// Element `i` of a section, as a JavaScript number reads it.
    pub fn num(&self, s: &Section, i: usize) -> Result<f64, String> {
        Ok(s.kind.decode(&self.bytes(s, i, i + 1)?))
    }

    /// Elements `from..to` of a section, as JavaScript numbers: one read.
    pub fn nums(&self, s: &Section, from: usize, to: usize) -> Result<Vec<f64>, String> {
        let w = s.kind.width();
        Ok(self
            .bytes(s, from, to)?
            .chunks_exact(w)
            .map(|b| s.kind.decode(b))
            .collect())
    }

    /// Element `i` of a whole-number section (ids, offsets, indexes).
    fn int(&self, s: &Section, i: usize) -> Result<i64, String> {
        if s.kind == Kind::F64 {
            return Err("not a whole-number section".into());
        }
        Ok(self.num(s, i)? as i64)
    }

    /// snapshot.ts str: a pooled text; Ok(None) for id 0. Texts lie back to back, so one ends
    /// where the next starts, or at its chunk's (trimmed) end. Decoded as TextDecoder does
    /// (invalid bytes replaced, a leading byte order mark kept). Two reads.
    pub fn text(&self, id: u32) -> Result<Option<String>, String> {
        if id == 0 {
            return Ok(None);
        }
        let i = id as usize;
        let ends = self.nums(&self.pool_start, i, i + 2)?;
        let (start, next) = (ends[0] as u64, ends[1] as u64);
        let c = start / self.chunk;
        let base = c * self.chunk;
        let &(offset, stored) = self.pool.get(c as usize).ok_or("text past the pool")?;
        let from = (start - base).min(stored);
        let to = next.saturating_sub(base).min(stored).max(from);
        let mut buf = vec![0u8; (to - from) as usize];
        self.read(&mut buf, offset + from)?;
        Ok(Some(match String::from_utf8(buf) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }))
    }

    /// Texts held: one less than the pool's start offsets.
    pub fn text_count(&self) -> usize {
        self.pool_start.len - 1
    }

    pub fn copy_count(&self) -> usize {
        self.sections.get("copy.byId").map_or(0, |s| s.len)
    }

    /// snapshot.ts copyIndex: a copy's index by content id, or None. Binary search over the
    /// ids in JavaScript's string order (UTF-16 code units).
    pub fn copy_index(&self, id: &str) -> Result<Option<usize>, String> {
        let by_id = self.section("copy.byId")?;
        let ids = self.section("copy.id")?;
        let want: Vec<u16> = id.encode_utf16().collect();
        let (mut lo, mut hi) = (0i64, by_id.len as i64 - 1);
        while lo <= hi {
            let m = (lo + hi) / 2;
            let copy = self.int(&by_id, m as usize)? as usize;
            let have = self.text(self.int(&ids, copy)? as u32)?.unwrap_or_default();
            match have.encode_utf16().cmp(want.iter().copied()) {
                std::cmp::Ordering::Equal => return Ok(Some(copy)),
                std::cmp::Ordering::Less => lo = m + 1,
                std::cmp::Ordering::Greater => hi = m - 1,
            }
        }
        Ok(None)
    }

    /// snapshot.ts copyText: a text column of a copy.
    pub fn copy_text(&self, column: &str, i: usize) -> Result<Option<String>, String> {
        let s = self.section(&format!("copy.{column}"))?;
        if s.kind != Kind::U32 {
            return Err("not a text column".into());
        }
        self.text(self.int(&s, i)? as u32)
    }

    /// snapshot.ts copyNum: a number column of a copy; None for NULL.
    pub fn copy_num(&self, column: &str, i: usize) -> Result<Option<f64>, String> {
        let s = self.section(&format!("copy.{column}"))?;
        let v = self.num(&s, i)?;
        Ok(match s.kind {
            Kind::I32 if v == f64::from(INT_NULL) => None,
            _ if v.is_nan() => None,
            _ => Some(v),
        })
    }

    // ── category lists (snapshot.ts list*) ──

    /// Number of category lists (both types, in the order they were built).
    pub fn list_category_count(&self) -> usize {
        self.sections.get("list.type").map_or(0, |s| s.len)
    }

    /// Category list `c`: its type, category id and entry range.
    pub fn list_category(&self, c: usize) -> Result<ListCategory, String> {
        let start = self.section("list.start")?;
        let bounds = self.nums(&start, c, c + 2)?;
        Ok(ListCategory {
            series: self.num(&self.section("list.type")?, c)? == 2.0,
            id: self
                .text(self.int(&self.section("list.catId")?, c)? as u32)?
                .unwrap_or_default(),
            start: bounds[0] as usize,
            end: bounds[1] as usize,
        })
    }

    /// The category list (index) holding entry `k`: binary search over the lists' starts.
    pub fn list_category_of(&self, k: usize) -> Result<usize, String> {
        let start = self.section("list.start")?;
        let (mut lo, mut hi) = (0usize, start.len.saturating_sub(2));
        while lo < hi {
            let m = (lo + hi).div_ceil(2);
            if self.int(&start, m)? <= k as i64 {
                lo = m;
            } else {
                hi = m - 1;
            }
        }
        Ok(lo)
    }

    /// Number of list entries (both types).
    pub fn list_entry_count(&self) -> usize {
        self.sections.get("list.itemCopy").map_or(0, |s| s.len)
    }

    /// The keys of entry shape `sh`, each written as `"key":`.
    fn shape_keys(&self, sh: usize) -> Result<Vec<String>, String> {
        let id = self.int(&self.section("list.shapes")?, sh)? as u32;
        let text = self.text(id)?.unwrap_or_default();
        let keys: Vec<String> =
            serde_json::from_str(&text).map_err(|e| format!("entry shape {sh}: {e}"))?;
        keys.iter()
            .map(|k| serde_json::to_string(k).map(|k| k + ":"))
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())
    }

    /// snapshot.ts listItemJson: entry `k`'s JSON text, equal to JSON.stringify of the cached
    /// entry (same keys, same order), rebuilt from its shape and pooled values.
    pub fn list_item_json(&self, k: usize) -> Result<String, String> {
        let sh = self.int(&self.section("list.itemShape")?, k)? as usize;
        let off = self.nums(&self.section("list.valOff")?, k, k + 2)?;
        let vals = self.section("list.vals")?;
        let ids = self.nums(&vals, off[0] as usize, off[1] as usize)?;
        let value = |id: f64| -> Result<String, String> {
            Ok(self.text(id as u32)?.unwrap_or_else(|| "null".into()))
        };
        if sh == 0 {
            return value(*ids.first().ok_or("an entry without its value")?);
        }
        let keys = self.shape_keys(sh)?;
        let mut json = String::from("{");
        for (j, &id) in ids.iter().enumerate() {
            if j > 0 {
                json.push(',');
            }
            json.push_str(keys.get(j).ok_or("an entry longer than its shape")?);
            json.push_str(&value(id)?);
        }
        json.push('}');
        Ok(json)
    }

    /// The copy (content_meta row) of entry `k`, or None when it has none yet.
    pub fn list_item_copy(&self, k: usize) -> Result<Option<usize>, String> {
        let c = self.int(&self.section("list.itemCopy")?, k)?;
        Ok(usize::try_from(c).ok())
    }

    /// Entry `k`'s item id (stream_id / series_id) as text, as String(item.stream_id) gives it.
    pub fn list_item_id(&self, k: usize) -> Result<Option<String>, String> {
        self.text(self.int(&self.section("list.itemId")?, k)? as u32)
    }

    /// snapshot.ts listEntriesWithId: the entries of this type carrying this item id, in list
    /// order (binary search over list.byItemId: type, then id in JavaScript's string order).
    pub fn list_entries_with_id(&self, series: bool, id: &str) -> Result<Vec<usize>, String> {
        let order = self.section("list.byItemId")?;
        let types = self.section("list.type")?;
        let want_type = if series { 2.0 } else { 1.0 };
        let want: Vec<u16> = id.encode_utf16().collect();
        let cmp = |k: usize| -> Result<std::cmp::Ordering, String> {
            let t = self.num(&types, self.list_category_of(k)?)?;
            if t != want_type {
                return Ok(t.total_cmp(&want_type));
            }
            let have = self.list_item_id(k)?.unwrap_or_default();
            Ok(have.encode_utf16().cmp(want.iter().copied()))
        };
        let (mut lo, mut hi) = (0usize, order.len);
        while lo < hi {
            let m = (lo + hi) / 2;
            if cmp(self.int(&order, m)? as usize)? == std::cmp::Ordering::Less {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        let mut out = Vec::new();
        for i in lo..order.len {
            let k = self.int(&order, i)? as usize;
            if cmp(k)? != std::cmp::Ordering::Equal {
                break;
            }
            out.push(k);
        }
        Ok(out)
    }

    /// Memory this holds beyond the file: the header's section list, the resident sections
    /// and the cached blocks.
    pub fn held(&self) -> usize {
        self.sections.len() * (std::mem::size_of::<Section>() + 48)
            + self.pool.len() * 16
            + std::mem::size_of::<CatalogFile>()
            + self.resident.values().map(|b| b.len()).sum::<usize>()
            + self.cache_stats().held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn cases() -> (std::path::PathBuf, Value) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("rust/tests/cases");
        let data: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("catalog-file.json")).unwrap())
                .unwrap();
        let file = dir.join("catalog").join(data["file"].as_str().unwrap());
        (file, data)
    }

    /// Every tier gives Node's answers: the file alone, all of it resident, a resident pool
    /// with the rest cached, and the cache alone.
    #[test]
    fn reads_what_node_reads() {
        let (file, want) = cases();
        let tiers = [
            Tiers::default(),
            Tiers {
                resident: vec!["*".into()],
                cache_bytes: 0,
            },
            Tiers {
                resident: vec!["pool.*".into(), "copy.byId".into()],
                cache_bytes: 1 << 20,
            },
            Tiers {
                resident: vec![],
                cache_bytes: 1 << 20,
            },
        ];
        for t in &tiers {
            let cat = CatalogFile::open(&file, t).unwrap();
            reads_as_node(&cat, &want);
            let stats = cat.cache_stats();
            assert!(stats.held <= stats.cap, "{t:?}: {stats:?}");
            if t.cache_bytes > 0 {
                assert!(stats.hits > stats.misses, "{t:?}: {stats:?}");
            } else {
                assert_eq!(stats.hits + stats.misses, 0, "{t:?}");
            }
        }
        let all = CatalogFile::open(&file, &tiers[1]).unwrap();
        assert!(all.held() >= std::fs::metadata(&file).unwrap().len() as usize / 2);
    }

    /// The cache keeps the most recently used blocks within its cap.
    #[test]
    fn the_cache_drops_the_least_recently_used() {
        let mut c = Cache::default();
        c.stats.cap = 30;
        c.put(1, vec![1; 10].into());
        c.put(2, vec![2; 10].into());
        c.put(3, vec![3; 10].into());
        assert!(c.get(1).is_some()); // 1 is now the most recent
        c.put(4, vec![4; 10].into()); // drops 2
        assert!(c.get(2).is_none());
        assert_eq!(c.get(1), Some(&[1u8; 10][..]));
        assert!(c.get(3).is_some() && c.get(4).is_some());
        assert_eq!(c.stats.held, 30);
        c.put(5, vec![5; 25].into()); // drops the oldest until it fits: 1, 3 and 4
        assert_eq!(c.stats.held, 25);
        assert_eq!(c.blocks.len(), 1);
        c.put(6, vec![6; 31].into()); // larger than the cap: not kept
        assert!(c.get(6).is_none() && c.get(5).is_some());
    }

    fn reads_as_node(cat: &CatalogFile, want: &Value) {
        assert_eq!(Some(cat.version), want["version"].as_i64());
        assert_eq!(cat.built_at, want["builtAt"].as_str().unwrap());
        assert_eq!(Value::Object(cat.counts.clone()), want["counts"]);
        assert_eq!(cat.copy_count() as u64, want["copyCount"].as_u64().unwrap());
        for (id, text) in want["strings"].as_array().unwrap().iter().enumerate() {
            let got = cat.text(id as u32).unwrap();
            assert_eq!(got.as_deref(), text.as_str(), "text {id}");
        }
        let columns = want["columns"].as_array().unwrap();
        for row in want["copies"].as_array().unwrap() {
            let id = row["id"].as_str().unwrap();
            let index = cat.copy_index(id).unwrap();
            assert_eq!(
                index.map_or(-1, |i| i as i64),
                row["index"].as_i64().unwrap(),
                "{id}"
            );
            let Some(i) = index else { continue };
            for c in columns {
                let name = c["name"].as_str().unwrap();
                let expected = &row["columns"][name];
                if c["kind"] == "text" {
                    assert_eq!(
                        cat.copy_text(name, i).unwrap().as_deref(),
                        expected.as_str(),
                        "{id} {name}"
                    );
                } else {
                    assert_eq!(
                        cat.copy_num(name, i).unwrap(),
                        expected.as_f64(),
                        "{id} {name}"
                    );
                }
            }
        }
        assert_eq!(cat.text_count(), want["strings"].as_array().unwrap().len());
        assert!(cat.text(u32::MAX).is_err());

        let lists = &want["lists"];
        let categories = lists["categories"].as_array().unwrap();
        assert_eq!(cat.list_category_count(), categories.len());
        for (c, w) in categories.iter().enumerate() {
            let got = cat.list_category(c).unwrap();
            assert_eq!(got.series, w["type"] == "series", "list {c}");
            assert_eq!(got.id, w["id"].as_str().unwrap(), "list {c}");
            assert_eq!(got.start as u64, w["start"].as_u64().unwrap(), "list {c}");
            assert_eq!(got.end as u64, w["end"].as_u64().unwrap(), "list {c}");
        }
        let entries = lists["entries"].as_array().unwrap();
        assert_eq!(cat.list_entry_count(), entries.len());
        for (k, w) in entries.iter().enumerate() {
            assert_eq!(
                cat.list_item_json(k).unwrap(),
                w["json"].as_str().unwrap(),
                "entry {k}"
            );
            assert_eq!(
                cat.list_item_id(k).unwrap().as_deref(),
                w["id"].as_str(),
                "entry {k}"
            );
            assert_eq!(
                cat.list_item_copy(k).unwrap().map_or(-1, |c| c as i64),
                w["copy"].as_i64().unwrap(),
                "entry {k}"
            );
            assert_eq!(
                cat.list_category_of(k).unwrap() as u64,
                w["category"].as_u64().unwrap(),
                "entry {k}"
            );
        }
        for w in lists["lookups"].as_array().unwrap() {
            let id = w["id"].as_str().unwrap();
            let got = cat.list_entries_with_id(w["type"] == "series", id).unwrap();
            let expected: Vec<usize> = w["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_u64().unwrap() as usize)
                .collect();
            assert_eq!(got, expected, "{} {id}", w["type"]);
        }
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let (file, _) = cases();
        let good = std::fs::read(&file).unwrap();
        let dir = crate::db::test_folder().join(format!("pc-catalog-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let try_with = |bytes: &[u8]| {
            let path = dir.join("snapshot-2.bin");
            std::fs::write(&path, bytes).unwrap();
            CatalogFile::open(&path, &Tiers::default()).err()
        };
        // One byte of a section changed (a text in the pool, which stays on disk).
        let len = u32::from_le_bytes(good[8..12].try_into().unwrap()) as usize;
        let header: Value = serde_json::from_slice(&good[12..12 + len]).unwrap();
        let chunk = header["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "pool.chunk.000")
            .unwrap();
        let mut bad = good.clone();
        bad[chunk["offset"].as_u64().unwrap() as usize + 1] ^= 1;
        assert_eq!(
            try_with(&bad).as_deref(),
            Some("snapshot checksum mismatch")
        );
        // Cut short, another file, another format.
        assert!(
            try_with(&good[..good.len() - 8])
                .unwrap()
                .contains("past the end")
        );
        assert_eq!(try_with(b"hello").as_deref(), Some("not a snapshot file"));
        let mut other = good.clone();
        other[..8].copy_from_slice(b"PCCAT02\n");
        assert_eq!(try_with(&other).as_deref(), Some("not a snapshot file"));
        let at = good.windows(10).position(|w| w == b"\"format\":2").unwrap();
        let mut newer = good.clone();
        newer[at + 9] = b'3';
        assert!(try_with(&newer).unwrap().contains("format"));
        assert!(try_with(&good).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real snapshot against a sample Node read from it: PC_CATALOG_FILE, PC_CATALOG_SAMPLE.
    #[test]
    #[ignore = "needs a real snapshot file"]
    fn reads_a_real_file_as_node_does() {
        let file = std::env::var("PC_CATALOG_FILE").unwrap();
        let sample: Value = serde_json::from_str(
            &std::fs::read_to_string(std::env::var("PC_CATALOG_SAMPLE").unwrap()).unwrap(),
        )
        .unwrap();
        let t0 = std::time::Instant::now();
        let tiers = Tiers {
            resident: std::env::var("PC_CATALOG_RESIDENT")
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            cache_bytes: std::env::var("PC_CATALOG_CACHE_MB")
                .map_or(0, |v| v.parse::<usize>().unwrap() << 20),
        };
        let cat = CatalogFile::open(Path::new(&file), &tiers).unwrap();
        let opened = t0.elapsed();
        let t1 = std::time::Instant::now();
        let strings = sample["strings"].as_object().unwrap();
        for (id, text) in strings {
            let got = cat.text(id.parse().unwrap()).unwrap();
            assert_eq!(got.as_deref(), text.as_str(), "text {id}");
        }
        let texts = t1.elapsed();
        let t2 = std::time::Instant::now();
        let copies = sample["copies"].as_array().unwrap();
        for c in copies {
            let i = cat.copy_index(c["id"].as_str().unwrap()).unwrap();
            assert_eq!(i.map_or(-1, |i| i as i64), c["index"].as_i64().unwrap());
            let i = i.unwrap();
            assert_eq!(
                cat.copy_text("name", i).unwrap().as_deref(),
                c["name"].as_str()
            );
            assert_eq!(
                cat.copy_text("overview", i).unwrap().as_deref(),
                c["overview"].as_str()
            );
        }
        eprintln!(
            "opened in {opened:?}, {} KB held; {} texts in {texts:?}; {} copies in {:?}; {:?}",
            cat.held() / 1024,
            strings.len(),
            copies.len(),
            t2.elapsed(),
            cat.cache_stats()
        );
    }
}
