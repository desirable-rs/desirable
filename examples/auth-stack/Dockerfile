FROM rust:1.88-bookworm AS builder

WORKDIR /build

COPY Cargo.toml ./
COPY src ./src
COPY examples/Cargo.toml examples/Cargo.lock ./examples/
COPY examples/auth-stack/Cargo.toml ./examples/auth-stack/
COPY examples/auth-stack/src ./examples/auth-stack/src/
COPY examples/auth-stack/migrations ./examples/auth-stack/migrations/

RUN cargo build --locked --release \
  --manifest-path examples/Cargo.toml \
  -p example-auth-stack

FROM debian:bookworm-slim

RUN apt-get update \
  && apt-get install --yes --no-install-recommends ca-certificates \
  && rm -rf /var/lib/apt/lists/* \
  && useradd --system --uid 10001 --create-home app

COPY --from=builder /build/examples/target/release/example-auth-stack /usr/local/bin/example-auth-stack

USER app
EXPOSE 3000

ENTRYPOINT ["example-auth-stack"]
CMD ["serve"]
