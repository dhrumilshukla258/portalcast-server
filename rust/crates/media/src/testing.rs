//! What the tests of several areas share. Only for tests: the feature `testing`.

use crate::media_probe::Programs;

/// The programs' stand-in.
pub fn programs() -> Programs {
    let node = std::env::var_os("NODE").unwrap_or_else(|| "node".into());
    let script = portalcast_base::testing::cases().join("stand-in-ffmpeg.mjs");
    let of = |name: &str| vec![node.clone(), script.clone().into(), name.into()];
    Programs {
        probe: of("ffprobe"),
        convert: of("ffmpeg"),
    }
}
