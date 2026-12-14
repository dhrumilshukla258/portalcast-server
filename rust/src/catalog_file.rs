//! The catalog snapshot file Node writes (src/content/catalog/format.ts, built by builder.ts),
//! read as Node's reader (snapshot.ts) reads it. Every section is held in memory except the
//! text pool (most of the file: plots, names, list entries), which stays on disk and is read
//! a text at a time with positional reads, so the operating system's file cache decides what
//! of it stays in memory. rust/tests/cases/catalog-file.json is recorded from Node's reader.
//!
//! File: "PCCAT01\n" | header length (u32 LE) | header JSON | sections, 8-byte aligned, little
//! endian. Header: { format, version, builtAt, checksum, counts, sections: [{ name, type,
//! offset, length }] }; `checksum` is SHA-1 over the sections' bytes in the header's order.

// Read by the catalog routes as they move here; the tests read everything now.
#![allow(dead_code)]

use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

const MAGIC: &[u8; 8] = b"PCCAT01\n";
/// format.ts FORMAT.
const FORMAT: i64 = 2;
/// builder.ts INT_NULL: NULL in a whole-number column.
const INT_NULL: i32 = i32::MIN;
/// Read in pieces this size when checking the pool, so it is never held whole.
const PIECE: usize = 1 << 20;

/// A section as its typed array in Node.
#[derive(Debug)]
pub enum Column {
    U8(Vec<u8>),
    U16(Vec<u16>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    U32(Vec<u32>),
    F64(Vec<f64>),
}

impl Column {
    fn width(kind: &str) -> Option<usize> {
        Some(match kind {
            "Uint8Array" => 1,
            "Uint16Array" | "Int16Array" => 2,
            "Int32Array" | "Uint32Array" => 4,
            "Float64Array" => 8,
            _ => return None,
        })
    }

    fn decode(kind: &str, bytes: &[u8]) -> Option<Column> {
        macro_rules! le {
            ($t:ty, $n:literal) => {
                bytes
                    .chunks_exact($n)
                    .map(|b| <$t>::from_le_bytes(b.try_into().unwrap_or_default()))
                    .collect()
            };
        }
        Some(match kind {
            "Uint8Array" => Column::U8(bytes.to_vec()),
            "Uint16Array" => Column::U16(le!(u16, 2)),
            "Int16Array" => Column::I16(le!(i16, 2)),
            "Int32Array" => Column::I32(le!(i32, 4)),
            "Uint32Array" => Column::U32(le!(u32, 4)),
            "Float64Array" => Column::F64(le!(f64, 8)),
            _ => return None,
        })
    }

    pub fn len(&self) -> usize {
        match self {
            Column::U8(v) => v.len(),
            Column::U16(v) => v.len(),
            Column::I16(v) => v.len(),
            Column::I32(v) => v.len(),
            Column::U32(v) => v.len(),
            Column::F64(v) => v.len(),
        }
    }

    /// Element `i` as a JavaScript number reads it.
    pub fn num(&self, i: usize) -> Option<f64> {
        Some(match self {
            Column::U8(v) => f64::from(*v.get(i)?),
            Column::U16(v) => f64::from(*v.get(i)?),
            Column::I16(v) => f64::from(*v.get(i)?),
            Column::I32(v) => f64::from(*v.get(i)?),
            Column::U32(v) => f64::from(*v.get(i)?),
            Column::F64(v) => *v.get(i)?,
        })
    }

    /// A text id (Uint32 pool reference).
    pub fn id(&self, i: usize) -> Option<u32> {
        match self {
            Column::U32(v) => v.get(i).copied(),
            _ => None,
        }
    }

