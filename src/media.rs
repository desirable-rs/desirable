//! Request-side selection among concrete response Content-Type values.
use std::borrow::Cow;
use std::collections::BTreeMap;

use hyper::{HeaderMap, header};

use crate::encoding::weight;

// A delimiter inside a quoted string is data, including after an escaped quote.
fn split_quoted(input: &str, delimiter: char) -> impl Iterator<Item = &str> {
  let mut quoted = false;
  let mut escaped = false;
  input.split(move |c| {
    if escaped {
      escaped = false;
    } else if quoted && c == '\\' {
      escaped = true;
    } else if c == '"' {
      quoted = !quoted;
    } else if !quoted && c == delimiter {
      return true;
    }
    false
  })
}

fn token(s: &str) -> bool {
  !s.is_empty()
    && s
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn value(s: &str) -> Option<Cow<'_, str>> {
  if token(s) {
    return Some(Cow::Borrowed(s));
  }
  let inner = s.strip_prefix('"')?.strip_suffix('"')?;
  if !inner.bytes().all(|b| b == b'\t' || (32..=126).contains(&b)) {
    return None;
  }
  let mut chars = inner.chars();
  let mut out = String::new();
  while let Some(c) = chars.next() {
    match c {
      '"' => return None,
      '\\' => out.push(chars.next()?),
      _ => out.push(c),
    }
  }
  Some(Cow::Owned(out))
}

struct Media<'a> {
  kind: &'a str,
  subtype: &'a str,
  params: BTreeMap<String, Cow<'a, str>>,
  quality: u16,
}

impl<'a> Media<'a> {
  fn parse(input: &'a str, range: bool) -> Option<Self> {
    let mut fields = split_quoted(input, ';');
    let (kind, subtype) = fields.next()?.trim().split_once('/')?;
    if !token(kind)
      || !token(subtype)
      || (kind == "*" && subtype != "*")
      || (!range && (kind.contains('*') || subtype.contains('*')))
    {
      return None;
    }
    let mut params = BTreeMap::new();
    let mut q = None;
    for field in fields.map(str::trim).filter(|s| !s.is_empty()) {
      let name = field.split_once('=').map_or(field, |(name, _)| name.trim());
      if name.eq_ignore_ascii_case("q") {
        if !range {
          return None;
        }
        q = Some(if q.is_some() {
          0
        } else {
          weight(field).unwrap_or(0)
        });
        continue;
      }
      if !token(name) {
        return None;
      }
      let v = value(field.split_once('=')?.1.trim())?;
      if params.insert(name.to_ascii_lowercase(), v).is_some() {
        return None;
      }
    }
    Some(Self {
      kind,
      subtype,
      params,
      quality: q.unwrap_or(1000),
    })
  }

  // A more specific range overrides a wildcard even at quality zero.
  fn specificity(&self, offer: &Self) -> Option<(bool, bool, usize)> {
    if (self.kind != "*" && !self.kind.eq_ignore_ascii_case(offer.kind))
      || (self.subtype != "*" && !self.subtype.eq_ignore_ascii_case(offer.subtype))
    {
      return None;
    }
    for (name, expected) in &self.params {
      let actual = offer.params.get(name)?;
      let equal = if name == "charset" {
        expected.eq_ignore_ascii_case(actual)
      } else {
        expected == actual
      };
      if !equal {
        return None;
      }
    }
    Some((self.kind != "*", self.subtype != "*", self.params.len()))
  }
}

/// Parse one concrete Content-Type with the same parameter and quoting
/// rules as a server offer. Reject ambiguous repeated fields.
pub(crate) fn content_type(headers: &HeaderMap) -> Option<(&str, &str)> {
  let mut fields = headers.get_all(header::CONTENT_TYPE).iter();
  let field = fields.next()?;
  if fields.next().is_some() {
    return None;
  }
  let media = Media::parse(field.to_str().ok()?, false)?;
  Some((media.kind, media.subtype))
}

