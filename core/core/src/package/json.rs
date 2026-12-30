//! The JSON conventions of a project package, as the Mac app's `Codable` types write them:
//! camelCase keys sorted alphabetically, upper-case UUIDs, ISO-8601 dates to the second, points
//! and sizes as `[x, y]`, rects as `[[x, y], [w, h]]`, and enum payloads as
//! `{"case": {"_0": value}}`.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::geometry::{Point, Rect, Size};

/// Pretty-printed JSON with every object's keys sorted.
pub fn to_vec<T: Serialize>(value: &T) -> serde_json::Result<Vec<u8>> {
    let mut value = serde_json::to_value(value)?;
    sort_keys(&mut value);
    serde_json::to_vec_pretty(&value)
}

fn sort_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, mut v) in entries {
                sort_keys(&mut v);
                map.insert(key, v);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Dates

/// A point in time, in whole seconds since the Unix epoch (UTC). Written as
/// `2026-10-15T16:23:38Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub i64);

impl Timestamp {
    /// The current time.
    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Timestamp(i64::try_from(secs).unwrap_or(i64::MAX))
    }

    /// `YYYY-MM-DDTHH:MM:SSZ`.
    pub fn to_iso8601(self) -> String {
        let (days, secs) = (self.0.div_euclid(86_400), self.0.rem_euclid(86_400));
        let (y, m, d) = civil_from_days(days);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
            secs / 3600,
            secs / 60 % 60,
            secs % 60
        )
    }

    /// Parses `YYYY-MM-DDTHH:MM:SS`, optional fractional seconds (dropped), then `Z` or an
    /// offset `±HH:MM` / `±HHMM`.
    pub fn parse_iso8601(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
            return None;
        }
        if b[13] != b':' || b[16] != b':' {
            return None;
        }
        let (y, mo, d) = (digits(&s[0..4])?, digits(&s[5..7])?, digits(&s[8..10])?);
        let (h, mi, se) = (
            digits(&s[11..13])?,
            digits(&s[14..16])?,
            digits(&s[17..19])?,
        );
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
            return None;
        }
        let mut rest = &s[19..];
        if let Some(fraction) = rest.strip_prefix('.') {
            let n = fraction.bytes().take_while(u8::is_ascii_digit).count();
            if n == 0 {
                return None;
            }
            rest = &fraction[n..];
        }
        let offset = match rest {
            "Z" => 0,
            _ => {
                let sign = match rest.as_bytes().first()? {
                    b'+' => 1,
                    b'-' => -1,
                    _ => return None,
                };
                let hm = rest[1..].replace(':', "");
                if hm.len() != 4 {
                    return None;
                }
                sign * (digits(&hm[0..2])? * 3600 + digits(&hm[2..4])? * 60)
            }
        };
        let days = days_from_civil(y, mo, d);
        Some(Timestamp(days * 86_400 + h * 3600 + mi * 60 + se - offset))
    }
}

fn digits(s: &str) -> Option<i64> {
    (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_iso8601())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Timestamp::parse_iso8601(&s).ok_or_else(|| D::Error::custom(format!("bad date {s:?}")))
    }
}

// ---------------------------------------------------------------------------------------------
// UUIDs

/// `#[serde(with = "uuid_upper")]`: UUIDs written in upper case, read in either case.
pub mod uuid_upper {
    use super::*;

    pub fn serialize<S: Serializer>(id: &Uuid, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(id.hyphenated().encode_upper(&mut Uuid::encode_buffer()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
        let s = String::deserialize(d)?;
        Uuid::parse_str(&s).map_err(D::Error::custom)
    }
}

// ---------------------------------------------------------------------------------------------
// Geometry: CGPoint, CGSize and CGRect

impl Serialize for Point {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        [self.x, self.y].serialize(s)
    }
}

impl<'de> Deserialize<'de> for Point {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let [x, y] = <[f64; 2]>::deserialize(d)?;
        Ok(Point::new(x, y))
    }
}

impl Serialize for Size {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        [self.w, self.h].serialize(s)
    }
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let [w, h] = <[f64; 2]>::deserialize(d)?;
        Ok(Size::new(w, h))
    }
}

impl Serialize for Rect {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        [[self.x, self.y], [self.w, self.h]].serialize(s)
    }
}

impl<'de> Deserialize<'de> for Rect {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let [[x, y], [w, h]] = <[[f64; 2]; 2]>::deserialize(d)?;
        Ok(Rect::new(x, y, w, h))
    }
}

// ---------------------------------------------------------------------------------------------
// Enum payloads

/// `{"name": {...}}`: the single case of a Swift enum with associated values.
pub fn enum_case<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<(String, Map<String, Value>), D::Error> {
    let map = Map::deserialize(d)?;
    let mut entries = map.into_iter();
    match (entries.next(), entries.next()) {
        (Some((name, Value::Object(payload))), None) => Ok((name, payload)),
        _ => Err(D::Error::custom("expected one enum case")),
    }
}