    fn bytes(&self) -> usize {
        self.len()
            * match self {
                Column::U8(_) => 1,
                Column::U16(_) | Column::I16(_) => 2,
                Column::I32(_) | Column::U32(_) => 4,
                Column::F64(_) => 8,
            }
    }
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
    pub version: i64,
    pub built_at: String,
    pub counts: serde_json::Map<String, serde_json::Value>,
    columns: HashMap<String, Column>,
    /// Bytes per pool chunk (2^meta.chunkBits).
    chunk: u64,
    /// Each pool chunk's place in the file: (offset, stored length; chunks are stored trimmed).
    pool: Vec<(u64, u64)>,
    /// Where each text starts in the pool; one more entry than texts (where the last ends).
    pool_start: Vec<u32>,
}

impl CatalogFile {
    /// Opens and checks a snapshot file; Err names what is wrong (Node rebuilds on any).
    pub fn open(path: &Path) -> Result<CatalogFile, String> {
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
        let sections = header["sections"].as_array().ok_or("no sections")?;

        let mut hash = Sha1::new();
        let mut columns = HashMap::new();
        let mut pool: Vec<(String, u64, u64)> = Vec::new();
        for s in sections {
            let name = s["name"].as_str().ok_or("a section without a name")?;
            let kind = s["type"].as_str().ok_or("a section without a type")?;
            let width =
                Column::width(kind).ok_or_else(|| format!("unknown section type {kind}"))?;
            let offset = s["offset"].as_u64().ok_or("a section without an offset")?;
            let bytes = s["length"]
                .as_u64()
                .and_then(|n| n.checked_mul(width as u64))
                .ok_or("a section without a length")?;
            if offset.checked_add(bytes).is_none_or(|end| end > size) {
                return Err(format!("section {name} past the end of the file"));
            }
            if name.starts_with("pool.chunk.") {
                // Checked in pieces, then left on disk.
                let mut buf = vec![0u8; PIECE.min(bytes as usize)];
                let mut done = 0u64;
                while done < bytes {
                    let n = PIECE.min((bytes - done) as usize);
                    read_at(&file, &mut buf[..n], offset + done).map_err(|e| e.to_string())?;
                    hash.update(&buf[..n]);
                    done += n as u64;
                }
                pool.push((name.to_string(), offset, bytes));
            } else {
                let mut buf = vec![0u8; bytes as usize];
                read_at(&file, &mut buf, offset).map_err(|e| e.to_string())?;
                hash.update(&buf);
                let column = Column::decode(kind, &buf)
                    .ok_or_else(|| format!("unknown section type {kind}"))?;
                columns.insert(name.to_string(), column);
            }
        }
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if header["checksum"].as_str() != Some(digest.as_str()) {
            return Err("snapshot checksum mismatch".into());
        }

        // snapshot.ts: chunks in name order; the pool's start offsets.
        pool.sort_by(|a, b| a.0.cmp(&b.0));
        let bits = match columns.get("meta.chunkBits") {
            Some(Column::U8(v)) if !v.is_empty() && v[0] < 40 => v[0],
            _ => return Err("no chunk size".into()),
        };
        let pool_start = match columns.remove("pool.start") {
            Some(Column::U32(v)) if !v.is_empty() => v,
            _ => return Err("no pool starts".into()),
        };
        Ok(CatalogFile {
            file,
            version: header["version"].as_i64().ok_or("no version")?,
            built_at: header["builtAt"].as_str().unwrap_or_default().to_string(),
            counts: header["counts"].as_object().cloned().unwrap_or_default(),
            columns,
            chunk: 1u64 << bits,
            pool: pool.into_iter().map(|(_, o, n)| (o, n)).collect(),
            pool_start,
        })
    }

    /// Bytes held in memory (the pool stays on disk).
    pub fn bytes(&self) -> usize {
        self.columns.values().map(Column::bytes).sum::<usize>() + self.pool_start.len() * 4
    }

    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.get(name)
    }

