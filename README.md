# `craftelist-api`

Backend API (Axum + SQLx + PostgreSQL 16 RLS + Redis 7 + S3/MinIO SigV4) and `craftelist-worker` binary skeleton for Craftelist.

## Environment

Copy `.env.example` to `.env` and fill every required variable. Startup is **fail-fast**: missing required variables, wildcard CORS (`*`), or `S3_SIGNED_URL_TTL_SECONDS > 300` will abort boot immediately.

## Verification

Run inside the native Linux dev container (`infra/docker-compose.rust-dev.yml`):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Binaries

- `craftelist-api`: HTTP REST server + OpenAPI 3.1 spec (`/api/v1/openapi.json`).
- `craftelist-worker`: Background worker skeleton with Redis distributed lock (`SET key uuid NX EX ttl` + atomic Lua release).