/// Writes `{"name": payload}`.
pub fn write_case<S: Serializer>(s: S, name: &str, payload: Value) -> Result<S::Ok, S::Error> {
    let mut map = Map::new();
    map.insert(name.to_string(), payload);
    map.serialize(s)
}

/// `{"_0": value}`, the payload of a case with one unlabelled value.
pub fn unlabelled<T: Serialize, E: serde::ser::Error>(value: &T) -> Result<Value, E> {
    let mut map = Map::new();
    map.insert("_0".into(), serde_json::to_value(value).map_err(E::custom)?);
    Ok(Value::Object(map))
}

/// A payload field, required.
pub fn payload<T: DeserializeOwned, E: serde::de::Error>(
    payload: &Map<String, Value>,
    key: &str,
) -> Result<T, E> {
    let v = payload
        .get(key)
        .ok_or_else(|| E::custom(format!("missing {key}")))?;
    T::deserialize(v).map_err(E::custom)
}

// ---------------------------------------------------------------------------------------------
// Lenient objects

/// The fields of a JSON object, read the way the Mac app reads styles: a field that is missing
/// or of the wrong type keeps its default instead of failing the whole object.
pub struct Fields(Map<String, Value>);

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Map::deserialize(d).map(Fields)
    }
}

impl Fields {
    /// The field as a `T`, if present and well-formed.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        T::deserialize(self.0.get(key)?).ok()
    }

    /// Overwrites `target` with the field, if present and well-formed.
    pub fn set<T: DeserializeOwned>(&self, key: &str, target: &mut T) {
        if let Some(v) = self.get(key) {
            *target = v;
        }
    }
}

/// Implements `Deserialize` for a style struct with [`Fields`]: start from `Default`, overwrite
/// each listed field that reads cleanly, then run the optional fix-up for older files.
macro_rules! lenient {
    ($ty:ty { $($field:ident: $key:literal),* $(,)? } $(, |$v:ident, $f:ident| $fix:block)?) => {
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let fields =
                    <$crate::package::json::Fields as serde::Deserialize>::deserialize(d)?;
                let mut value = <$ty>::default();
                $( fields.set($key, &mut value.$field); )*
                $( {
                    let $v = &mut value;
                    let $f = &fields;
                    $fix
                } )?
                Ok(value)
            }
        }
    };
}
pub(crate) use lenient;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let t = Timestamp::parse_iso8601("2026-10-15T16:23:38Z").unwrap();
        assert_eq!(t.0, 1_792_081_418);
        assert_eq!(t.to_iso8601(), "2026-10-15T16:23:38Z");
        for s in [
            "1970-01-01T00:00:00Z",
            "2000-02-29T23:59:59Z",
            "1969-12-31T23:59:59Z",
        ] {
            assert_eq!(Timestamp::parse_iso8601(s).unwrap().to_iso8601(), s);
        }
        assert_eq!(
            Timestamp::parse_iso8601("2026-10-15T21:53:38.250+05:30"),
            Some(t)
        );
        for bad in [
            "2026-10-15",
            "2026-13-15T16:23:38Z",
            "2026-10-15T16:23:38",
            "2026-10-15T16:23:38.Z",
        ] {
            assert_eq!(Timestamp::parse_iso8601(bad), None, "{bad}");
        }
    }

    #[test]
    fn geometry_as_arrays() {
        let r = Rect::new(0.0, 33.0, 1470.0, 862.0);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            "[[0.0,33.0],[1470.0,862.0]]"
        );
        assert_eq!(
            serde_json::from_str::<Rect>("[[0,33],[1470,862]]").unwrap(),
            r
        );
        assert_eq!(
            serde_json::from_str::<Point>("[1, 0.5]").unwrap(),
            Point::new(1.0, 0.5)
        );
    }

    #[test]
    fn uuids_upper_case() {
        #[derive(Serialize, Deserialize)]
        struct W(#[serde(with = "uuid_upper")] Uuid);
        let w: W = serde_json::from_str("\"b301ca4c-ac3b-4bea-98d0-5a27a831cd24\"").unwrap();
        assert_eq!(
            serde_json::to_string(&w).unwrap(),
            "\"B301CA4C-AC3B-4BEA-98D0-5A27A831CD24\""
        );
    }

    #[test]
    fn sorted_pretty_output() {
        let v = serde_json::json!({"b": 1, "a": {"d": 2, "c": 3}});
        let text = String::from_utf8(to_vec(&v).unwrap()).unwrap();
        assert!(text.find("\"a\"").unwrap() < text.find("\"b\"").unwrap());
        assert!(text.find("\"c\"").unwrap() < text.find("\"d\"").unwrap());
    }
}
