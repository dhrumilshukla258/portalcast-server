//! The measured video quality of a title (content/mediaInfo.ts, routes/streaming/mediaInfo.ts): any
//! signed-in viewer's player reports what it decoded, and cards show it. Checked and stored here as
//! Node does; Node keeps the rows in memory and reads them again when it is told (small_routes.rs).
//! Values only describe the title, never the viewer.

use crate::api::error;
use crate::auth::{Outcome, reply};
use crate::js_json::{JsObject, falsy};
use crate::settings::js_trim;
use hyper::StatusCode;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

/// The route's own limit (options.payload.maxBytes); a larger body is Node's to refuse.
pub const MAX_BODY: usize = 2048;
/// The GET answers for this many ids; the rest are ignored.
const MAX_IDS: usize = 200;
/// Digits a JavaScript number holds exactly, whatever they are.
const EXACT_DIGITS: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Movie,
    Episode,
}

impl Kind {
    fn of(text: &str) -> Option<Kind> {
        match text {
            "movie" => Some(Kind::Movie),
            "episode" => Some(Kind::Episode),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Kind::Movie => "movie",
            Kind::Episode => "episode",
        }
    }
}

/// What a player decoded.
#[derive(Clone, Debug, PartialEq)]
struct Video {
    width: i64,
    height: i64,
    fps: Option<f64>,
    codec: Option<String>,
}

impl Video {
    /// mediaInfo.ts qualityLabel: the larger of the height and what the width makes at 16:9, so a
    /// letterboxed 1920x800 is 1080p.
    fn label(&self) -> &'static str {
        // Math.round of a positive quotient.
        let from_width = (self.width * 9 * 2 + 16) / 32;
        match self.height.max(from_width) {
            2000.. => "2160p",
            1300.. => "1440p",
            1000.. => "1080p",
            700.. => "720p",
            560.. => "576p",
            460.. => "480p",
            _ => "SD",
        }
    }

    fn json(&self) -> String {
        let fps = self.fps.map_or("null".to_string(), |fps| fps.to_string());
        format!(
            "{{\"width\":{},\"height\":{},\"fps\":{fps},\"codec\":{},\"label\":\"{}\"}}",
            self.width,
            self.height,
            Value::from(self.codec.clone()),
            self.label()
        )
    }
}

/// mediaInfo.ts normalizeId: "movie_123", "0123" and " 123 " are "123". None: a number too long to be
/// exact in JavaScript.
fn normalize_id(id: &str) -> Option<String> {
    let id = js_trim(id);
    let id = ["movie_", "series_", "episode_"]
        .iter()
        .find_map(|kind| id.strip_prefix(kind))
        .unwrap_or(id);
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Some(id.into());
    }
    let digits = id.trim_start_matches('0');
    match digits.len() {
        0 => Some("0".into()),
        1..=EXACT_DIGITS => Some(digits.into()),
        _ => None,
    }
}

