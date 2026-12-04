# syntax=docker/dockerfile:1.7
FROM rust:alpine3.23 AS build
RUN apk add --no-cache build-base
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    mkdir -p src && touch src/main.rs && cargo fetch --locked
COPY assets ./assets
COPY src ./src

FROM build AS test
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/app/target,sharing=locked \
    cargo test --release --locked

FROM build AS release
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/app/target,sharing=locked \
    cargo build --release --locked && \
    install -Dm755 target/release/github-report-image /out/github-report-image

FROM alpine:3.23 AS runtime
RUN apk add --no-cache ca-certificates curl && \
    addgroup -S report && adduser -S -D -H -G report report
COPY --from=release /out/github-report-image /usr/local/bin/github-report-image
COPY assets/Inter-OFL.txt assets/Linguist-LICENSE.txt /usr/share/licenses/github-report-image/
USER report
EXPOSE 5000
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD curl --fail --silent --show-error http://127.0.0.1:5000/healthz || exit 1
ENTRYPOINT ["github-report-image"]
