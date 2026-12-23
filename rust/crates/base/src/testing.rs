//! What the tests of several areas share. Only for tests: the feature `testing`.

use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::Value;
use std::panic::resume_unwind;
use std::path::PathBuf;

/// Where the recorded cases lie (rust/tests/cases), for every crate.
pub fn cases() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/cases"))
}

/// Runs `work(0)` to `work(parts - 1)` at the same time, each in a thread and a runtime of its own, for replays
/// that mostly wait. Gives what each part gives, in order; a part that fails fails the test.
pub fn side_by_side<T, F>(parts: usize, work: impl Fn(usize) -> F + Sync) -> Vec<T>
where
    T: Send,
    F: Future<Output = T>,
{
    std::thread::scope(|scope| {
        let work = &work;
        let run = move |part: usize| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(work(part))
        };
        let running: Vec<_> = (0..parts)
            .map(|part| scope.spawn(move || run(part)))
            .collect();
        running
            .into_iter()
            .map(|part| part.join().unwrap_or_else(|failed| resume_unwind(failed)))
            .collect()
    })
}

fn sql(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(i64::from(*b)),
        Value::String(s) => Sql::Text(s.clone()),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Sql::Real(n.as_f64().unwrap()), Sql::Integer),
        // A Buffer as JSON.stringify writes it.
        _ => Sql::Blob(
            v["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_u64().unwrap() as u8)
                .collect(),
        ),
    }
}

/// Rows of Node's tables, as `{table: [row, ...]}`, put into a database made from the schema.
pub fn fill(conn: &Connection, tables: &Value) {
    conn.execute_batch("PRAGMA foreign_keys=OFF; BEGIN")
        .unwrap();
    for (table, rows) in tables.as_object().unwrap() {
        // Dates a recording leaves out, which the schema wants.
        let dated = conn
            .prepare(&format!("SELECT createdAt, updatedAt FROM `{table}`"))
            .is_ok();
        for row in rows.as_array().unwrap() {
            let mut row = row.as_object().unwrap().clone();
            for date in ["createdAt", "updatedAt"].iter().filter(|_| dated) {
                row.entry(*date).or_insert_with(|| "".into());
            }
            let names: Vec<String> = row.keys().map(|k| format!("`{k}`")).collect();
            let marks = vec!["?"; row.len()].join(", ");
            conn.execute(
                &format!(
                    "INSERT INTO `{table}` ({}) VALUES ({marks})",
                    names.join(", ")
                ),
                rusqlite::params_from_iter(row.values().map(sql)),
            )
            .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

/// Where two answers part, with a little of both.
pub fn difference(got: &str, want: &str) -> String {
    let same = got
        .chars()
        .zip(want.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let part = |s: &str| -> String { s.chars().skip(same.saturating_sub(80)).take(240).collect() };
    format!("at {same}\n   got {}\n  Node {}", part(got), part(want))
}

/// A folder of this test's own, removed at its end.
pub struct TempFolder(pub PathBuf);

impl TempFolder {
    pub fn new(name: &str) -> Self {
        let folder =
            crate::db::test_folder().join(format!("pc-images-{name}-{}", std::process::id()));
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

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match u8::try_from(body.len()) {
        Ok(short) if short < 128 => out.push(short),
        Ok(short) => out.extend_from_slice(&[0x81, short]),
        Err(_) => {
            let size = u16::try_from(body.len()).unwrap();
            out.push(0x82);
            out.extend_from_slice(&size.to_be_bytes());
        }
    }
    out.extend_from_slice(&body);
    out
}

/// A certificate for `localhost` that vouches for itself, and its key (PKCS8), new at every call.
pub fn certificate() -> (Vec<u8>, Vec<u8>) {
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    let random = ring::rand::SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, key.as_ref(), &random).unwrap();
    let oid = |bytes: &[u8]| der(0x06, &[bytes]);
    let signed_with = der(
        0x30,
        &[&oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02])],
    );
    let common_name = der(
        0x30,
        &[&oid(&[0x55, 0x04, 0x03]), &der(0x0c, &[b"stand-in"])],
    );
    let name = der(0x30, &[&der(0x31, &[&common_name])]);
    let valid = der(
        0x30,
        &[
            &der(0x17, &[b"200101000000Z"]),
            &der(0x17, &[b"491231235959Z"]),
        ],
    );
    let kind = der(
        0x30,
        &[
            &oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
            &oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
        ],
    );
    let public = der(
        0x30,
        &[&kind, &der(0x03, &[&[0], pair.public_key().as_ref()])],
    );
    let names = der(0x04, &[&der(0x30, &[&der(0x82, &[b"localhost"])])]);
    let extensions = der(
        0xa3,
        &[&der(
            0x30,
            &[&der(0x30, &[&oid(&[0x55, 0x1d, 0x11]), &names])],
        )],
    );
    let version = der(0xa0, &[&der(0x02, &[&[2]])]);
    let serial = der(0x02, &[&[1]]);
    let body = der(
        0x30,
        &[
            &version,
            &serial,
            &signed_with,
            &name,
            &valid,
            &name,
            &public,
            &extensions,
        ],
    );
    let signature = pair.sign(&random, &body).unwrap();
    let certificate = der(
        0x30,
        &[&body, &signed_with, &der(0x03, &[&[0], signature.as_ref()])],
    );
    (certificate, key.as_ref().to_vec())
}

/// The same as a PEM file has it. `label`: `CERTIFICATE`, `PRIVATE KEY` and so on.
pub fn pem(label: &str, bytes: &[u8]) -> String {
    let text = crate::crypto::base64(bytes);
    let lines: Vec<&str> = (0..text.len())
        .step_by(64)
        .map(|at| &text[at..text.len().min(at + 64)])
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}
