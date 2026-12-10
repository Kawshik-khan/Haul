# Haul license server: activation API + admin panel (/admin/).
# Build context is this folder (license-server/). Secrets and the database are NOT in the image:
#   secrets  -> Render Secret Files, mounted at /etc/secrets (signing.key, pepper.key, admin.hash)
#   database -> a persistent disk at /var/data

FROM rust:1-bookworm AS build
WORKDIR /src
# dependencies first, so code-only changes reuse this layer
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY src ./src
COPY admin ./admin
RUN touch src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && mkdir -p /var/data
COPY --from=build /src/target/release/haul-license /usr/local/bin/haul-license
# runs as root: Render mounts the disk at /var/data at start-up, owned by root
ENV HAUL_SECRETS_DIR=/etc/secrets \
    HAUL_LICENSE_DB=/var/data/license.db \
    HAUL_LICENSE_BIND=0.0.0.0:10000
EXPOSE 10000
CMD ["haul-license", "serve"]
