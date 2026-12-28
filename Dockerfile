# syntax=docker/dockerfile:1

FROM oven/bun:1.4.5@sha256:3aa040e5445efa09d75bb428a64ba50db13e2b3ac9b6b0c7f145615f62b2ee18 AS ui-builder

WORKDIR /app

# ponytail: Cache UI package installation and static SPA assets in a dedicated BuildKit stage so
# Rust-only commits reuse the compiled UI layer and cold builds run Bun in parallel with apt-get.
COPY .npmrc ./
COPY ui/.bun-version ui/bunfig.toml ui/package.json ./ui/
RUN bun install --no-save --cwd ui --registry=https://registry.npmjs.org/

COPY schemas ./schemas
COPY ui ./ui
RUN KEEPPEEK_UI_BUILD_DIR=/app/ui/build bun run --cwd ui build

FROM rust:1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS builder

RUN apt-get update \
    && apt-get install --yes --no-install-recommends libssl-dev pkg-config \
    && rm --recursive --force /var/lib/apt/lists/*

WORKDIR /app

COPY . .
COPY --from=ui-builder /app/ui/build /app/ui/build

RUN KEEPPEEK_PREBUILT_UI_DIR=/app/ui/build cargo build --locked --release --bin keeppeek \
    && mkdir --parents /container-config/keeppeek

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f

ENV XDG_CONFIG_HOME=/config

COPY --from=builder /app/target/release/keeppeek /keeppeek
COPY --from=builder --chmod=0644 /app/.agents/skills/keeppeek-mcp/SKILL.md /usr/local/share/keeppeek/skills/keeppeek-mcp/SKILL.md
COPY --from=builder --chmod=0644 /app/.agents/skills/keeppeek-mcp/LICENSE /usr/local/share/keeppeek/skills/keeppeek-mcp/LICENSE
COPY --from=builder --chmod=0644 /app/.agents/skills/keeppeek-camera-debug/SKILL.md /usr/local/share/keeppeek/skills/keeppeek-camera-debug/SKILL.md
COPY --from=builder --chmod=0644 /app/.agents/skills/keeppeek-camera-debug/LICENSE /usr/local/share/keeppeek/skills/keeppeek-camera-debug/LICENSE
COPY --from=builder --chmod=0644 /app/.agents/skills/keeppeek-camera-share/SKILL.md /usr/local/share/keeppeek/skills/keeppeek-camera-share/SKILL.md
COPY --from=builder --chmod=0644 /app/.agents/skills/keeppeek-camera-share/LICENSE /usr/local/share/keeppeek/skills/keeppeek-camera-share/LICENSE
COPY --from=builder --chown=65532:65532 /container-config/keeppeek /config/keeppeek

VOLUME ["/config"]

EXPOSE 8081

ENTRYPOINT ["/keeppeek"]
