# syntax=docker/dockerfile:1
# Static TwinGym server image.
#   docker build -t twingym:local .
#   docker run --rm -p 5110:5110 -e TWINGYM_ADMIN_TOKEN=change-me twingym:local

FROM rust:1-alpine AS build
# build-base: C toolchain for ring and bundled SQLite. musl targets link statically.
RUN apk add --no-cache build-base
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p twingym-cli \
    && cp target/release/twingym /twingym

FROM scratch
COPY --from=build /twingym /twingym
USER 65532:65532
EXPOSE 5110
ENTRYPOINT ["/twingym"]
CMD ["serve", "--bind", "0.0.0.0", "--port", "5110"]
