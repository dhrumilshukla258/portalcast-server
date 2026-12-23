//! GET and HEAD /api/images/local?a=&s=&w=: My Library's pictures (src/routes/library/stream.ts, with
//! artSizes.ts and customArt.ts customArtPath). `a` is `<whose>.<kind>.<version>` as local_art.rs signs
//! it: a title's number, `f<number>` for an episode's still, or `c<content id>` for a picture chosen in
//! Admin. The rows say which file that is; it is opened by the rules in local_files.rs.
//!
//! `w` picks a smaller copy, which Node made with ffmpeg and keeps in the image cache under the signed
//! address: one that is there is sent from here, without waking the library's disk. One that is not is
//! made by picture_sizes.rs, once (without it, by Node: `scale`). Jellyfin scales its own.
//!
//! A picture's length is not among the headers here, as in Node, which sends pictures in chunks; hyper
//! adds it, for it knows how long the body is.

use crate::body::Body;
use crate::hapi_bytes::{self, Made, Payload};
use crate::jellyfin_relay::{Ids, Pass, ROOT, picture_path};
use crate::local_files::{
    Ctx, Left, Library, OpenFile, Place, cells, extension, folders_of, js_number, text, text_answer,
};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Response, StatusCode};
use portalcast_base::query::values;
use regex::Regex;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::path::Path;
use std::sync::{Arc, LazyLock};

/// artSizes.ts ART_WIDTHS.
const WIDTHS: [u32; 3] = [342, 780, 1280];
/// The version in the address changes with the picture.
const YEAR: &str = "public, max-age=31536000, immutable";
/// How often a chosen picture may name another title's before it is none (Node: without end).
const STEPS: usize = 8;

/// The SHA-1 of a text, in hex.
pub fn sha1(text: &str) -> String {
    let hash = Sha1::digest(text.as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Which picture an address means.
enum Asked {
    Title(i64),
    Still(i64),
    Chosen(String),
}

/// Where it is.
enum Found {
    /// In Jellyfin: the item it belongs to.
    There(String),
    /// Here: its file's name, and where that may be (None: nowhere).
    Here(String, Option<Place>),
    None,
}

/// An address's parts; None for one of another form.
fn read(address: &str) -> Option<(Result<Asked, Left>, &str)> {
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:(f?)([0-9]+)|c((?:movie|series)_[A-Za-z0-9_-]+))\.(poster|backdrop|logo|still)\.[0-9]+$",
        )
        .expect("picture address")
    });
    let parts = ADDRESS.captures(address)?;
    let kind = parts.get(4)?.as_str();
    if let Some(id) = parts.get(3) {
        return Some((Ok(Asked::Chosen(id.as_str().into())), kind));
    }
    let id = parts.get(2)?.as_str().parse::<i64>();
    let id = id.ok().filter(|id| *id < 1 << 53).ok_or("odd_id");
    let is_still = parts.get(1).is_some_and(|f| !f.is_empty());
    let asked = id.map(if is_still { Asked::Still } else { Asked::Title });
    Some((asked, kind))
}

fn picture_kind(name: &str) -> Option<&'static str> {
    Some(match &*extension(name) {
        ".jpg" | ".jpeg" => "image/jpeg",
        ".png" => "image/png",
        ".webp" => "image/webp",
        _ => return None,
    })
}

/// An episode's thumbnail beside it.
fn still(conn: &Connection, id: i64) -> Result<Found, Left> {
    let sql = "SELECT root, relPath, thumb, libraryId FROM media_files WHERE id = ?1";
    let Some([root, rel, thumb, library]) = cells(conn, sql, id)? else {
        return Ok(Found::None);
    };
    let Some(thumb) = text(thumb)?.filter(|t| !t.is_empty()) else {
        return Ok(Found::None);
    };
    let root = text(root)?.ok_or("odd_value")?;
    if root == ROOT {
        let rel = text(rel)?.ok_or("odd_value")?;
        return Ok(Ids::of(&rel).map_or(Found::None, |ids| Found::There(ids.item.into())));
    }
    let place = Place::of(&folders_of(conn, &library)?, &root, &[&thumb]);
    Ok(Found::Here(thumb, place))
}

