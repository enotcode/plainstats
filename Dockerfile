FROM rust:1-alpine AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY templates templates
COPY assets assets
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked && cp target/release/plainstats /plainstats
RUN mkdir /data

# Only the binary: it is linked statically and contains its assets.
FROM scratch
COPY --from=build /plainstats /plainstats
COPY LICENSE assets/uplot.LICENSE /licenses/
COPY --from=build --chown=1000:1000 /data /data
# There is no /tmp for the temporary files that SQLite needs for large queries.
ENV PLAINSTATS_ADDRESS=0.0.0.0:8080 PLAINSTATS_DATABASE=/data/plainstats.db SQLITE_TMPDIR=/data
# Refuse to start without a volume. "VOLUME /data" would hide that it is missing: Docker would then
# create one for this container only, and the next deployment would start with an empty database.
ENV PLAINSTATS_REQUIRE_VOLUME=true
USER 1000:1000
EXPOSE 8080
# Asked often, because some proxies wait for the first success. "--start-interval" would need Docker 25.
HEALTHCHECK --interval=5s --timeout=5s --start-period=60s --retries=6 CMD ["/plainstats", "health"]
ENTRYPOINT ["/plainstats"]
