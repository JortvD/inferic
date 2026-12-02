# syntax=docker/dockerfile:1
FROM node:24.22.3-bookworm-slim AS web
WORKDIR /app/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
COPY deploy/inferic.models.json ../deploy/inferic.models.json
RUN npm run build

FROM rust:1-bookworm AS rust-source
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/

FROM rust-source AS server
RUN cargo build --locked --release -p inferic-gateway

FROM rust-source AS amd64-worker
RUN if [ "$(dpkg --print-architecture)" = "amd64" ]; then \
      cargo build --locked --release -p inferic-worker \
      && cp target/release/inferic-worker /inferic-linux-amd64; \
    else \
      apt-get update && apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu libc6-dev-amd64-cross \
      && rustup target add x86_64-unknown-linux-gnu \
      && CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
         CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
         AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar \
         cargo build --locked --release -p inferic-worker --target x86_64-unknown-linux-gnu \
      && cp target/x86_64-unknown-linux-gnu/release/inferic-worker /inferic-linux-amd64; \
    fi \
    && test "$(od -An -tx1 -j18 -N2 /inferic-linux-amd64 | tr -d ' \n')" = "3e00" \
    && gzip -n -1 -c /inferic-linux-amd64 > /inferic-linux-amd64.gz

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0700 /data
COPY --from=server /app/target/release/inferic /usr/local/bin/inferic
COPY --from=amd64-worker /inferic-linux-amd64 /opt/inferic/inferic-linux-amd64
COPY --from=amd64-worker /inferic-linux-amd64.gz /opt/inferic/inferic-linux-amd64.gz
COPY --from=web /app/web/dist /opt/inferic/web
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/inferic"]
