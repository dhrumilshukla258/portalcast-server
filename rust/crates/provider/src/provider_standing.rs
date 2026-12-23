//! What a provider says of the account itself, for the owner's notices: when it ends, and that it is not taken.
//! Nothing is asked for this but an Xtream provider's account page, once a day (rust/src/notices.rs); a portal says it
//! with each renewal of its session.

use crate::provider_json::plain_text;
use crate::time::parse_sequelize_date;
use portalcast_base::local_time::Zone;
use serde_json::Value;

/// So many refused sign-ins in a row are no accident.
pub const REFUSALS: u32 = 3;

/// When an account ends, as the provider says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// A day in words, counted from 1970: that day, wherever the server is.
    Day(i64),
    /// A moment, in milliseconds since 1970: its day is the server's.
    At(u64),
}

/// The day of a moment where the server is, counted from 1970.
pub fn day_at(ms: u64, zone: &Zone) -> i64 {
    let seconds = i64::try_from(ms / 1000).unwrap_or(0);
    (seconds + zone.offset(seconds)).div_euclid(24 * 3600)
}

impl End {
    pub fn day(self, zone: &Zone) -> i64 {
        match self {
            End::Day(day) => day,
            End::At(ms) => day_at(ms, zone),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// `Some(None)`: it was asked and named none. None: not heard yet.
    pub ends: Option<Option<End>>,
    /// `refused` or `blocked`; None: nothing is known against it.
    pub refused: Option<&'static str>,
}

impl Standing {
    /// From what Node was told by a provider it asks itself (src/services/ownerNotices.ts): `{ends, status, refusals,
    /// isBlocked}`, `ends` and `status` as the provider wrote them.
    pub fn told(provider: &Value) -> Standing {
        let status = provider["status"].as_str().is_some_and(is_barred);
        let is_blocked = provider["isBlocked"] == true || status;
        let refusals = provider["refusals"].as_u64().unwrap_or(0);
        let refused = (refusals >= u64::from(REFUSALS)).then_some("refused");
        Standing {
            ends: provider.get("ends").map(|ends| day_in(&ends.to_string())),
            refused: if is_blocked { Some("blocked") } else { refused },
        }
    }
}

/// Whether an Xtream account page's `status` says that the account is not to be used.
pub fn is_barred(status: &str) -> bool {
    status.eq_ignore_ascii_case("banned") || status.eq_ignore_ascii_case("disabled")
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// The day in a value of a provider's answer, as it stands there: `"2027-03-01 00:00:00"`, `"March 1, 2027, 12:00 am"`,
/// `"01.03.2027"`, or seconds since 1970. None: another form, or none (`"0000-00-00"`, `null`).
pub fn day_in(value: &str) -> Option<End> {
    let text = plain_text(value)?;
    let text = text.trim();
    if let (true, Ok(seconds)) = ((9..=11).contains(&text.len()), text.parse::<u64>()) {
        return seconds.checked_mul(1000).map(End::At);
    }
    let mut parts = text.split(|c: char| !c.is_ascii_alphanumeric());
    let mut part = || parts.find(|part| !part.is_empty());
    let (first, second, third) = (part()?, part()?, part()?);
    let month = |name: &str| {
        let name = name.get(..3)?.to_ascii_lowercase();
        let at = MONTHS.iter().position(|month| *month == name)?;
        Some(at as u32 + 1)
    };
    // Of "01T00" the day.
    let number = |text: &str| {
        let digits = text.split(|c: char| !c.is_ascii_digit()).next()?;
        digits.parse::<u32>().ok()
    };
    let (year, month, day) = if first.len() == 4 && number(first).is_some() {
        (first, number(second)?, number(third)?)
    } else if let Some(month) = month(first) {
        (third, month, number(second)?)
    } else if text.contains('.') {
        (third, number(second)?, number(first)?)
    } else {
        // 03/01/2027 is two days.
        return None;
    };
    let year = number(year).filter(|year| (2000..10_000).contains(year))?;
    let midnight = format!("{year:04}-{month:02}-{day:02} 00:00:00.000 +00:00");
    let day = parse_sequelize_date(&midnight)? / (24 * 3_600_000);
    i64::try_from(day).ok().map(End::Day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_read_as_providers_write_them() {
        let march = End::Day(20_878);
        let moment = End::At(1_803_859_200_000);
        for (value, want) in [
            (r#""2027-03-01 00:00:00""#, Some(march)),
            (r#""2027-03-01""#, Some(march)),
            (r#""2027-03-01T00:00:00Z""#, Some(march)),
            (r#""March 1, 2027, 12:00 am""#, Some(march)),
            (r#""01.03.2027""#, Some(march)),
            ("1803859200", Some(moment)),
            (r#""1803859200""#, Some(moment)),
            (r#""03/01/2027""#, None),
            (r#""0000-00-00 00:00:00""#, None),
            (r#""2027-02-30""#, None),
            (r#""Unlimited""#, None),
            (r#""no end in sight""#, None),
            (r#""""#, None),
            ("null", None),
            ("{}", None),
        ] {
            assert_eq!(day_in(value), want, "{value}");
        }
    }

    #[test]
    fn a_moment_has_its_day_where_the_server_is() {
        let west = Zone::from_changes(-5 * 3600, &[]);
        let midnight = End::At(1_803_859_200_000);
        assert_eq!(midnight.day(&Zone::utc()), 20_878);
        assert_eq!(midnight.day(&west), 20_877);
        // A day in words is that day everywhere.
        assert_eq!(End::Day(20_878).day(&west), 20_878);
    }

    #[test]
    fn what_node_was_told_reads_the_same() {
        let of = |told: Value| Standing::told(&told);
        assert_eq!(of(serde_json::json!({})), Standing::default());
        let said = of(serde_json::json!({ "ends": "2027-03-01", "refusals": 2 }));
        assert_eq!(said.ends, Some(Some(End::Day(20_878))));
        assert_eq!(said.refused, None);
        let said = of(serde_json::json!({ "ends": null, "refusals": 3 }));
        assert_eq!((said.ends, said.refused), (Some(None), Some("refused")));
        for blocked in [
            serde_json::json!({ "isBlocked": true, "refusals": 1 }),
            serde_json::json!({ "status": "Banned" }),
        ] {
            assert_eq!(of(blocked).refused, Some("blocked"));
        }
        assert_eq!(of(serde_json::json!({ "status": "Active" })).refused, None);
    }
}
