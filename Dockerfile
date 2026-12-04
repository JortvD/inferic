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

FROM rust:1-bookworm AS amd64-vllm
WORKDIR /frontend
COPY crates/worker/vllm-rust-checkpoints.patch /frontend/checkpoints.patch
RUN curl --fail --silent --show-error --location --retry 3 \
      https://codeload.github.com/vllm-project/vllm/tar.gz/23ead6949b12f5ad82fad7386e4c82a3eebd7c0e -o source.tar.gz \
    && printf '%s  source.tar.gz\n' c5d5486cc8d3422c7b422b22b57219e32d9aaee69a854456b5e365863fda485d | sha256sum --check \
    && tar -xzf source.tar.gz --strip-components=2 vllm-23ead6949b12f5ad82fad7386e4c82a3eebd7c0e/rust \
    && patch --batch --forward --fuzz=0 -p1 -i checkpoints.patch
RUN if [ "$(dpkg --print-architecture)" != "amd64" ]; then \
      apt-get update && apt-get install -y --no-install-recommends g++-x86-64-linux-gnu libc6-dev-amd64-cross \
      && rustup target add x86_64-unknown-linux-gnu; \
      export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
        CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
        CXX_x86_64_unknown_linux_gnu=x86_64-linux-gnu-g++ \
        AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar; \
    fi \
    && cargo build --locked --release --jobs 4 --target x86_64-unknown-linux-gnu -p vllm-cmd --features native-tls-vendored \
    && cp target/x86_64-unknown-linux-gnu/release/vllm-rs /vllm-rs

FROM rust-source AS amd64-worker
COPY --from=amd64-vllm /vllm-rs /opt/build/vllm-rs
ENV INFERIC_VLLM_RS=/opt/build/vllm-rs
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
