//! Films or series: the two kinds of title (catalog_page.rs and the title store both name them).

/// The endings of video files: a library's films, and what a download may be saved as
/// (Node: src/content/library/naming.ts VIDEO_EXTS).
pub const VIDEO_EXTS: [&str; 13] = [
    ".mkv", ".mp4", ".m4v", ".avi", ".mov", ".ts", ".m2ts", ".webm", ".wmv", ".mpg", ".mpeg",
    ".flv", ".3gp",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Movie,
    Series,
}

impl Kind {
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Movie => "movie_",
            Kind::Series => "series_",
        }
    }
}
