#syntax=docker/dockerfile:1

FROM rust:1.90-bookworm AS builder
ENV CARGO_HTTP_MULTIPLEXING=false \
    CARGO_NET_RETRY=5
WORKDIR /workspace/craftelist-backend-api
COPY --from=craftelist_core . /workspace/craftelist-core
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/workspace/craftelist-backend-api/target \
    cargo build --release --locked --bin craftelist-api --bin craftelist-worker --bin craftelist-seed \
    && mkdir -p /out \
    && cp target/release/craftelist-api target/release/craftelist-worker target/release/craftelist-seed /out/

FROM debian:bookworm-slim AS runner
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
RUN groupadd --system --gid 1001 craftelist && useradd --system --uid 1001 --gid craftelist craftelist
COPY --from=builder /out/craftelist-api /usr/local/bin/craftelist-api
COPY --from=builder /out/craftelist-worker /usr/local/bin/craftelist-worker
COPY --from=builder /out/craftelist-seed /usr/local/bin/craftelist-seed
USER craftelist
EXPOSE 8080
HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -sf http://127.0.0.1:${APP_PORT:-8080}/health/live || exit 1
CMD ["craftelist-api"]