/// `Number(value)` of a member as written; undefined is NaN. None: a form this does not read.
fn number(value: Option<&str>) -> Option<f64> {
    let Some(value) = value else {
        return Some(f64::NAN);
    };
    match value {
        "null" | "false" => return Some(0.0),
        "true" => return Some(1.0),
        _ => {}
    }
    if value.starts_with(['[', '{']) {
        return None;
    }
    if !value.starts_with('"') {
        return value.parse().ok();
    }
    let text: String = serde_json::from_str(value).ok()?;
    let text = js_trim(&text);
    if text.is_empty() {
        return Some(0.0);
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (whole, part) = text.split_once('.').unwrap_or((text, "0"));
    (digits(whole) && digits(part))
        .then(|| text.parse().ok())
        .flatten()
}

/// `String(value)` of a member as written; None: a list or an object.
fn string(value: &str) -> Option<String> {
    match value.as_bytes().first()? {
        b'"' => serde_json::from_str(value).ok(),
        b'[' | b'{' => None,
        _ => Some(value.into()),
    }
}

/// `text.length`: UTF-16 units.
fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `Math.round(n * 1000) / 1000`.
fn to_thousandths(n: f64) -> f64 {
    let n = n * 1000.0;
    let below = n.floor();
    (if n - below >= 0.5 { below + 1.0 } else { below }) / 1000.0
}

/// A checked report, or what is wrong with it (mediaInfo.ts validateReport, in its order).
type Report = Result<(Kind, String, Video), &'static str>;

fn report_of(body: &JsObject) -> Option<Report> {
    let kind = body.get("itemType").filter(|t| t.starts_with('"'));
    let kind = kind.and_then(|t| serde_json::from_str::<String>(t).ok());
    let Some(kind) = kind.as_deref().and_then(Kind::of) else {
        return Some(Err("itemType must be movie or episode"));
    };
    let id = match body.get("itemId") {
        None | Some("null") => String::new(),
        Some(id) => string(id)?,
    };
    if js_trim(&id).is_empty() || js_length(&id) > 64 {
        return Some(Err("itemId required"));
    }
    let (width, height) = (number(body.get("width"))?, number(body.get("height"))?);
    let fits = |n: f64| n.fract() == 0.0 && (16.0..=8192.0).contains(&n);
    if !fits(width) || !fits(height) {
        return Some(Err("width/height out of range"));
    }
    let fps = match body.get("fps").filter(|fps| *fps != "null") {
        None => None,
        fps => {
            let fps = number(fps)?;
            if !(1.0..=240.0).contains(&fps) {
                return Some(Err("fps out of range"));
            }
            Some(to_thousandths(fps))
        }
    };
    let codec = match body.get("codec").filter(|codec| *codec != "null") {
        None => None,
        Some(codec) if !codec.starts_with('"') => return Some(Err("codec invalid")),
        Some(codec) => {
            let text: String = serde_json::from_str(codec).ok()?;
            if js_length(&text) > 40 {
                return Some(Err("codec invalid"));
            }
            (!falsy(codec)).then_some(text)
        }
    };
    let video = Video {
        width: width as i64,
        height: height as i64,
        fps,
        codec,
    };
    Some(Ok((kind, normalize_id(&id)?, video)))
}

/// `(await getActiveProfileId()) ?? 0`.
fn profile(conn: &Connection) -> Option<i64> {
    Some(crate::catalog_groups::active_profile(conn)?.unwrap_or(0))
}

/// The stored measurement; Some(None): there is none. None: a row Node did not write this way.
fn stored(conn: &Connection, profile: i64, kind: Kind, id: &str) -> Option<Option<Video>> {
    let read = |row: &rusqlite::Row| {
        let fps = match row.get_ref(2)? {
            ValueRef::Null => Some(None),
            ValueRef::Integer(n) => Some(Some(n as f64)),
            ValueRef::Real(n) => Some(Some(n)),
            _ => None,
        };
        // Beyond these JavaScript may write a number another way.
        let fps = fps.filter(|fps| fps.is_none_or(|n| (1.0..=240.0).contains(&n)));
        Ok(fps.map(|fps| (row.get(0), row.get(1), fps, row.get(3))))
    };
    let found = conn
        .prepare_cached(
            "SELECT width, height, fps, codec FROM media_info \
             WHERE profileId = ?1 AND itemType = ?2 AND itemId = ?3",
        )
        .ok()?
        .query_row(params![profile, kind.as_str(), id], read)
        .optional()
        .ok()?;
    let Some(found) = found else {
        return Some(None);
    };
    let (width, height, fps, codec) = found?;
    Some(Some(Video {
        width: width.ok()?,
        height: height.ok()?,
        fps,
        codec: codec.ok()?,
    }))
}

/// POST /api/v2/media-info, inside the caller's transaction: the answer, and whether a row changed.
/// None: left to Node, with nothing written.
pub fn record(conn: &Connection, body: &JsObject, now_ms: u64) -> Option<(Outcome, bool)> {
    let (kind, id, video) = match report_of(body)? {
        Ok(report) => report,
        Err(wrong) => return Some((reply(StatusCode::BAD_REQUEST, error(wrong)), false)),
    };
    let profile = profile(conn)?;
    let json = format!("{{\"success\":true,\"video\":{}}}", video.json());
    let is_new = stored(conn, profile, kind, &id)?.as_ref() != Some(&video);
    if is_new {
        conn.prepare_cached(
            "INSERT INTO media_info (profileId, itemType, itemId, width, height, fps, codec, createdAt, updatedAt) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8) \
             ON CONFLICT (profileId, itemType, itemId) DO UPDATE SET width = excluded.width, \
             height = excluded.height, fps = excluded.fps, codec = excluded.codec, updatedAt = excluded.updatedAt",
        )
        .ok()?
        .execute(params![
            profile,
            kind.as_str(),
            id,
            video.width,
            video.height,
            video.fps,
            video.codec,
            crate::time::sequelize_date(now_ms)
        ])
        .ok()?;
    }
    Some((reply(StatusCode::OK, json), is_new))
}

/// GET /api/v2/media-info?ids=movie:123,episode:456: those that were measured, by the key asked for.
pub fn list(conn: &Connection, ids: &str) -> Option<Outcome> {
    let profile = profile(conn)?;
    let mut found: Vec<(&str, String)> = Vec::new();
    let asked = ids.split(',').map(js_trim).filter(|key| !key.is_empty());
    for key in asked.take(MAX_IDS) {
        let mut parts = key.split(':');
        let kind = parts.next().and_then(Kind::of);
        let (Some(kind), Some(id)) = (kind, parts.next().filter(|id| !id.is_empty())) else {
            continue;
        };
        if found.iter().any(|(known, _)| *known == key) {
            continue;
        }
        if let Some(video) = stored(conn, profile, kind, &normalize_id(id)?)? {
            found.push((key, video.json()));
        }
    }
    let members: Vec<String> = found
        .iter()
        .map(|(key, video)| format!("{}:{video}", Value::from(*key)))
        .collect();
    Some(reply(StatusCode::OK, format!("{{{}}}", members.join(","))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_lose_their_kind_and_leading_zeros() {
        for (id, want) in [
            (" movie_0123 ", Some("123")),
            ("000", Some("0")),
            ("series_", Some("")),
            ("episode_movie_5", Some("movie_5")),
            ("L12", Some("L12")),
            ("281474976715657", Some("281474976715657")),
            ("1234567890123456", None),
        ] {
            assert_eq!(normalize_id(id).as_deref(), want, "{id}");
        }
    }

    #[test]
    fn labels_and_frame_rates_are_nodes() {
        let label = |width, height| {
            let (fps, codec) = (None, None);
            Video {
                width,
                height,
                fps,
                codec,
            }
            .label()
        };
        assert_eq!(label(1920, 800), "1080p");
        assert_eq!(label(3840, 1600), "2160p");
        assert_eq!(label(1244, 460), "720p"); // 699.75 rounds up
        assert_eq!(label(1243, 460), "576p");
        assert_eq!(label(16, 16), "SD");
        assert_eq!(to_thousandths(23.976023976).to_string(), "23.976");
        assert_eq!(to_thousandths(25.0).to_string(), "25");
    }
}
