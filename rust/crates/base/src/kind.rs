//! Films or series: the two kinds of title (catalog_page.rs and the title store both name them).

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
