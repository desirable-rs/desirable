//! Shared Accept-Encoding preferences for dynamic and static responses.
use hyper::{HeaderMap, header};

#[derive(Default)]
pub(crate) struct Encodings {
  pub gzip: u16,
  pub br: u16,
}

impl Encodings {
  pub fn parse(headers: &HeaderMap) -> Self {
    let (mut gzip, mut br, mut star, mut identity) = (None, None, None, None);
    for field in headers.get_all(header::ACCEPT_ENCODING) {
      let Ok(field) = field.to_str() else { continue };
      for entry in field.split(',') {
        let (name, param) = entry
          .split_once(';')
          .map_or((entry, None), |(n, q)| (n, Some(q)));
        let name = name.trim();
        let slot: &mut Option<u16> = if name.eq_ignore_ascii_case("gzip") {
          &mut gzip
        } else if name.eq_ignore_ascii_case("br") {
          &mut br
        } else if name == "*" {
          &mut star
        } else if name.eq_ignore_ascii_case("identity") {
          &mut identity
        } else {
          continue;
        };
        // A repeated or malformed entry must never undo an explicit refusal.
        let q = param.map_or(1000, |p| weight(p).unwrap_or(0));
        *slot = Some(slot.map_or(q, |previous| previous.min(q)));
      }
    }
    let preference = |exact: Option<u16>| {
      exact
        .or(star)
        .filter(|q| *q >= identity.unwrap_or(0))
        .unwrap_or(0)
    };
    Self {
      gzip: preference(gzip),
      br: preference(br),
    }
  }
}

// Thousandths avoid rounding and reject exponents, signs and excess precision.
pub(crate) fn weight(param: &str) -> Option<u16> {
  let (key, value) = param.trim().split_once('=')?;
  if !key.trim().eq_ignore_ascii_case("q") {
    return None;
  }
  let value = value.trim();
  let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
  if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }
  match whole {
    "1" if fraction.bytes().all(|b| b == b'0') => Some(1000),
    "0" => Some(
      fraction
        .bytes()
        .zip([100, 10, 1])
        .map(|(b, scale)| u16::from(b - b'0') * scale)
        .sum(),
    ),
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn exact_weights() {
    for (value, expected) in [
      ("q=0.", 0),
      ("q=0.01", 10),
      ("Q=0.123", 123),
      ("q=1.000", 1000),
    ] {
      assert_eq!(weight(value), Some(expected));
    }
    for invalid in [
      "q=1.001",
      "q=0.0001",
      "q=-1",
      "q=NaN",
      "q=0.5;q=1",
      "q=.1",
      "q=0e1",
      "x=1",
    ] {
      assert_eq!(weight(invalid), None);
    }
  }

  #[test]
  fn repeated_fields_and_wildcard() {
    let mut headers = HeaderMap::new();
    for value in ["", "*;q=0.5, gzip", "GZIP;q=0"] {
      headers.append(header::ACCEPT_ENCODING, value.parse().unwrap());
    }
    let prefs = Encodings::parse(&headers);
    assert_eq!((prefs.gzip, prefs.br), (0, 500));
  }
}
