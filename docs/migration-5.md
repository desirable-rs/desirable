# Migrating from desirable 4.x to 5.0

Set `desirable = "5"` in Cargo.toml. Keep your existing feature flags.
The Rust minimum stays at 1.88. The breaking change is the concrete type
of the public `Request::params` field and the value borrowed by
`Request::params()`.

| 4.x | 5.0 |
| --- | --- |
| `route_recognizer::Params` | `desirable::Params` |
| `route_recognizer::Iter<'a>` | `desirable::params::Iter<'a>` |
| `req.param::<u64>("id")?` | Unchanged |
| `req.param_str("name")?` | Unchanged |
| `req.params().find("id")` | Unchanged |

If your handler uses inferred types, update the dependency version and run
your tests. If your code names the old types, change the imports, including
any public helper signatures, field initializers and middleware. Remove your
direct route-recognizer dependency if nothing else uses it.

```rust
use desirable::{Params, Request, params::Iter};

fn captures(req: &Request) -> Iter<'_> {
    let params: &Params = req.params();
    params.iter()
}
```

The types are distinct. If a third-party API still expects the old type,
update it or copy entries into the type required at that boundary.

- Names iterate in ascending order. Borrowing with `for (k, v) in &params`
  yields `(&str, &str)`. Indexing by a missing name panics. Use `find` for
  optional captures.
- Values stay percent encoded. An unnamed wildcard adds no entry. Repeated
  names keep their last value. A child route shadows the enclosing mount.
- Registration syntax and dispatch precedence are unchanged. No route
  rewrite or configuration flag is required.

Run `cargo test` and inspect `cargo tree` for other dependencies that may
still use route-recognizer. The isolated compatibility tests in this
repository use the old engine only as a reference.
