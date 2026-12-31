use std::sync::Arc;

/// Route-shaped path patterns used for per-path middleware overrides.
///
/// Syntax: literal segments match exactly, `:name` matches one non-empty
/// segment, and `*` / `*name` matches any sequence of segments (including
/// zero) anywhere in the pattern. Leading and trailing slashes are ignored.
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
  segments: Vec<Segment>,
  has_wildcard: bool,
  literal_chars: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
  Literal(String),
  Param,
  Wildcard,
}

impl Pattern {
  pub(crate) fn parse(pattern: &str) -> Self {
    let trimmed = pattern.trim();
    assert!(!trimmed.is_empty(), "path pattern must not be empty");
    let mut segments = Vec::new();
    let mut literal_chars = 0;
    let mut has_wildcard = false;
    for part in trimmed.split('/').filter(|part| !part.is_empty()) {
      if part.starts_with('*') {
        has_wildcard = true;
        segments.push(Segment::Wildcard);
      } else if let Some(name) = part.strip_prefix(':') {
        assert!(
          !name.is_empty(),
          "parameter segment needs a name in path pattern: {pattern:?}"
        );
        segments.push(Segment::Param);
      } else {
        literal_chars += part.len();
        segments.push(Segment::Literal(part.to_owned()));
      }
    }
    Self {
      segments,
      has_wildcard,
      literal_chars,
    }
  }

  pub(crate) fn matches_segments(&self, parts: &[&str]) -> bool {
    let pattern = &self.segments;
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < parts.len() {
      if pi < pattern.len() {
        match &pattern[pi] {
          Segment::Wildcard => {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
            continue;
          }
          Segment::Param => {
            pi += 1;
            ti += 1;
            continue;
          }
          Segment::Literal(literal) if literal == parts[ti] => {
            pi += 1;
            ti += 1;
            continue;
          }
          Segment::Literal(_) => {}
        }
      }
      if let Some(star_pi) = star {
        star_ti += 1;
        ti = star_ti;
        pi = star_pi + 1;
      } else {
        return false;
      }
    }
    while pi < pattern.len() && pattern[pi] == Segment::Wildcard {
      pi += 1;
    }
    pi == pattern.len()
  }

  /// Patterns without a wildcard beat patterns with one; more literal
  /// characters win among patterns of the same kind.
  pub(crate) fn rank(&self) -> (bool, usize) {
    (!self.has_wildcard, self.literal_chars)
  }
}

#[derive(Clone, Debug)]
struct Rule<T> {
  source: Arc<str>,
  pattern: Pattern,
  value: T,
}

/// Keep ordinary paths on the stack. When the inline slots fill, count
/// only the remaining parts to reserve one exact-sized spill buffer.
/// The borrowed slice cannot outlive the selection or cross a URI rewrite.
pub(crate) fn with_segments<R>(path: &str, select: impl FnOnce(&[&str]) -> R) -> R {
  let mut parts = path.split('/').filter(|part| !part.is_empty());
  let mut inline = [""; 8];
  for i in 0..inline.len() {
    let Some(part) = parts.next() else {
      return select(&inline[..i]);
    };
    inline[i] = part;
  }
  let Some(extra) = parts.next() else {
    return select(&inline);
  };
  let mut segments = Vec::with_capacity(inline.len() + 1 + parts.clone().count());
  segments.extend_from_slice(&inline);
  segments.push(extra);
  segments.extend(parts);
  select(&segments)
}

/// Ordered per-path values. The most specific matching rule wins; ties go to
/// the later rule.
#[derive(Clone, Debug)]
pub(crate) struct PathRules<T> {
  rules: Vec<Rule<T>>,
}

impl<T> Default for PathRules<T> {
  fn default() -> Self {
    Self { rules: Vec::new() }
  }
}

impl<T: Copy> PathRules<T> {
  pub(crate) fn insert(&mut self, pattern: &str, value: T) {
    self.rules.push(Rule {
      source: Arc::from(pattern),
      pattern: Pattern::parse(pattern),
      value,
    });
  }

  pub(crate) fn extend(&mut self, other: &Self) {
    self.rules.extend(other.rules.iter().cloned());
  }

  pub(crate) fn is_empty(&self) -> bool {
    self.rules.is_empty()
  }

  /// Returns a copy with `prefix` prepended to every rule pattern. An empty
  /// prefix returns a clone unchanged.
  pub(crate) fn with_prefix(&self, prefix: &str) -> Self {
    if prefix.is_empty() || self.rules.is_empty() {
      return self.clone();
    }
    let prefix = prefix.trim_end_matches('/');
    let mut out = Self::default();
    for rule in &self.rules {
      let joined = if rule.source.starts_with('/') {
        format!("{prefix}{}", rule.source)
      } else {
        format!("{prefix}/{}", rule.source)
      };
      out.insert(&joined, rule.value);
    }
    out
  }

  pub(crate) fn select(&self, path: &str) -> Option<T> {
    self.select_with_source(path).map(|(_, value)| value)
  }

  pub(crate) fn select_with_source(&self, path: &str) -> Option<(&str, T)> {
    if self.rules.is_empty() {
      return None;
    }
    with_segments(path, |parts| {
      self
        .select_segments(parts)
        .map(|(source, value)| (source.as_ref(), value))
    })
  }