/// The picture in a title's folder.
fn of_title(conn: &Connection, id: i64, kind: &str) -> Result<Found, Left> {
    let sql = "SELECT root, relPath, art, libraryId FROM local_items WHERE id = ?1";
    let Some([root, rel, art, library]) = cells(conn, sql, id)? else {
        return Ok(Found::None);
    };
    let art: Value = match text(art)? {
        Some(json) => serde_json::from_str(&json).map_err(|_| "odd_value")?,
        None => Value::Null,
    };
    let name = match art.get(kind) {
        Some(Value::String(name)) if !name.is_empty() => name,
        None | Some(Value::Null | Value::String(_)) => return Ok(Found::None),
        Some(_) => return Err("odd_value"),
    };
    let root = text(root)?.ok_or("odd_value")?;
    let rel = text(rel)?.ok_or("odd_value")?;
    if root == ROOT {
        return Ok(Found::There(rel));
    }
    let place = Place::of(&folders_of(conn, &library)?, &root, &[&rel, name]);
    Ok(Found::Here(name.clone(), place))
}

/// JSON as its column holds it.
fn json(cell: Sql) -> Result<Value, Left> {
    match text(cell)? {
        Some(json) => serde_json::from_str(&json).map_err(|_| "odd_value"),
        None => Ok(Value::Null),
    }
}

/// What the admin chose for a title that is hidden now (title_store.rs, customArt.ts readKept): other
/// versions still use its picture.
fn kept_lock(conn: &Connection, id: &str) -> Result<Value, Left> {
    let sql = "SELECT value FROM system_config WHERE key = ?1";
    match cells(conn, sql, format!("kept_title:{id}"))? {
        Some([kept]) => Ok(json(kept)?
            .get_mut("artLocked")
            .map_or(Value::Null, Value::take)),
        None => Ok(Value::Null),
    }
}

/// customArtPath: the picture chosen for a title, or for another version of it (`@<content id>`).
fn chosen(conn: &Connection, folder: &Path, id: String, kind: &str) -> Result<Found, Left> {
    let mut id = id;
    for _ in 0..STEPS {
        let sql = "SELECT artLocked FROM content_meta WHERE id = ?1";
        let mut lock = match cells(conn, sql, &id)? {
            Some([lock]) => json(lock)?,
            None => kept_lock(conn, &id)?,
        };
        if let Value::String(json) = &lock {
            lock = serde_json::from_str(json).unwrap_or(Value::Null);
        }
        let name = match lock.get(kind) {
            Some(Value::String(name)) if !name.is_empty() => name,
            None | Some(Value::Null | Value::String(_)) => return Ok(Found::None),
            Some(_) => return Err("odd_value"),
        };
        if let Some(other) = name.strip_prefix('@') {
            id = other.to_string();
            continue;
        }
        let is_kept = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        let own: String = id.chars().filter(is_kept).collect();
        let place = Place::in_folder(folder, &[&own, name]);
        return Ok(Found::Here(name.clone(), place));
    }
    Ok(Found::None)
}

impl Library {
    pub async fn picture(self: &Arc<Self>, ctx: &Ctx<'_>) -> Result<Response<Body>, Left> {
        let [address, signature, width] = values(ctx.query, ["a", "s", "w"])?;
        let address = address.unwrap_or_default();
        let signature = signature.unwrap_or_default();
        let not_found = || text_answer(ctx, StatusCode::NOT_FOUND, "Not found");
        let Some((asked, kind)) = read(&address) else {
            return not_found().await;
        };
        if !is_same(&ctx.secret.local_art_signature(&address), &signature) {
            return not_found().await;
        }
        let width = match width {
            Some(width) => js_number(&width)?,
            None => f64::NAN,
        };
        let width = WIDTHS.into_iter().find(|w| f64::from(*w) == width);
        let (asked, folder) = (asked?, ctx.config.custom_art.clone());
        let wanted = kind.to_string();
        let found = self.read(move |conn| match asked {
            Asked::Title(id) => of_title(conn, id, &wanted),
            Asked::Still(id) => still(conn, id),
            Asked::Chosen(id) => chosen(conn, &folder, id, &wanted),
        });
        let (name, place) = match found.await? {
            Found::Here(name, place) => (name, place),
            Found::There(item) => {
                let Some(path) = picture_path(&item, kind, width) else {
                    return not_found().await;
                };
                let pass = Pass {
                    path: &path,
                    range: false,
                    cache: YEAR,
                    kind: "image/jpeg",
                };
                return self.jellyfin.pass_on(ctx, pass).await;
            }
            Found::None => return not_found().await,
        };
        let Some(kind) = picture_kind(&name) else {
            return not_found().await;
        };
        let copies = ctx.config.image_cache.join("local");
        // One that may be nowhere has no smaller copy either. scaledArt's name for it.
        let name = width
            .zip(place.as_ref())
            .map(|(width, _)| format!("{}.jpg", sha1(&format!("{address}.{signature}|{width}"))));
        if let Some(name) = &name {
            let copy = Place::in_folder(&copies, &[&name[..2], name.as_str()]);
            if let Some(copy) = self.open(copy, "a scaled picture").await {
                return self.show(ctx, copy, "image/jpeg").await;
            }
        }
        let Some(open) = self.open(place, &format!("picture {address}")).await else {
            return not_found().await;
        };
        // While the cache's own disk hangs, a request would hang in Node: the whole picture then.
        if let (Some(width), Some(name)) = (width, &name)
            && !self.is_silent(&copies)
        {
            let Some(tools) = self.tools() else {
                return Err("scale");
            };
            let made = tools
                .sizes
                .make(&open.path, &copies.join(&name[..2]).join(name), width)
                .await;
            if made {
                let copy = Place::in_folder(&copies, &[&name[..2], name.as_str()]);
                if let Some(copy) = self.open(copy, "a scaled picture").await {
                    return self.show(ctx, copy, "image/jpeg").await;
                }
            }
        }
        self.show(ctx, open, kind).await
    }