    /// snapshot.ts str: a pooled text; Ok(None) for id 0. Texts lie back to back, so one ends
    /// where the next starts, or at its chunk's (trimmed) end. Decoded as TextDecoder does
    /// (invalid bytes replaced, a leading byte order mark kept).
    pub fn text(&self, id: u32) -> Result<Option<String>, String> {
        if id == 0 {
            return Ok(None);
        }
        let i = id as usize;
        let (Some(&start), Some(&next)) = (self.pool_start.get(i), self.pool_start.get(i + 1))
        else {
            return Err(format!("no text {id}"));
        };
        let (start, next) = (u64::from(start), u64::from(next));
        let c = start / self.chunk;
        let base = c * self.chunk;
        let &(offset, stored) = self.pool.get(c as usize).ok_or("text past the pool")?;
        let from = (start - base).min(stored);
        let to = next.saturating_sub(base).min(stored).max(from);
        let mut buf = vec![0u8; (to - from) as usize];
        read_at(&self.file, &mut buf, offset + from).map_err(|e| e.to_string())?;
        Ok(Some(match String::from_utf8(buf) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }))
    }

    pub fn copy_count(&self) -> usize {
        self.columns.get("copy.byId").map_or(0, Column::len)
    }

    /// snapshot.ts copyIndex: a copy's index by content id, or None. Binary search over the
    /// ids in JavaScript's string order (UTF-16 code units).
    pub fn copy_index(&self, id: &str) -> Result<Option<usize>, String> {
        let (Some(Column::I32(by_id)), Some(ids)) =
            (self.columns.get("copy.byId"), self.columns.get("copy.id"))
        else {
            return Err("no copy ids".into());
        };
        let want: Vec<u16> = id.encode_utf16().collect();
        let (mut lo, mut hi) = (0i64, by_id.len() as i64 - 1);
        while lo <= hi {
            let m = (lo + hi) / 2;
            let copy = by_id[m as usize];
            let text_id = ids.id(copy as usize).ok_or("copy id out of range")?;
            let have = self.text(text_id)?.unwrap_or_default();
            match have.encode_utf16().cmp(want.iter().copied()) {
                std::cmp::Ordering::Equal => return Ok(Some(copy as usize)),
                std::cmp::Ordering::Less => lo = m + 1,
                std::cmp::Ordering::Greater => hi = m - 1,
            }
        }
        Ok(None)
    }

    /// snapshot.ts copyText: a text column of a copy.
    pub fn copy_text(&self, column: &str, i: usize) -> Result<Option<String>, String> {
        let col = self
            .columns
            .get(&format!("copy.{column}"))
            .ok_or_else(|| format!("snapshot has no section copy.{column}"))?;
        self.text(col.id(i).ok_or("not a text column")?)
    }

    /// snapshot.ts copyNum: a number column of a copy; None for NULL.
    pub fn copy_num(&self, column: &str, i: usize) -> Result<Option<f64>, String> {
        let col = self
            .columns
            .get(&format!("copy.{column}"))
            .ok_or_else(|| format!("snapshot has no section copy.{column}"))?;
        Ok(match col {
            Column::I32(v) => v.get(i).copied().filter(|n| *n != INT_NULL).map(f64::from),
            other => other.num(i).filter(|n| !n.is_nan()),
        })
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

    #[test]
    fn reads_what_node_reads() {
        let (file, want) = cases();
        let cat = CatalogFile::open(&file).unwrap();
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
        assert!(cat.bytes() > 0);
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let (file, _) = cases();
        let good = std::fs::read(&file).unwrap();
        let dir = std::env::temp_dir().join(format!("pc-catalog-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let try_with = |bytes: &[u8]| {
            let path = dir.join("snapshot-2.bin");
            std::fs::write(&path, bytes).unwrap();
            CatalogFile::open(&path).err()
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
        let cat = CatalogFile::open(Path::new(&file)).unwrap();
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
            "opened in {opened:?}, {} MB in memory; {} texts in {texts:?}; {} copies in {:?}",
            cat.bytes() / 1_048_576,
            strings.len(),
            copies.len(),
            t2.elapsed()
        );
    }
}
