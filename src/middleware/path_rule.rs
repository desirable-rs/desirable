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

  pub(crate) fn matches(&self, path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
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
  source: String,
  pattern: Pattern,
  value: T,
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
      source: pattern.to_string(),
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
    let mut best: Option<((bool, usize), &Rule<T>)> = None;
    for rule in &self.rules {
      if !rule.pattern.matches(path) {
        continue;
      }
      let rank = rule.pattern.rank();
      if best.is_none_or(|(best_rank, _)| rank >= best_rank) {
        best = Some((rank, rule));
      }
    }
    best.map(|(_, rule)| (rule.source.as_str(), rule.value))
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
}
