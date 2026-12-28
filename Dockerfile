# The API image: a cargo-chef staged build so dependency compilation is
# cached across code changes. Ships the server plus the sde_import
# bootstrap binary with the runtime assets (served images, docs).

FROM rust:1-bookworm AS chef
RUN cargo install cargo-chef --locked
WORKDIR /app
# The pinned nightly (rust-toolchain.toml, for the refine fitting engine)
# is installed once here so both stages below share the layer.
COPY rust-toolchain.toml ./
RUN rustup show active-toolchain

FROM chef AS planner
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src src
COPY migrations migrations
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src src
COPY migrations migrations
# The OpenGraph renderer compiles its fonts and card textures in with
# `include_bytes!`, so the assets tree has to exist at build time.
COPY assets assets
RUN cargo build --release --bin mutamarket --bin sde_import --bin setup --bin recompute_rolls --bin train_estimators

FROM debian:bookworm-slim AS runtime
# Model decodes run on varying blocking threads; without this glibc grows
# one arena per thread and the freed forests never return to the OS.
ENV MALLOC_ARENA_MAX=2
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/mutamarket /app/target/release/sde_import /app/target/release/setup /app/target/release/recompute_rolls /app/target/release/train_estimators /usr/local/bin/
COPY assets assets
# The api writes the OpenGraph cache, the synced store creatives and the
# fitting engine's data cache.
RUN useradd --system --create-home --uid 10001 app \
    && mkdir -p storage/app/public/og storage/sde storage/fitting-cache assets/img/ads \
    && chown -R app:app /app
USER app
CMD ["mutamarket"]
