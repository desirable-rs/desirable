/// Route-shaped path patterns used for per-path middleware overrides.
///
/// Syntax: literal segments match exactly, `:name` matches one non-empty
/// segment, and a final `*` or `*name` matches the remaining path (zero or
/// more segments). Leading and trailing slashes are ignored.
#[derive(Clone, Debug)]
pub(crate) struct Pattern {
  segments: Vec<Segment>,
  tail: bool,
  literal_chars: usize,
}

#[derive(Clone, Debug)]
enum Segment {
  Literal(String),
  Param,
}

impl Pattern {
  pub(crate) fn parse(pattern: &str) -> Self {
    let trimmed = pattern.trim();
    assert!(!trimmed.is_empty(), "path pattern must not be empty");
    let parts: Vec<&str> = trimmed.split('/').filter(|part| !part.is_empty()).collect();
    let mut segments = Vec::with_capacity(parts.len());
    let mut tail = false;
    let mut literal_chars = 0;
    for (index, part) in parts.iter().enumerate() {
      if part.starts_with('*') {
        assert!(
          index + 1 == parts.len(),
          "wildcard segment must be last in path pattern: {pattern:?}"
        );
        tail = true;
      } else if let Some(name) = part.strip_prefix(':') {
        assert!(
          !name.is_empty(),
          "parameter segment needs a name in path pattern: {pattern:?}"
        );
        segments.push(Segment::Param);
      } else {
        literal_chars += part.len();
        segments.push(Segment::Literal((*part).to_owned()));
      }
    }
    Self {
      segments,
      tail,
      literal_chars,
    }
  }

  pub(crate) fn matches(&self, path: &str) -> bool {
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    for segment in &self.segments {
      let Some(value) = parts.next() else {
        return false;
      };
      if let Segment::Literal(literal) = segment
        && literal != value
      {
        return false;
      }
    }
    self.tail || parts.next().is_none()
  }

  /// Exact patterns beat tail wildcards; more literal characters win among
  /// patterns of the same kind.
  pub(crate) fn rank(&self) -> (bool, usize) {
    (!self.tail, self.literal_chars)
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
    let mut best: Option<((bool, usize), T)> = None;
    for rule in &self.rules {
      if !rule.pattern.matches(path) {
        continue;
      }
      let rank = rule.pattern.rank();
      if best.is_none_or(|(best_rank, _)| rank >= best_rank) {
        best = Some((rank, rule.value));
      }
    }
    best.map(|(_, value)| value)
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
  }

  #[test]
  #[should_panic(expected = "wildcard segment must be last")]
  fn rejects_non_final_wildcard() {
    let mut rules = PathRules::default();
    rules.insert("/a/*/b", 1usize);
  }
}