pub(crate) fn preferred<'a>(headers: &HeaderMap, offers: &[&'a str]) -> Option<&'a str> {
  if offers.is_empty() {
    return None;
  }
  if !headers.contains_key(header::ACCEPT) {
    return offers
      .iter()
      .copied()
      .find(|o| Media::parse(o, false).is_some());
  }
  // Store the application's offers and stream the client's ranges. A long
  // Accept list should not require keeping every parsed range alive.
  let mut candidates: Vec<_> = offers
    .iter()
    .copied()
    .filter_map(|raw| Media::parse(raw, false).map(|offer| (raw, offer, None, 0u16)))
    .collect();
  if candidates.is_empty() {
    return None;
  }
  let ranges = headers
    .get_all(header::ACCEPT)
    .iter()
    .filter_map(|v| v.to_str().ok())
    .flat_map(|line| split_quoted(line, ','))
    .filter_map(|part| Media::parse(part, true));
  for range in ranges {
    for (_, offer, specificity, quality) in &mut candidates {
      let Some(rank) = range.specificity(offer) else {
        continue;
      };
      if Some(rank) > *specificity {
        *specificity = Some(rank);
        *quality = range.quality;
      } else if Some(rank) == *specificity {
        *quality = (*quality).min(range.quality);
      }
    }
  }
  let mut best = None;
  let mut high = 0;
  for (raw, _, _, quality) in candidates {
    if quality > high {
      best = Some(raw);
      high = quality;
    }
  }
  best
}

#[cfg(test)]
mod tests {
  use super::*;

  fn headers(lines: &[&str]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for line in lines {
      headers.append(header::ACCEPT, line.parse().unwrap());
    }
    headers
  }

  #[test]
  fn parameter_values_can_contain_delimiters_and_escaped_quotes() {
    let offer = r#"text/html; profile="a,b;c\"d"; charset=utf-8"#;
    let h = headers(&[r#"text/html;PROFILE="a,b;c\"d";q=1, text/plain;q=0.9"#]);
    assert_eq!(preferred(&h, &["text/plain", offer]), Some(offer));
    let h = headers(&[r#"text/html;PROFILE="A,b;c\"d""#]);
    assert_eq!(preferred(&h, &[offer]), None);
    let h = headers(&[r#"text/html;profile="unterminated"#, "text/plain"]);
    assert_eq!(preferred(&h, &[offer, "text/plain"]), Some("text/plain"));
  }

  #[test]
  fn exclusions_and_parameter_specificity_beat_general_weights() {
    let plain = "text/plain";
    let flowed = "text/plain;format=flowed";
    let h = headers(&[
      "text/*;q=0.9, text/plain;q=0.1",
      "text/plain;format=flowed;q=0.5",
    ]);
    assert_eq!(preferred(&h, &[plain, flowed]), Some(flowed));
    for q in ["0", "1.001", "0.1234", "oops", "1;q=1", ""] {
      let h = headers(&["*/*, text/plain", &format!("text/plain;q={q}")]);
      assert_eq!(preferred(&h, &[plain]), None, "{q}");
    }
    assert_eq!(
      preferred(&headers(&["text/plain;q=0.001"]), &[plain]),
      Some(plain)
    );
  }

  #[test]
  fn missing_empty_and_invalid_offers() {
    let h = HeaderMap::new();
    assert_eq!(preferred(&h, &[]), None);
    let bad = [
      "no-slash",
      "text/*",
      "*/json",
      "text/html;q=1",
      "text/plain;a=x;A=y",
    ];
    assert_eq!(preferred(&h, &bad), None);
    assert_eq!(preferred(&h, &["*/*", "text/plain"]), Some("text/plain"));
    assert_eq!(preferred(&headers(&[""]), &["text/plain"]), None);
    assert_eq!(
      preferred(
        &headers(&["application/*+json"]),
        &["application/problem+json"]
      ),
      None
    );
  }
}
