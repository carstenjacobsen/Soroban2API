# syntax=docker/dockerfile:1

# ---- build ---------------------------------------------------------------
FROM rust:1.94-slim-bookworm AS build
WORKDIR /src

# Build the dependencies first, so source edits don't rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs \
    && cargo build --release --locked \
    && rm -rf src target/release/.fingerprint/soroban2api-*

COPY src ./src
RUN cargo build --release --locked

# ---- runtime -------------------------------------------------------------
# Distroless: glibc + CA certificates, no shell, runs as an unprivileged user.
FROM gcr.io/distroless/cc-debian12:nonroot
WORKDIR /app
COPY --from=build /src/target/release/soroban2api /usr/local/bin/soroban2api

# Inside a container, listen on all interfaces (the binary defaults to 127.0.0.1).
ENV SOROBAN2API_LISTEN=0.0.0.0:8080
EXPOSE 8080

# Configuration comes from /app/.env: mount it at run time (see README).
# It is deliberately never baked into the image.
ENTRYPOINT ["/usr/local/bin/soroban2api"]
