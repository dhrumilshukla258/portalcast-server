#![allow(dead_code)] // wired by the lead
//! What a TMDB answer for a title becomes in our fields: src/content/tmdb.ts buildMeta (poster,
//! backdrop, rating, cast, director, trailer, countries, keywords, the detail page's tagline, age
//! rating, runtime, studios, logo and people), genderOf, fetchPerson's and fetchTvSeasonCount's
//! reading, and the pure part of metaEnrichment.ts resolveMeta (what is stored for a title: the
//! year, genres, countries and themes TMDB or the portal gives). Pure: the caller fetches.
//! rust/tests/cases/match-rules.json is recorded from Node's own functions.
//!
//! Left to Node (None, counted by `left_to_node::why`): an answer with a field of a type TMDB does
//! not send (a number for a name, an object in a list of names, a text where a number is), a
//! country code that is not two ASCII letters, a list of logos that Node sorts with an inconsistent
//! comparator, and wherever Node itself would throw.

use crate::match_rules::{
    NULL, first_four_units, get, list, odd, text, text_or_none, to_number, truthy,
};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(crate) const IMG_BASE: &str = "https://image.tmdb.org/t/p";
/// The widest backdrops below this are not "high-res" (tmdb.ts MIN_BACKDROP_WIDTH).
const MIN_BACKDROP_WIDTH: f64 = 1920.0;
const CERT_COUNTRIES: [&str; 5] = ["US", "IN", "GB", "CA", "AU"];
const WRITER_JOBS: [&str; 7] = [
    "Screenplay",
    "Writer",
    "Story",
    "Novel",
    "Author",
    "Teleplay",
    "Characters",
];

/// tmdb.ts TitlePerson.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    /// "cast", "director", "writer" or "creator".
    pub kind: &'static str,
    pub name: String,
    pub role: Option<String>,
    pub order: i64,
    pub tmdb_person_id: Option<i64>,
    pub photo: Option<String>,
    pub gender: Option<i64>,
}

/// tmdb.ts TitleDetails.
#[derive(Clone, Debug, PartialEq)]
pub struct Details {
    pub tagline: Option<String>,
    pub age_rating: Option<String>,
    pub runtime: Option<f64>,
    pub studios: Vec<String>,
    pub collection: Option<String>,
    pub original_title: Option<String>,
    pub premiered: Option<String>,
    pub logo: Option<String>,
    pub people: Vec<Person>,
}

/// tmdb.ts TmdbMeta.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub backdrop_hd: Option<String>,
    pub overview: Option<String>,
    pub cast: Option<String>,
    pub director: Option<String>,
    pub trailer_key: Option<String>,
    pub tmdb_id: i64,
    pub genres: Vec<String>,
    pub original_language: Option<String>,
    pub countries: Vec<String>,
    pub keyword_ids: Vec<i64>,
    pub release_year: Option<String>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub imdb_id: Option<String>,
    pub details: Details,
}

/// A whole number as JSON prints it (45, not 45.0).
fn number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9e15 {
        json!(f as i64)
    } else {
        json!(f)
    }
}

impl Person {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind, "name": self.name, "role": self.role, "order": self.order,
            "tmdbPersonId": self.tmdb_person_id, "photo": self.photo, "gender": self.gender,
        })
    }
}

impl Details {
    pub fn to_json(&self) -> Value {
        json!({
            "tagline": self.tagline, "ageRating": self.age_rating,
            "runtime": self.runtime.map(number), "studios": self.studios,
            "collection": self.collection, "originalTitle": self.original_title,
            "premiered": self.premiered, "logo": self.logo,
            "people": self.people.iter().map(Person::to_json).collect::<Vec<_>>(),
        })
    }
}

impl Meta {
    /// What JSON.stringify makes of Node's TmdbMeta.
    pub fn to_json(&self) -> Value {
        json!({
            "poster": self.poster, "backdrop": self.backdrop, "backdropHd": self.backdrop_hd,
            "overview": self.overview, "cast": self.cast, "director": self.director,
            "trailerKey": self.trailer_key, "tmdbId": self.tmdb_id, "genres": self.genres,
            "originalLanguage": self.original_language, "countries": self.countries,
            "keywordIds": self.keyword_ids, "releaseYear": self.release_year,
            "rating": self.rating.map(number), "ratingCount": self.rating_count,
            "imdbId": self.imdb_id, "details": self.details.to_json(),
        })
    }
}

// ── countries ──────────────────────────────────────────────────────────────────

