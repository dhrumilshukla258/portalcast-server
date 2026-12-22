//! src/infra/sniffImage.ts: what a file is by its bytes, never by its name or the type it claims.
//! Every image the relays pass on goes through this.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpg,
    Gif,
    Webp,
    Bmp,
    Ico,
    Avif,
    Svg,
}

impl ImageKind {
    pub fn mime(self) -> &'static str {
        match self {
            ImageKind::Png => "image/png",
            ImageKind::Jpg => "image/jpeg",
            ImageKind::Gif => "image/gif",
            ImageKind::Webp => "image/webp",
            ImageKind::Bmp => "image/bmp",
            ImageKind::Ico => "image/x-icon",
            ImageKind::Avif => "image/avif",
            ImageKind::Svg => "image/svg+xml",
        }
    }
}

/// How many bytes the sniffers need.
pub const SNIFF_BYTES: usize = 512;

/// The Content-Security-Policy that makes a relayed SVG inert even if opened in a tab.
pub const SVG_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";

// JavaScript's `\s`, and letters spelled out: its `i` flag does not take U+017F for an `s`.
static SVG: LazyLock<Regex> = LazyLock::new(|| {
    let space = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
    Regex::new(&format!(
        r"^(?:<\?[Xx][Mm][Ll][^>]*>{space}*)?(?:<!--(?s:.)*?-->{space}*)*(?:<![Dd][Oo][Cc][Tt][Yy][Pp][Ee] [Ss][Vv][Gg][^>]*>{space}*)?<[Ss][Vv][Gg](?:{space}|>)"
    ))
    .expect("svg pattern")
});

/// Raster formats only (safe to serve from our origin with no further headers).
pub fn sniff_raster(bytes: &[u8]) -> Option<ImageKind> {
    if bytes.len() < 12 {
        return None;
    }
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    if starts(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a]) {
        Some(ImageKind::Png)
    } else if starts(&[0xff, 0xd8, 0xff]) {
        Some(ImageKind::Jpg)
    } else if starts(b"GIF8") {
        Some(ImageKind::Gif)
    } else if starts(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(ImageKind::Webp)
    } else if starts(b"BM") {
        Some(ImageKind::Bmp)
    } else if starts(&[0, 0, 1, 0]) {
        Some(ImageKind::Ico)
    } else if &bytes[4..12] == b"ftypavif" {
        Some(ImageKind::Avif)
    } else {
        None
    }
}

/// Raster formats plus SVG, which may carry scripts: whoever sends it adds SVG_POLICY.
pub fn sniff(bytes: &[u8]) -> Option<ImageKind> {
    if let Some(kind) = sniff_raster(bytes) {
        return Some(kind);
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(SNIFF_BYTES)]);
    // trimStart drops a byte order mark too.
    let text = head.trim_start_matches(|c: char| {
        crate::settings::js_trim(c.encode_utf8(&mut [0; 4])).is_empty()
    });
    SVG.is_match(text).then_some(ImageKind::Svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_is_found_after_a_prolog_and_nowhere_else() {
        for text in [
            "<svg>",
            "<SVG\nwidth='1'>",
            "\u{feff} \n<?xml version=\"1.0\"?>\n<!-- a > b --> <!-- c --><!DOCTYPE svg PUBLIC \"x\"><svg >",
        ] {
            assert_eq!(sniff(text.as_bytes()), Some(ImageKind::Svg), "{text}");
        }
        for text in [
            "",
            "<svgx>",
            "<html><svg>",
            "x<svg>",
            "<\u{17f}vg >",
            "<!DOCTYPE html><svg>",
        ] {
            assert_eq!(sniff(text.as_bytes()), None, "{text}");
        }
    }
}
