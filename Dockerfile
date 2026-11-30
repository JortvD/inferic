# syntax=docker/dockerfile:1
FROM --platform=$BUILDPLATFORM node:24.22.3-bookworm-slim AS web
WORKDIR /app/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1-bookworm AS server
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY worker/ worker/
RUN cargo build --locked --release

FROM --platform=linux/amd64 rust:1-bookworm AS amd64-worker
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY worker/ worker/
RUN cargo build --locked --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0700 /data
COPY --from=server /app/target/release/inferic /usr/local/bin/inferic
COPY --from=amd64-worker /app/target/release/inferic /opt/inferic/inferic-linux-amd64
COPY --from=web /app/web/dist /opt/inferic/web
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/inferic"]
