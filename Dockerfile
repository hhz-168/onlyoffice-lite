# syntax=docker/dockerfile:1
#
# onlyoffice-lite: an in-memory OnlyOffice-compatible document service.
#
# - Replaces Node.js DocService, PostgreSQL, RabbitMQ, Redis, Nginx and supervisor with a
#   single small Rust (Axum/Tokio) process.
# - Reuses ONLYOFFICE's C++ x2t converter core and the official web-apps/sdkjs frontend,
#   which are extracted from the upstream image in a build-only stage. None of the upstream
#   runtime services or image layers are present in the final image.

# ---------- 1. Build the Rust service ----------
# Build context is this directory (onlyoffice-lite/) so the service can be built and
# deployed independently of any single integrator.
FROM rust:1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release && \
    cp target/release/onlyoffice-lite /usr/local/bin/onlyoffice-lite

# ---------- 2. Build-time asset preparation (upstream image used only as a donor) ----------
FROM onlyoffice/documentserver:10.0.0 AS office-assets
RUN set -eux; \
    DIR=/var/www/onlyoffice/documentserver; \
    export LD_LIBRARY_PATH="$DIR/server/FileConverter/bin"; \
    mkdir -p "$DIR/../Data/custom-fonts" "$DIR/sdkjs/common/Images"; \
    "$DIR/server/tools/allfontsgen" \
        --input="$DIR/core-fonts" \
        --input="$DIR/../Data/custom-fonts" \
        --allfonts-web="$DIR/sdkjs/common/AllFonts.js" \
        --allfonts="$DIR/server/FileConverter/bin/AllFonts.js" \
        --images="$DIR/sdkjs/common/Images" \
        --selection="$DIR/server/FileConverter/bin/font_selection.bin" \
        --output-web="$DIR/fonts" \
        --use-system=true \
        --use-system-user-fonts=false; \
    ( \
        "$DIR/server/tools/allthemesgen" --converter-dir="$DIR/server/FileConverter/bin" --src="$DIR/sdkjs/slide/themes" --output="$DIR/sdkjs/common/Images" & \
        "$DIR/server/tools/allthemesgen" --converter-dir="$DIR/server/FileConverter/bin" --src="$DIR/sdkjs/slide/themes" --output="$DIR/sdkjs/common/Images" --postfix=ios --params=280,224 & \
        "$DIR/server/tools/allthemesgen" --converter-dir="$DIR/server/FileConverter/bin" --src="$DIR/sdkjs/slide/themes" --output="$DIR/sdkjs/common/Images" --postfix=android --params=280,224 & \
        wait \
    ); \
    (cd "$DIR/server/FileConverter/bin" && ./x2t -create-js-cache); \
    mkdir -p /staging/opt/onlyoffice/server/FileConverter /staging/opt/onlyoffice/licenses; \
    cp "$DIR/LICENSE.txt" /staging/opt/onlyoffice/licenses/AGPL-3.0.txt; \
    cp "$DIR/3rd-Party.txt" /staging/opt/onlyoffice/licenses/3rd-Party.txt; \
    cp -a "$DIR/license" /staging/opt/onlyoffice/licenses/third-party; \
    cp -a "$DIR/web-apps" /staging/opt/onlyoffice/; \
    cp -a "$DIR/sdkjs" /staging/opt/onlyoffice/; \
    cp -a "$DIR/fonts" /staging/opt/onlyoffice/; \
    cp -a "$DIR/dictionaries" /staging/opt/onlyoffice/; \
    cp -a "$DIR/document-formats" /staging/opt/onlyoffice/; \
    cp -a "$DIR/server/FileConverter/bin" /staging/opt/onlyoffice/server/FileConverter/; \
    S=/staging/opt/onlyoffice; \
    rm -rf \
        "$S/web-apps/apps/pdfeditor" \
        "$S/web-apps/apps/visioeditor" \
        "$S/sdkjs/pdf" \
        "$S/sdkjs/visio"; \
    find "$S/web-apps" "$S/sdkjs" -type d -name help -prune -exec rm -rf {} +; \
    find "$S/web-apps" "$S/sdkjs" "$S/fonts" -name '*.gz' -delete; \
    find "$S/web-apps" -path '*/locale/*.json' -type f -exec sed -i 's/&lt;br&gt;/<br>/g' {} +; \
    find "$S/dictionaries" -mindepth 1 -maxdepth 1 -type d ! -name 'en_*' -exec rm -rf {} +; \
    rm -f "$S/dictionaries/README.md"; \
    du -sh "$S"

# ---------- 3. Minimal runtime ----------
# The upstream x2t binary is built on Ubuntu 24.04; use the matching minimal base for glibc.
FROM ubuntu:26.04 AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && rm -rf /var/cache/apt

COPY --from=builder /usr/local/bin/onlyoffice-lite /usr/local/bin/onlyoffice-lite
COPY --from=office-assets /staging/opt/onlyoffice /opt/onlyoffice
COPY --from=office-assets /usr/share/fonts /usr/share/fonts

ENV OO_LITE_ASSETS_DIR=/opt/onlyoffice \
    OO_LITE_X2T_DIR=/opt/onlyoffice/server/FileConverter/bin \
    OO_LITE_FONT_DIR=/usr/share/fonts \
    OO_LITE_PORT=80 \
    OO_LITE_BIND=0.0.0.0

EXPOSE 80

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:80/healthcheck || exit 1

ENTRYPOINT ["onlyoffice-lite"]
