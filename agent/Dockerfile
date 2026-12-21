# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

# Built-in Java 25. Java 8/11/17/21 are downloaded from Adoptium on first use (into
# /data/java, SHA-256 and GPG checked); ALIGN_JAVA_<ver>=<path> can register other runtimes.
FROM eclipse-temurin:25-jre
# setup.sh removes old images with this label after a rebuild, and only those.
LABEL io.align.app=align-agent
RUN groupadd --system --gid 10001 align \
 && useradd --system --uid 10001 --gid align --home-dir /data --no-create-home align \
 && mkdir -p /data /config && chown align:align /data
COPY --from=build /src/target/release/align-agent /usr/local/bin/align-agent

ENV ALIGN_DATA_DIR=/data \
    ALIGN_ADMIN_KEYS=/config/admin_keys \
    ALIGN_JAVA_25=/opt/java/openjdk/bin/java \
    ALIGN_JAVA_DEFAULT=25 \
    HOME=/data

USER align
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/align-agent"]
CMD ["serve"]
