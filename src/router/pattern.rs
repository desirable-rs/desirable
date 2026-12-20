// All literal transitions end at these boundaries. A capture can consume
// several tokens, including dots and (for a wildcard) slashes.
pub(crate) fn tokens(mut path: &str) -> impl Iterator<Item = &str> {
  std::iter::from_fn(move || {
    if path.is_empty() {
      return None;
    }
    let end = match path.find(['/', '.']) {
      Some(0) => 1,
      Some(n) => n,
      None => path.len(),
    };
    let (token, rest) = path.split_at(end);
    path = rest;
    Some(token)
  })
}

/// Capture names do not participate in the identity of a trie branch.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum Part<'a> {
  Literal(&'a str),
  Param,
  Tail,
}

pub(crate) fn parts(path: &str) -> impl Iterator<Item = (Part<'_>, &str)> {
  tokens(path.strip_prefix('/').unwrap_or(path)).map(|token| {
    if let Some(name) = token.strip_prefix(':') {
      (Part::Param, name)
    } else if let Some(name) = token.strip_prefix('*') {
      (Part::Tail, name)
    } else {
      (Part::Literal(token), token)
    }
  })
}
