# Multi-stage Dockerfile for Diting built-in MCP JSON-RPC 2.0 stdio server (`diting mcp`).
# Runs Glama / MCP Inspector / Docker stdio clients with zero Chromium dependency.
FROM rust:1-bookworm AS builder

WORKDIR /src

RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake clang libclang-dev pkg-config libfontconfig1-dev git \
    && rm -rf /var/lib/apt/lists/* \
    && (rustc --version | grep -q 'rustc 1\.101\.0 ' \
        || (rustup toolchain install 1.101.0 --profile minimal --no-self-update && rustup default 1.101.0))

COPY rust-toolchain.toml Cargo.toml Cargo.lock README.md ./
COPY crates ./crates
COPY config ./config
COPY templates ./templates
COPY web/live.html web/qr-live.html web/ui-preview.html ./web/
COPY workflow/README.md ./workflow/

RUN CARGO_BUILD_JOBS=2 cargo build --release --locked -p diting-browser --features stealth,screenshot

FROM debian:bookworm-slim

LABEL org.opencontainers.image.title="Diting" \
      org.opencontainers.image.description="Single-binary Rust + V8 web & information engine for AI agents (zero Chromium) with built-in MCP stdio server and native WebMCP." \
      org.opencontainers.image.source="https://github.com/yinnho/diting" \
      org.opencontainers.image.licenses="Apache-2.0" \
      io.modelcontextprotocol.server.name="io.github.yinnho/diting"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libfontconfig1 libstdc++6 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/diting /usr/local/bin/diting

ENV DITING_NO_PLUGINS=1 \
    DITING_STORE=0 \
    MALLOC_ARENA_MAX=2

ENTRYPOINT ["/usr/local/bin/diting", "mcp"]