    async fn show(
        &self,
        ctx: &Ctx<'_>,
        file: OpenFile,
        kind: &'static str,
    ) -> Result<Response<Body>, Left> {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(YEAR));
        let length = file.length;
        let log = ctx.access_log.clone();
        let body = self.send(file, 0, length, move |why| {
            log.line(format!("[local] read error on a picture: {why}"));
        })?;
        let made = Made {
            status: StatusCode::OK,
            fixed: false,
            headers,
            payload: Payload::Stream(body),
        };
        hapi_bytes::send(&ctx.request, ctx.stamp, made).await
    }
}

/// Equal, in a time that does not tell where they differ.
pub fn is_same(a: &str, b: &str) -> bool {
    let pairs = a.bytes().zip(b.bytes());
    a.len() == b.len() && pairs.fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_one_of_three_forms() {
        let of = |text: &str| {
            read(text).map(|(asked, kind)| {
                let whose = match asked {
                    Ok(Asked::Title(id)) => format!("title {id}"),
                    Ok(Asked::Still(id)) => format!("still {id}"),
                    Ok(Asked::Chosen(id)) => format!("chosen {id}"),
                    Err(why) => why.into(),
                };
                format!("{whose} {kind}")
            })
        };
        assert_eq!(of("12.poster.5").as_deref(), Some("title 12 poster"));
        assert_eq!(of("f12.still.0").as_deref(), Some("still 12 still"));
        assert_eq!(
            of("cseries_5-a.logo.1").as_deref(),
            Some("chosen series_5-a logo")
        );
        let long = "99999999999999999999.poster.1";
        assert_eq!(of(long).as_deref(), Some("odd_id poster"));
        for text in [
            "",
            "12.poster",
            "12.poster.x",
            "12.fanart.1",
            "c12.poster.1",
            "cmovie_../x.poster.1",
            "cmovie_é.poster.1",
            "../12.poster.1",
            "12.poster.1\n",
            "g12.poster.1",
        ] {
            assert_eq!(of(text), None, "{text}");
        }
    }

    /// Written from customArtPath, not recorded.
    #[test]
    fn a_hidden_titles_picture_is_still_found() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(crate::schema::prepare(&conn).failures.is_empty());
        conn.execute_batch(
            r#"INSERT INTO content_meta (id, artLocked, createdAt, updatedAt) VALUES
                 ('movie_2', '{"poster":"@movie_1","logo":"@movie_3","v":3}', '', ''), ('movie_4', NULL, '', '');
               INSERT INTO system_config (key, value, createdAt, updatedAt) VALUES
                 ('kept_title:movie_1', '{"artLocked":{"poster":"poster.png","v":3},"tmdbIdLocked":9,"poster":"p"}', '', ''),
                 ('kept_title:movie_4', '{"artLocked":{"poster":"old.png"}}', '', ''),
                 ('kept_title:movie_5', 'null', '', ''), ('kept_title:movie_6', '{"artLocked":null}', '', '');"#,
        )
        .unwrap();
        let name = |id: &str, kind: &str| match chosen(
            &conn,
            Path::new("/custom"),
            id.to_string(),
            kind,
        ) {
            Ok(Found::Here(name, _)) => Some(name),
            Ok(_) => None,
            Err(why) => panic!("{id}: {why}"),
        };
        assert_eq!(name("movie_2", "poster").as_deref(), Some("poster.png"));
        assert_eq!(name("movie_1", "poster").as_deref(), Some("poster.png"));
        // Kept without this picture, not kept at all, or the title has a row: that one counts.
        for (id, kind) in [
            ("movie_1", "logo"),
            ("movie_2", "logo"),
            ("movie_3", "poster"),
            ("movie_4", "poster"),
            ("movie_5", "poster"),
            ("movie_6", "poster"),
        ] {
            assert_eq!(name(id, kind), None, "{id} {kind}");
        }
    }
}
