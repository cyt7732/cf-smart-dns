# syntax=docker/dockerfile:1.7

# ── Stage 1: Build React 19 + Tailwind v4 + ECharts static bundle ────────────
FROM --platform=$BUILDPLATFORM node:22-alpine AS web-builder
WORKDIR /src/web

RUN corepack enable && corepack prepare pnpm@11.21.0 --activate
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile

COPY web/ ./
RUN pnpm build

# ── Stage 2: Build static musl Rust binary with bundled SQLite & rust-embed ──
FROM rust:1-alpine AS rust-builder
WORKDIR /src

RUN apk add --no-cache musl-dev gcc

COPY Cargo.toml Cargo.lock ip.txt ./
COPY src/ ./src/
COPY --from=web-builder /src/web/dist ./web/dist

RUN cargo build --release --locked \
    && strip /src/target/release/cf-smart-dns

# ── Stage 3: Minimal runtime image (~15 MB, no NET_RAW required) ─────────────
FROM alpine:3.21

RUN apk add --no-cache tzdata libgcc \
    && mkdir -p /data

WORKDIR /app
COPY --from=rust-builder /src/target/release/cf-smart-dns /usr/local/bin/cf-smart-dns
COPY ip.txt /app/ip.txt

ENV TZ=Asia/Shanghai \
    DB_PATH=/data/cf-smart-dns.db \
    IP_LIST_PATH=/app/ip.txt \
    WEB_HOST=0.0.0.0 \
    WEB_PORT=19401

VOLUME ["/data"]
EXPOSE 19401

ENTRYPOINT ["/usr/local/bin/cf-smart-dns"]
CMD ["run"]