/// What Intl.DisplayNames(["en"], { type: "region" }) calls a code, for every pair of capital
/// letters it names (countryNames.ts countryLabel, its own overrides included), sorted. Recorded
/// from Node by gen-match-rules.ts; a code not listed is its own label.
const REGIONS: &[(&str, &str)] = &[
    ("AC", "Ascension Island"),
    ("AD", "Andorra"),
    ("AE", "United Arab Emirates"),
    ("AF", "Afghanistan"),
    ("AG", "Antigua & Barbuda"),
    ("AI", "Anguilla"),
    ("AL", "Albania"),
    ("AM", "Armenia"),
    ("AN", "Curaçao"),
    ("AO", "Angola"),
    ("AQ", "Antarctica"),
    ("AR", "Argentina"),
    ("AS", "American Samoa"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("AW", "Aruba"),
    ("AX", "Åland Islands"),
    ("AZ", "Azerbaijan"),
    ("BA", "Bosnia & Herzegovina"),
    ("BB", "Barbados"),
    ("BD", "Bangladesh"),
    ("BE", "Belgium"),
    ("BF", "Burkina Faso"),
    ("BG", "Bulgaria"),
    ("BH", "Bahrain"),
    ("BI", "Burundi"),
    ("BJ", "Benin"),
    ("BL", "St. Barthélemy"),
    ("BM", "Bermuda"),
    ("BN", "Brunei"),
    ("BO", "Bolivia"),
    ("BQ", "Caribbean Netherlands"),
    ("BR", "Brazil"),
    ("BS", "Bahamas"),
    ("BT", "Bhutan"),
    ("BU", "Myanmar (Burma)"),
    ("BV", "Bouvet Island"),
    ("BW", "Botswana"),
    ("BY", "Belarus"),
    ("BZ", "Belize"),
    ("CA", "Canada"),
    ("CC", "Cocos (Keeling) Islands"),
    ("CD", "Congo - Kinshasa"),
    ("CF", "Central African Republic"),
    ("CG", "Congo - Brazzaville"),
    ("CH", "Switzerland"),
    ("CI", "Côte d’Ivoire"),
    ("CK", "Cook Islands"),
    ("CL", "Chile"),
    ("CM", "Cameroon"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CP", "Clipperton Island"),
    ("CQ", "Sark"),
    ("CR", "Costa Rica"),
    ("CS", "Serbia"),
    ("CU", "Cuba"),
    ("CV", "Cape Verde"),
    ("CW", "Curaçao"),
    ("CX", "Christmas Island"),
    ("CY", "Cyprus"),
    ("CZ", "Czechia"),
    ("DD", "Germany"),
    ("DE", "Germany"),
    ("DG", "Diego Garcia"),
    ("DJ", "Djibouti"),
    ("DK", "Denmark"),
    ("DM", "Dominica"),
    ("DO", "Dominican Republic"),
    ("DY", "Benin"),
    ("DZ", "Algeria"),
    ("EA", "Ceuta & Melilla"),
    ("EC", "Ecuador"),
    ("EE", "Estonia"),
    ("EG", "Egypt"),
    ("EH", "Western Sahara"),
    ("ER", "Eritrea"),
    ("ES", "Spain"),
    ("ET", "Ethiopia"),
    ("EU", "European Union"),
    ("EZ", "Eurozone"),
    ("FI", "Finland"),
    ("FJ", "Fiji"),
    ("FK", "Falkland Islands"),
    ("FM", "Micronesia"),
    ("FO", "Faroe Islands"),
    ("FR", "France"),
    ("FX", "France"),
    ("GA", "Gabon"),
    ("GB", "United Kingdom"),
    ("GD", "Grenada"),
    ("GE", "Georgia"),
    ("GF", "French Guiana"),
    ("GG", "Guernsey"),
    ("GH", "Ghana"),
    ("GI", "Gibraltar"),
    ("GL", "Greenland"),
    ("GM", "Gambia"),
    ("GN", "Guinea"),
    ("GP", "Guadeloupe"),
    ("GQ", "Equatorial Guinea"),
    ("GR", "Greece"),
    ("GS", "South Georgia & South Sandwich Islands"),
    ("GT", "Guatemala"),
    ("GU", "Guam"),
    ("GW", "Guinea-Bissau"),
    ("GY", "Guyana"),
    ("HK", "Hong Kong SAR China"),
    ("HM", "Heard & McDonald Islands"),
    ("HN", "Honduras"),
    ("HR", "Croatia"),
    ("HT", "Haiti"),
    ("HU", "Hungary"),
    ("HV", "Burkina Faso"),
    ("IC", "Canary Islands"),
    ("ID", "Indonesia"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IM", "Isle of Man"),
    ("IN", "India"),
    ("IO", "British Indian Ocean Territory"),
    ("IQ", "Iraq"),
    ("IR", "Iran"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JE", "Jersey"),
    ("JM", "Jamaica"),
    ("JO", "Jordan"),
    ("JP", "Japan"),
    ("KE", "Kenya"),
    ("KG", "Kyrgyzstan"),
    ("KH", "Cambodia"),
    ("KI", "Kiribati"),
    ("KM", "Comoros"),
    ("KN", "St. Kitts & Nevis"),
    ("KP", "North Korea"),
    ("KR", "South Korea"),
    ("KW", "Kuwait"),
    ("KY", "Cayman Islands"),
    ("KZ", "Kazakhstan"),
    ("LA", "Laos"),
    ("LB", "Lebanon"),
    ("LC", "St. Lucia"),
    ("LI", "Liechtenstein"),
    ("LK", "Sri Lanka"),
    ("LR", "Liberia"),
    ("LS", "Lesotho"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("LY", "Libya"),
    ("MA", "Morocco"),
    ("MC", "Monaco"),
    ("MD", "Moldova"),
    ("ME", "Montenegro"),
    ("MF", "St. Martin"),
    ("MG", "Madagascar"),
    ("MH", "Marshall Islands"),
    ("MK", "North Macedonia"),
    ("ML", "Mali"),
    ("MM", "Myanmar (Burma)"),
    ("MN", "Mongolia"),
    ("MO", "Macao SAR China"),
    ("MP", "Northern Mariana Islands"),
    ("MQ", "Martinique"),
    ("MR", "Mauritania"),
    ("MS", "Montserrat"),
    ("MT", "Malta"),
    ("MU", "Mauritius"),
    ("MV", "Maldives"),
    ("MW", "Malawi"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("MZ", "Mozambique"),
    ("NA", "Namibia"),
    ("NC", "New Caledonia"),
    ("NE", "Niger"),
    ("NF", "Norfolk Island"),
    ("NG", "Nigeria"),
    ("NH", "Vanuatu"),
    ("NI", "Nicaragua"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NP", "Nepal"),
    ("NR", "Nauru"),
    ("NU", "Niue"),
    ("NZ", "New Zealand"),
    ("OM", "Oman"),
    ("PA", "Panama"),
    ("PE", "Peru"),
    ("PF", "French Polynesia"),
    ("PG", "Papua New Guinea"),
    ("PH", "Philippines"),
    ("PK", "Pakistan"),
    ("PL", "Poland"),
    ("PM", "St. Pierre & Miquelon"),
    ("PN", "Pitcairn Islands"),
    ("PR", "Puerto Rico"),
    ("PS", "Palestinian Territories"),
    ("PT", "Portugal"),
    ("PW", "Palau"),
    ("PY", "Paraguay"),
    ("QA", "Qatar"),
    ("QO", "Outlying Oceania"),
    ("RE", "Réunion"),
    ("RH", "Zimbabwe"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russia"),
    ("RW", "Rwanda"),
    ("SA", "Saudi Arabia"),
    ("SB", "Solomon Islands"),
    ("SC", "Seychelles"),
    ("SD", "Sudan"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SH", "St. Helena"),
    ("SI", "Slovenia"),
    ("SJ", "Svalbard & Jan Mayen"),
    ("SK", "Slovakia"),
    ("SL", "Sierra Leone"),
    ("SM", "San Marino"),
    ("SN", "Senegal"),
    ("SO", "Somalia"),
    ("SR", "Suriname"),
    ("SS", "South Sudan"),
    ("ST", "São Tomé & Príncipe"),
    ("SU", "Soviet Union"),
    ("SV", "El Salvador"),
    ("SX", "Sint Maarten"),
    ("SY", "Syria"),
    ("SZ", "Eswatini"),
    ("TA", "Tristan da Cunha"),
    ("TC", "Turks & Caicos Islands"),
    ("TD", "Chad"),
    ("TF", "French Southern Territories"),
    ("TG", "Togo"),
    ("TH", "Thailand"),
    ("TJ", "Tajikistan"),
    ("TK", "Tokelau"),
    ("TL", "Timor-Leste"),
    ("TM", "Turkmenistan"),
    ("TN", "Tunisia"),
    ("TO", "Tonga"),
    ("TP", "Timor-Leste"),
    ("TR", "Türkiye"),
    ("TT", "Trinidad & Tobago"),
    ("TV", "Tuvalu"),
    ("TW", "Taiwan"),
    ("TZ", "Tanzania"),
    ("UA", "Ukraine"),
    ("UG", "Uganda"),
    ("UK", "United Kingdom"),
    ("UM", "U.S. Outlying Islands"),
    ("UN", "United Nations"),
    ("US", "United States"),
    ("UY", "Uruguay"),
    ("UZ", "Uzbekistan"),
    ("VA", "Vatican City"),
    ("VC", "St. Vincent & Grenadines"),
    ("VD", "Vietnam"),
    ("VE", "Venezuela"),
    ("VG", "British Virgin Islands"),
    ("VI", "U.S. Virgin Islands"),
    ("VN", "Vietnam"),
    ("VU", "Vanuatu"),
    ("WF", "Wallis & Futuna"),
    ("WS", "Samoa"),
    ("XA", "Pseudo-Accents"),
    ("XB", "Pseudo-Bidi"),
    ("XC", "Czechoslovakia"),
    ("XI", "Kosovo"),
    ("XK", "Kosovo"),
    ("YD", "Yemen"),
    ("YE", "Yemen"),
    ("YT", "Mayotte"),
    ("YU", "Serbia"),
    ("ZA", "South Africa"),
    ("ZM", "Zambia"),
    ("ZR", "Congo - Kinshasa"),
    ("ZW", "Zimbabwe"),
    ("ZZ", "Unknown Region"),
];

/// countryNames.ts countryLabel of a two-letter code; None for any other text.
pub fn country_label(code: &str) -> Option<String> {
    if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
        return odd();
    }
    let upper = code.to_ascii_uppercase();
    Some(
        match REGIONS.binary_search_by_key(&upper.as_str(), |r| r.0) {
            Ok(at) => REGIONS[at].1.to_string(),
            Err(_) => code.to_string(),
        },
    )
}

// ── people ─────────────────────────────────────────────────────────────────────

/// tmdb.ts genderOf: 0 not set, 1 female, 2 male, 3 non-binary; None when missing or odd. The
/// outer None is "left to Node". `v` None is a key that is not there.
pub fn gender_of(v: Option<&Value>) -> Option<Option<i64>> {
    let Some(v) = v else {
        return Some(None);
    };
    let n = to_number(v)?;
    Some((n.fract() == 0.0 && (0.0..=3.0).contains(&n)).then_some(n as i64))
}

/// A person's name when there is one (`if (!c?.name) return`); odd when it is not text.
fn name_of(c: &Value) -> Option<Option<&str>> {
    match get(c, "name") {
        Value::String(n) if !n.is_empty() => Some(Some(n)),
        v if !truthy(v) => Some(None),
        _ => odd(),
    }
}

/// `c.id ?? null`.
fn id_of(c: &Value) -> Option<Option<i64>> {
    match get(c, "id") {
        Value::Null => Some(None),
        Value::Number(n) => n.as_i64().map(Some).or_else(odd),
        _ => odd(),
    }
}

fn photo_of(c: &Value) -> Option<Option<String>> {
    Some(text_or_none(get(c, "profile_path"))?.map(|p| format!("{IMG_BASE}/w185{p}")))
}

/// `c.roles?.[0]?.character`.
fn first_role_character(c: &Value) -> Option<&Value> {
    match get(c, "roles") {
        Value::Null => Some(&NULL),
        Value::Array(a) => Some(a.first().map_or(&NULL, |r| get(r, "character"))),
        _ => odd(),
    }
}

fn people_of(detail: &Value, movie: bool) -> Option<Vec<Person>> {
    let mut out = Vec::new();
    let aggregate = get(detail, "aggregate_credits");
    let credits = if movie || aggregate.is_null() {
        get(detail, "credits")
    } else {
        aggregate
    };
    for (i, c) in list(get(credits, "cast"))?.iter().take(20).enumerate() {
        let Some(name) = name_of(c)? else {
            continue;
        };
        let character = get(c, "character");
        let role = if character.is_null() {
            first_role_character(c)?
        } else {
            character
        };
        let order = match get(c, "order") {
            Value::Null => i as i64,
            Value::Number(n) => n.as_i64().or_else(odd)?,
            _ => return odd(),
        };
        out.push(Person {
            kind: "cast",
            name: name.to_string(),
            role: text_or_none(role)?.map(String::from),
            order,
            tmdb_person_id: id_of(c)?,
            photo: photo_of(c)?,
            gender: gender_of(c.get("gender"))?,
        });
    }
    let mut seen: HashSet<String> = HashSet::new();
    for (i, c) in list(get(get(detail, "credits"), "crew"))?
        .iter()
        .enumerate()
    {
        let Some(name) = name_of(c)? else {
            continue;
        };
        let job = match get(c, "job") {
            Value::String(j) => j.as_str(),
            _ => "",
        };
        let kind = if job == "Director" {
            "director"
        } else if WRITER_JOBS.contains(&job) {
            "writer"
        } else {
            continue;
        };
        if !seen.insert(format!("{kind}:{name}")) {
            continue;
        }
        out.push(Person {
            kind,
            name: name.to_string(),
            role: (kind == "writer").then(|| job.to_string()),
            order: i as i64,
            tmdb_person_id: id_of(c)?,
            photo: photo_of(c)?,
            gender: gender_of(c.get("gender"))?,
        });
    }
    for (i, c) in list(get(detail, "created_by"))?.iter().enumerate() {
        let Some(name) = name_of(c)? else {
            continue;
        };
        out.push(Person {
            kind: "creator",
            name: name.to_string(),
            role: None,
            order: i as i64,
            tmdb_person_id: id_of(c)?,
            photo: photo_of(c)?,
            gender: gender_of(c.get("gender"))?,
        });
    }
    Some(out)
}

// ── the detail page's fields ───────────────────────────────────────────────────

/// A text field read with `String(x || "").trim()`.
fn trimmed(v: &Value) -> Option<String> {
    Some(crate::settings::js_trim(text(v)?.unwrap_or("")).to_string())
}

/// tmdb.ts ageRatingOf.
fn age_rating_of(detail: &Value, movie: bool) -> Option<Option<String>> {
    if movie {
        let results = list(get(get(detail, "release_dates"), "results"))?;
        for country in CERT_COUNTRIES {
            let mut found = None;
            for r in results {
                if r.is_null() {
                    return odd();
                }
                if matches!(get(r, "iso_3166_1"), Value::String(c) if c == country) {
                    found = Some(r);
                    break;
                }
            }
            let Some(rel) = found else {
                continue;
            };
            let mut certs = Vec::new();
            for d in list(get(rel, "release_dates"))? {
                if d.is_null() {
                    return odd();
                }
                certs.push(trimmed(get(d, "certification"))?);
            }
            if let Some(cert) = certs.into_iter().find(|c| !c.is_empty()) {
                return Some(Some(cert));
            }
        }
        return Some(None);
    }
    let results = list(get(get(detail, "content_ratings"), "results"))?;
    for country in CERT_COUNTRIES {
        for x in results {
            if x.is_null() {
                return odd();
            }
            if !matches!(get(x, "iso_3166_1"), Value::String(c) if c == country) {
                continue;
            }
            let rating = trimmed(get(x, "rating"))?;
            if !rating.is_empty() {
                return Some(Some(rating));
            }
        }
    }
    Some(None)
}

/// tmdb.ts logoOf: the title's logo, English first, then PNG, then the best voted.
fn logo_of(detail: &Value) -> Option<Option<String>> {
    let logos = list(get(get(detail, "images"), "logos"))?;
    let pick = if logos.len() < 2 {
        logos.first().unwrap_or(&NULL)
    } else {
        let mut keys = Vec::with_capacity(logos.len());
        for l in logos {
            let Value::String(path) = get(l, "file_path") else {
                // `Number(undefined)` is NaN: the comparator is no order, and the result
                // depends on how the sort goes about it.
                return odd();
            };
            let vote = match get(l, "vote_average") {
                Value::Null => 0.0,
                Value::Number(n) => n.as_f64()?,
                _ => return odd(),
            };
            let english = matches!(get(l, "iso_639_1"), Value::String(s) if s == "en");
            keys.push((english, path.ends_with(".png"), vote));
        }
        let mut best = 0;
        for (i, k) in keys.iter().enumerate().skip(1) {
            let b = keys[best];
            let better = (k.0, k.1) > (b.0, b.1) || ((k.0, k.1) == (b.0, b.1) && k.2 > b.2);
            if better {
                best = i;
            }
        }
        &logos[best]
    };
    Some(text_or_none(get(pick, "file_path"))?.map(|p| format!("{IMG_BASE}/original{p}")))
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

/// The names of a list of objects, empty and missing ones left out (`map(x => x?.name).filter(Boolean)`).
fn names_of(items: &[Value]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for x in items {
        if let Some(name) = name_of(x)? {
            out.push(name.to_string());
        }
    }
    Some(out)
}

/// tmdb.ts detailsOf.
fn details_of(detail: &Value, movie: bool) -> Option<Details> {
    let runtime = if movie {
        get(detail, "runtime")
    } else {
        let first = list(get(detail, "episode_run_time"))?
            .first()
            .unwrap_or(&NULL);
        if first.is_null() {
            get(get(detail, "last_episode_to_air"), "runtime")
        } else {
            first
        }
    };
    let runtime = to_number(runtime)?;
    let mut studios = names_of(list(get(
        detail,
        if movie {
            "production_companies"
        } else {
            "networks"
        },
    ))?)?;
    studios.truncate(4);
    let premiered = match get(
        detail,
        if movie {
            "release_date"
        } else {
            "first_air_date"
        },
    ) {
        Value::Null => None,
        Value::String(s) => is_date(s).then(|| s.clone()),
        _ => return odd(),
    };
    Some(Details {
        tagline: Some(trimmed(get(detail, "tagline"))?).filter(|t| !t.is_empty()),
        age_rating: age_rating_of(detail, movie)?,
        runtime: (runtime > 0.0).then_some(runtime),
        studios,
        collection: if movie {
            text_or_none(get(get(detail, "belongs_to_collection"), "name"))?.map(String::from)
        } else {
            None
        },
        original_title: text_or_none(get(
            detail,
            if movie {
                "original_title"
            } else {
                "original_name"
            },
        ))?
        .map(String::from),
        premiered,
        logo: logo_of(detail)?,
        people: people_of(detail, movie)?,
    })
}

// ── the title ──────────────────────────────────────────────────────────────────

/// `(x || 0)` of a number field.
fn number_or_zero(v: &Value) -> Option<f64> {
    match v {
        Value::Null => Some(0.0),
        Value::Number(n) => n.as_f64(),
        _ => odd(),
    }
}

/// tmdb.ts pickBestBackdrop: the widest backdrop, then the best voted; (path, is HD).
fn best_backdrop(detail: &Value) -> Option<(Option<String>, bool)> {
    let candidates = list(get(get(detail, "images"), "backdrops"))?;
    if candidates.is_empty() {
        // TMDB's own pick, of unknown size: never HD.
        let path = text_or_none(get(detail, "backdrop_path"))?;
        return Some((path.map(String::from), false));
    }
    let mut keys = Vec::with_capacity(candidates.len());
    for c in candidates {
        if !c.is_object() {
            return odd();
        }
        keys.push((
            number_or_zero(get(c, "width"))?,
            number_or_zero(get(c, "vote_average"))?,
        ));
    }
    let mut best = 0;
    for (i, k) in keys.iter().enumerate().skip(1) {
        let b = keys[best];
        if k.0 > b.0 || (k.0 == b.0 && k.1 > b.1) {
            best = i;
        }
    }
    let path = text_or_none(get(&candidates[best], "file_path"))?;
    Some((path.map(String::from), keys[best].0 >= MIN_BACKDROP_WIDTH))
}

/// tmdb.ts extractCredits: (the first eight cast names, the director).
fn credits_of(detail: &Value) -> Option<(Option<String>, Option<String>)> {
    let data = get(detail, "credits");
    match data {
        Value::Null => return Some((None, None)),
        Value::Object(_) => {}
        _ => return odd(),
    }
    let mut names = Vec::new();
    for c in list(get(data, "cast"))?.iter().take(8) {
        if c.is_null() {
            return odd();
        }
        if let Some(name) = name_of(c)? {
            names.push(name);
        }
    }
    let cast = (!names.is_empty()).then(|| names.join(", "));
    let mut director = None;
    for c in list(get(data, "crew"))? {
        if c.is_null() {
            return odd();
        }
        if matches!(get(c, "job"), Value::String(j) if j == "Director") {
            director = text_or_none(get(c, "name"))?.map(String::from);
            break;
        }
    }
    Some((cast, director))
}

/// tmdb.ts extractTrailerKey: the official YouTube trailer, else the first.
fn trailer_of(detail: &Value) -> Option<Option<String>> {
    let mut first = None;
    let mut official = None;
    for v in list(get(get(detail, "videos"), "results"))? {
        if v.is_null() {
            return odd();
        }
        let is_trailer = matches!(get(v, "site"), Value::String(s) if s == "YouTube")
            && matches!(get(v, "type"), Value::String(t) if t == "Trailer");
        if !is_trailer {
            continue;
        }
        first = first.or(Some(v));
        if official.is_none() && truthy(get(v, "official")) {
            official = Some(v);
        }
    }
    let Some(best) = official.or(first) else {
        return Some(None);
    };
    Some(text_or_none(get(best, "key"))?.map(String::from))
}

fn is_imdb_id(s: &str) -> bool {
    s.strip_prefix("tt")
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

/// tmdb.ts buildMeta: our fields from TMDB's details of a movie (`movie`) or a series. None: left
/// to Node.
pub fn build_meta(detail: &Value, movie: bool) -> Option<Meta> {
    if !detail.is_object() {
        return odd();
    }
    let (cast, mut director) = credits_of(detail)?;
    let created_by = list(get(detail, "created_by"))?;
    if !movie {
        // A series has creators, rarely a "Director" credit.
        let mut creators = Vec::new();
        for c in created_by {
            if let Some(name) = name_of(c)? {
                creators.push(name);
            }
        }
        if !creators.is_empty() {
            director = Some(creators.join(", "));
        }
    }
    let trailer_key = trailer_of(detail)?;
    let mut genres = Vec::new();
    for g in list(get(detail, "genres"))? {
        if g.is_null() {
            return odd();
        }
        if let Some(name) = name_of(g)? {
            genres.push(name.to_string());
        }
    }
    let (backdrop_path, hd) = best_backdrop(detail)?;
    let mut countries = Vec::new();
    if movie {
        for c in list(get(detail, "production_countries"))? {
            if c.is_null() {
                return odd();
            }
            if let Some(name) = name_of(c)? {
                countries.push(name.to_string());
            }
        }
    } else {
        for code in list(get(detail, "origin_country"))? {
            if !truthy(code) {
                continue;
            }
            let Value::String(code) = code else {
                return odd();
            };
            countries.push(country_label(code)?);
        }
    }
    let release = text_or_none(get(
        detail,
        if movie {
            "release_date"
        } else {
            "first_air_date"
        },
    ))?;
    let release_year = match release {
        Some(date) => Some(first_four_units(date)?),
        None => None,
    };
    let count = match get(detail, "vote_count") {
        Value::Null => 0,
        Value::Number(n) => n.as_i64().or_else(odd)?,
        _ => return odd(),
    };
    let average = number_or_zero(get(detail, "vote_average"))?;
    let rating = (count > 0 && average > 0.0).then(|| (average * 10.0).round() / 10.0);
    let imdb_id = [
        get(detail, "imdb_id"),
        get(get(detail, "external_ids"), "imdb_id"),
    ]
    .into_iter()
    .find_map(|v| match v {
        Value::String(s) if is_imdb_id(s) => Some(s.clone()),
        _ => None,
    });
    let tmdb_id = match get(detail, "id") {
        Value::Number(n) => n.as_i64().or_else(odd)?,
        _ => return odd(),
    };
    let keywords = get(detail, "keywords");
    let mut keyword_ids = Vec::new();
    for k in list(get(keywords, if movie { "keywords" } else { "results" }))? {
        if k.is_null() {
            return odd();
        }
        if let Value::Number(n) = get(k, "id") {
            keyword_ids.push(n.as_i64().or_else(odd)?);
        }
    }
    let poster = text_or_none(get(detail, "poster_path"))?.map(|p| format!("{IMG_BASE}/w500{p}"));
    let backdrop = backdrop_path.map(|p| format!("{IMG_BASE}/original{p}"));
    Some(Meta {
        poster,
        backdrop_hd: if hd { backdrop.clone() } else { None },
        backdrop,
        overview: text_or_none(get(detail, "overview"))?.map(String::from),
        cast,
        director,
        trailer_key,
        tmdb_id,
        genres,
        original_language: text_or_none(get(detail, "original_language"))?.map(String::from),
        countries,
        keyword_ids,
        release_year,
        rating,
        rating_count: (count > 0).then_some(count),
        imdb_id,
        details: details_of(detail, movie)?,
    })
}

// ── a person, a show's seasons ─────────────────────────────────────────────────

/// tmdb.ts TmdbPerson.
#[derive(Clone, Debug, PartialEq)]
pub struct TmdbPerson {
    pub name: Option<String>,
    pub biography: Option<String>,
    pub known_for: Option<String>,
    pub birthday: Option<String>,
    pub deathday: Option<String>,
    pub place_of_birth: Option<String>,
    pub photo: Option<String>,
    pub gender: Option<i64>,
}

impl TmdbPerson {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name, "biography": self.biography, "knownFor": self.known_for,
            "birthday": self.birthday, "deathday": self.deathday,
            "placeOfBirth": self.place_of_birth, "photo": self.photo, "gender": self.gender,
        })
    }
}

/// tmdb.ts fetchPerson's reading of TMDB's answer; the inner None is Node's null.
pub fn person_of(data: &Value) -> Option<Option<TmdbPerson>> {
    if !truthy(get(data, "id")) {
        return Some(None);
    }
    let field = |key: &str| -> Option<Option<String>> {
        Some(text_or_none(get(data, key))?.map(String::from))
    };
    Some(Some(TmdbPerson {
        name: field("name")?,
        biography: Some(trimmed(get(data, "biography"))?).filter(|b| !b.is_empty()),
        known_for: field("known_for_department")?,
        birthday: field("birthday")?,
        deathday: field("deathday")?,
        place_of_birth: field("place_of_birth")?,
        photo: field("profile_path")?.map(|p| format!("{IMG_BASE}/w185{p}")),
        gender: gender_of(data.get("gender"))?,
    }))
}

/// tmdb.ts fetchTvSeasonCount's reading of TMDB's answer: how many seasons it lists.
pub fn season_count_of(data: &Value) -> Option<Option<i64>> {
    let n = to_number(get(data, "number_of_seasons"))?;
    Some((n.fract() == 0.0 && n > 0.0 && n < 9e15).then_some(n as i64))
}

// ── what is stored for a title ─────────────────────────────────────────────────

/// themes.ts THEME_KEYWORDS, in its order.
const THEMES: &[(&str, &[i64])] = &[
    ("Heist", &[10051, 173772]),
    ("Underdog", &[9717, 179352]),
    ("True Story", &[9672]),
    ("Feel-Good", &[158718, 9840]),
    ("Revenge", &[9748]),
    ("Coming-of-Age", &[179431, 10683]),
    ("Time Travel", &[4565]),
    ("Survival", &[10091]),
];

/// themes.ts themesForKeywordIds.
pub fn themes_for_keyword_ids(ids: &[i64]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        for (theme, keywords) in THEMES {
            if keywords.contains(id) && !out.iter().any(|t| t == theme) {
                out.push((*theme).to_string());
            }
        }
    }
    out
}

/// metaEnrichment.ts UNCATEGORIZED_GENRE.
pub const UNCATEGORIZED_GENRE: &str = "Uncategorized";

/// metaEnrichment.ts Resolved: what is stored for a title.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub backdrop_hd: Option<String>,
    pub year: String,
    pub original_language: Option<String>,
    pub tmdb_id: Option<i64>,
    /// "tmdb", "provider" or "none".
    pub source: &'static str,
    pub genres: Vec<String>,
    pub countries: Vec<String>,
    pub themes: Vec<String>,
    pub cast: Option<String>,
    pub director: Option<String>,
    pub overview: Option<String>,
    pub rating: Option<f64>,
    pub rating_count: Option<i64>,
    pub imdb_id: Option<String>,
    pub trailer_key: Option<String>,
    pub details: Option<Details>,
}

/// The pure part of metaEnrichment.ts resolveMeta: `meta` is TMDB's answer for the title (None:
/// TMDB has none), the rest what the portal says.
pub fn resolve(
    meta: Option<&Meta>,
    year: &str,
    fallback_genres: &[String],
    fallback_countries: &[String],
    fallback_poster: Option<&str>,
    fallback_overview: Option<&str>,
) -> Resolved {
    let fallback_tags = || {
        if fallback_genres.is_empty() {
            Vec::new()
        } else {
            vec![UNCATEGORIZED_GENRE.to_string()]
        }
    };
    let Some(m) = meta else {
        let any = !fallback_genres.is_empty() || !fallback_countries.is_empty();
        return Resolved {
            poster: fallback_poster.map(String::from),
            backdrop: None,
            backdrop_hd: None,
            year: year.to_string(),
            original_language: None,
            tmdb_id: None,
            source: if any { "provider" } else { "none" },
            genres: fallback_tags(),
            countries: fallback_countries.to_vec(),
            themes: Vec::new(),
            cast: None,
            director: None,
            overview: fallback_overview.map(String::from),
            rating: None,
            rating_count: None,
            imdb_id: None,
            trailer_key: None,
            details: None,
        };
    };
    Resolved {
        poster: m
            .poster
            .clone()
            .or_else(|| fallback_poster.map(String::from)),
        backdrop: m.backdrop.clone(),
        backdrop_hd: m.backdrop_hd.clone(),
        year: m
            .release_year
            .clone()
            .filter(|y| !y.is_empty())
            .unwrap_or_else(|| year.to_string()),
        original_language: m.original_language.clone(),
        tmdb_id: Some(m.tmdb_id),
        source: "tmdb",
        genres: if m.genres.is_empty() {
            fallback_tags()
        } else {
            m.genres.clone()
        },
        countries: if m.countries.is_empty() {
            fallback_countries.to_vec()
        } else {
            m.countries.clone()
        },
        themes: themes_for_keyword_ids(&m.keyword_ids),
        cast: m.cast.clone(),
        director: m.director.clone(),
        overview: m
            .overview
            .clone()
            .or_else(|| fallback_overview.map(String::from)),
        rating: m.rating,
        rating_count: m.rating_count,
        imdb_id: m.imdb_id.clone(),
        trailer_key: m.trailer_key.clone(),
        details: Some(m.details.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::match_rules::recorded;

    #[test]
    fn titles_are_built_as_node_builds_them() {
        let all = recorded();
        let (mut answered, mut left) = (0, 0);
        for case in all["metas"].as_array().expect("metas") {
            let movie = case["movie"].as_bool().expect("movie");
            let got = build_meta(&case["detail"], movie);
            if case["threw"].as_bool() == Some(true) {
                assert!(got.is_none(), "Node threw: {case}");
                left += 1;
                continue;
            }
            match got {
                None => left += 1,
                Some(meta) => {
                    assert_eq!(meta.to_json(), case["meta"], "{}", case["detail"]);
                    answered += 1;
                }
            }
        }
        // The first 24 are plain answers; the rest have fields of other types or none.
        assert!(answered >= 24, "only {answered} titles checked");
        eprintln!("{answered} titles answered, {left} left to Node");
    }

    #[test]
    fn region_names_are_the_names_node_gives() {
        let all = recorded();
        let cases = all["countries"].as_array().expect("countries");
        for case in cases {
            let code = case[0].as_str().expect("code");
            let got = country_label(code);
            if code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()) {
                assert_eq!(got.as_deref(), case[1].as_str(), "{code:?}");
            } else {
                assert!(got.is_none(), "{code:?}");
            }
        }
        assert!(cases.len() > 300, "only {} codes", cases.len());
    }

    #[test]
    fn genders_people_and_seasons_are_read_as_node_reads_them() {
        let all = recorded();
        let mut genders = 0;
        for case in all["genders"].as_array().expect("genders") {
            let given = case["has"].as_bool().expect("has").then_some(&case["v"]);
            let got = gender_of(given);
            if case["odd"].as_bool() == Some(true) {
                assert!(got.is_none(), "{case}");
                continue;
            }
            assert_eq!(got, Some(case["out"].as_i64()), "{case}");
            genders += 1;
        }
        assert!(genders > 15, "only {genders} genders");
        for case in all["persons"].as_array().expect("persons") {
            let Some(got) = person_of(&case[0]) else {
                // Left to Node, rightly: only a name that is not text (Node keeps it as it is).
                let name = &case[0]["name"];
                assert!(
                    !name.is_null() && !name.is_string(),
                    "person {} left to Node",
                    case[0]
                );
                continue;
            };
            let want = (!case[1].is_null()).then(|| case[1].clone());
            assert_eq!(got.map(|p| p.to_json()), want, "person {}", case[0]);
        }
        for case in all["seasons"].as_array().expect("seasons") {
            assert_eq!(
                season_count_of(&case[0]),
                Some(case[1].as_i64()),
                "{}",
                case[0]
            );
        }
    }

    #[test]
    fn what_is_stored_follows_what_node_stores() {
        let all = recorded();
        let sorted = |v: &Value| -> Vec<String> {
            let mut out: Vec<String> = v
                .as_array()
                .expect("list")
                .iter()
                .map(|s| s.as_str().expect("text").to_string())
                .collect();
            out.sort();
            out.dedup();
            out
        };
        let set = |mut v: Vec<String>| {
            v.sort();
            v.dedup();
            v
        };
        let metas = all["metas"].as_array().expect("metas");
        let mut checked = 0;
        for case in all["resolved"].as_array().expect("resolved") {
            let source = &metas[case["meta"].as_u64().expect("index") as usize];
            let meta = build_meta(&source["detail"], source["movie"].as_bool().expect("movie"))
                .expect("a plain title");
            let got = resolve(
                Some(&meta),
                case["year"].as_str().expect("year"),
                &[],
                &[],
                None,
                None,
            );
            let want = &case["resolved"];
            assert_eq!(got.year, want["year"].as_str().expect("year"), "{case}");
            assert_eq!(set(got.genres), sorted(&want["genres"]), "{case}");
            assert_eq!(set(got.countries), sorted(&want["countries"]), "{case}");
            assert_eq!(set(got.themes), sorted(&want["themes"]), "{case}");
            assert_eq!(got.poster.as_deref(), want["poster"].as_str(), "{case}");
            assert_eq!(got.overview.as_deref(), want["overview"].as_str(), "{case}");
            assert_eq!(
                got.source,
                want["source"].as_str().expect("source"),
                "{case}"
            );
            assert_eq!(got.tmdb_id, want["tmdbId"].as_i64(), "{case}");
            checked += 1;
        }
        for case in all["unmatched"].as_array().expect("unmatched") {
            let got = resolve(
                None,
                case["year"].as_str().expect("year"),
                &[],
                &[],
                None,
                None,
            );
            let want = &case["resolved"];
            assert_eq!(got.year, want["year"].as_str().expect("year"), "{case}");
            assert_eq!(
                got.source,
                want["source"].as_str().expect("source"),
                "{case}"
            );
            assert_eq!(got.poster.as_deref(), want["poster"].as_str(), "{case}");
            assert_eq!(got.overview.as_deref(), want["overview"].as_str(), "{case}");
            assert!(got.genres.is_empty() && got.countries.is_empty() && got.themes.is_empty());
            checked += 1;
        }
        assert!(checked > 20, "only {checked} resolved");
    }

    /// What the portal says stands in where TMDB has nothing. Written from resolveMeta (src/content/
    /// metaEnrichment.ts), which Node does not export: not recorded.
    #[test]
    fn the_portals_words_stand_in_where_tmdb_has_none() {
        let words = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
        let bare = build_meta(&json!({"id": 1, "title": "x"}), true).expect("a bare title");
        let got = resolve(
            Some(&bare),
            "2001",
            &words(&["Action"]),
            &words(&["India"]),
            Some("p.jpg"),
            Some("plot"),
        );
        assert_eq!(got.genres, words(&[UNCATEGORIZED_GENRE]));
        assert_eq!(got.countries, words(&["India"]));
        assert_eq!(got.year, "2001");
        assert_eq!(got.poster.as_deref(), Some("p.jpg"));
        assert_eq!(got.overview.as_deref(), Some("plot"));
        assert_eq!(got.source, "tmdb");
        let none = resolve(
            None,
            "2001",
            &words(&["Action", "Drama"]),
            &[],
            Some("p.jpg"),
            None,
        );
        assert_eq!(
            (none.source, none.genres),
            ("provider", words(&[UNCATEGORIZED_GENRE]))
        );
        let only_countries = resolve(None, "", &[], &words(&["India"]), None, Some("plot"));
        assert_eq!(only_countries.source, "provider");
        assert!(only_countries.genres.is_empty());
        assert_eq!(resolve(None, "", &[], &[], None, None).source, "none");
    }
}
