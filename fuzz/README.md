# Fuzz targets

The fuzz workspace embeds production routing sources or drives the public
router API directly.

- `router_matcher` fuzzes path matching, capture extraction and wildcard
  traversal against fixed and dynamically compiled patterns.
- `router_registration` fuzzes public route registration and conflict
  reporting with arbitrary pattern text.

Run with `cargo-fuzz` on a nightly toolchain:

```sh
cargo fuzz run router_matcher -- -max_total_time=60 -timeout=10
cargo fuzz run router_registration -- -max_total_time=60 -timeout=10
```

The scheduled `Fuzz` workflow runs both targets weekly. Regular CI checks that
the targets compile on the stable toolchain.

Seed inputs live under `corpus/` and are reused automatically by `cargo fuzz`.