  /// Return the original source so rate-limit overrides can share the
  /// registered namespace without copying or normalizing it.
  pub(crate) fn select_segments(&self, segments: &[&str]) -> Option<(&Arc<str>, T)> {
    let mut best: Option<((bool, usize), &Rule<T>)> = None;
    for rule in &self.rules {
      if !rule.pattern.matches_segments(segments) {
        continue;
      }
      let rank = rule.pattern.rank();
      if best.is_none_or(|(best_rank, _)| rank >= best_rank) {
        best = Some((rank, rule));
      }
    }
    best.map(|(_, rule)| (&rule.source, rule.value))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn matches_literals_params_and_tails() {
    let mut rules = PathRules::default();
    rules.insert("/uploads/*", 1usize);
    rules.insert("/users/:id", 2);
    rules.insert("/exact", 3);

    assert_eq!(rules.select("/uploads"), Some(1));
    assert_eq!(rules.select("/uploads/a/b"), Some(1));
    assert_eq!(rules.select("/users/42"), Some(2));
    assert_eq!(rules.select("/users/42/extra"), None);
    assert_eq!(rules.select("/exact"), Some(3));
    assert_eq!(rules.select("/exact/"), Some(3));
  }

  #[test]
  fn wildcard_may_appear_in_the_middle() {
    let mut rules = PathRules::default();
    rules.insert("/api/pay/*/notify", 1usize);
    assert_eq!(rules.select("/api/pay/alipay/notify"), Some(1));
    assert_eq!(rules.select("/api/pay/wechat/notify"), Some(1));
    assert_eq!(rules.select("/api/pay/notify"), Some(1));
    assert_eq!(rules.select("/api/pay/a/b/notify"), Some(1));
    assert_eq!(rules.select("/api/pay/alipay/other"), None);
    assert_eq!(rules.select("/api/other/notify"), None);

    let mut rules = PathRules::default();
    rules.insert("/a/*/b/*/c", 2usize);
    assert_eq!(rules.select("/a/x/b/y/c"), Some(2));
    assert_eq!(rules.select("/a/x/z/b/y/c"), Some(2));
    assert_eq!(rules.select("/a/b/c"), Some(2));
    assert_eq!(rules.select("/a/x/b/y/z"), None);
  }

  #[test]
  fn more_specific_and_later_rules_win() {
    let mut rules = PathRules::default();
    rules.insert("/uploads/*", 1usize);
    rules.insert("/uploads/private/*", 2);
    rules.insert("/uploads/private/secret", 3);
    rules.insert("/uploads/public/*", 4);
    rules.insert("/uploads/public/*", 5);

    assert_eq!(rules.select("/uploads/a"), Some(1));
    assert_eq!(rules.select("/uploads/private/a"), Some(2));
    assert_eq!(rules.select("/uploads/private/secret"), Some(3));
    assert_eq!(rules.select("/uploads/public/a"), Some(5));
    assert_eq!(rules.select("/other"), None);
  }

  #[test]
  fn splitting_once_preserves_sources_values_and_seven_zero_behavior() {
    fn legacy_matches(pattern: &[Segment], parts: &[&str]) -> bool {
      let (mut pi, mut ti) = (0usize, 0usize);
      let mut star: Option<usize> = None;
      let mut star_ti = 0usize;
      while ti < parts.len() {
        if pi < pattern.len() {
          match &pattern[pi] {
            Segment::Wildcard => {
              star = Some(pi);
              star_ti = ti;
              pi += 1;
              continue;
            }
            Segment::Param => {
              pi += 1;
              ti += 1;
              continue;
            }
            Segment::Literal(literal) if literal == parts[ti] => {
              pi += 1;
              ti += 1;
              continue;
            }
            Segment::Literal(_) => {}
          }
        }
        if let Some(star_pi) = star {
          star_ti += 1;
          ti = star_ti;
          pi = star_pi + 1;
        } else {
          return false;
        }
      }
      while pi < pattern.len() && pattern[pi] == Segment::Wildcard {
        pi += 1;
      }
      pi == pattern.len()
    }

    let sources = [
      "/",
      " /a ",
      "/a/*",
      "/a/:id",
      "a/:id",
      "/a//b/*",
      "/api/pay/*/notify",
      "/api/pay/:provider/notify",
      "/api/pay/*/other",
      "/api/支付/*/通知",
      "/api/支付/微信/通知",
      "/api/pay/:a/:b/notify",
      "/api/*/notify",
      "/api/pay/a%2Fb/notify",
      "/api/pay/a*",
      "/api/*",
    ];
    let paths = [
      "",
      "/",
      "//",
      "/a",
      "/a/",
      "/a/b",
      "/a//b///c",
      "/api/pay/notify",
      "/api/pay/alipay/notify",
      "/api/pay/a/b/notify",
      "/api//pay///alipay//notify",
      "/api/pay/alipay/other",
      "/api/pay/a%2Fb/notify",
      "/api/支付/通知",
      "/api/支付/微信/通知",
      "/api/支付/其他/other",
      "/a/x/b/y",
      "/api/pay/notify/extra",
      "/api/pay/1/2/3/4/5/notify",
      "/api/pay/1//2/3/4/5/6/notify",
      "/api/pay/1/2/3/4/5/6/7/8/9/10/支付/a%2Fb/notify",
    ];
    let mut rules = PathRules::default();
    for (index, source) in sources.iter().enumerate() {
      rules.insert(source, index);
    }
    for path in paths {
      let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
      let mut expected: Option<((bool, usize), &str, usize)> = None;
      for (index, source) in sources.iter().enumerate() {
        let pattern = Pattern::parse(source);
        if !legacy_matches(&pattern.segments, &parts) {
          continue;
        }
        let rank = pattern.rank();
        if expected.is_none_or(|(best_rank, _, _)| rank >= best_rank) {
          expected = Some((rank, source, index));
        }
      }
      let expected = expected.map(|(_, source, value)| (source, value));
      assert_eq!(rules.select_with_source(path), expected, "path: {path:?}");
      assert_eq!(
        rules.select(path),
        expected.map(|(_, value)| value),
        "path: {path:?}"
      );
    }
  }
}
