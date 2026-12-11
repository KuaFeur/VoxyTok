# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY migrations ./migrations
RUN cargo build --locked --release

FROM debian:bookworm-slim AS runtime
ENV DEBIAN_FRONTEND=noninteractive \
    PORT=8080 \
    RUST_LOG=voxytok=info \
    VOXYTOK_DATA_DIR=/home/container/data \
    POSTGRES_DB=voxytok \
    POSTGRES_USER=voxytok

RUN apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 update \
    && apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 install -y --no-install-recommends postgresql-common ca-certificates curl gnupg gosu bash \
    && printf '%s\n' 'create_main_cluster = false'  > /etc/postgresql-common/createcluster.conf \
    && install -d /usr/share/postgresql-common/pgdg \
    && curl --connect-timeout 10 --max-time 60 --fail --silent --show-error https://www.postgresql.org/media/keys/ACCC4CF8.asc -o /usr/share/postgresql-common/pgdg/apt.postgresql.org.asc \
    && printf '%s\n' 'Types: deb' 'URIs: https://apt.postgresql.org/pub/repos/apt' 'Suites: bookworm-pgdg' "Architectures: $(dpkg --print-architecture)" 'Components: main' 'Signed-By: /usr/share/postgresql-common/pgdg/apt.postgresql.org.asc' > /etc/apt/sources.list.d/pgdg.sources \
    && apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 update \
    && apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 install -y --no-install-recommends postgresql-15 postgresql-client-15 postgresql-19 postgresql-client-19 \
    && rm -rf /var/lib/apt/lists/* \
    && (getent group postgres >/dev/null || groupadd --system postgres) \
    && (getent passwd postgres >/dev/null || useradd --system --gid postgres --home-dir /var/lib/postgresql --shell /bin/bash postgres) \
    && (getent group voxytok >/dev/null || groupadd --system voxytok) \
    && (getent passwd voxytok >/dev/null || useradd --system --gid voxytok --home-dir /home/container --no-create-home voxytok) \
    && mkdir -p /home/container/data /opt/voxytok /var/lib/postgresql /var/run/postgresql /var/log/postgresql \
    && chown -R postgres:postgres /var/lib/postgresql /var/run/postgresql /var/log/postgresql \
    && chown -R voxytok:voxytok /home/container

COPY --from=builder /build/target/release/voxytok /usr/local/bin/voxytok
COPY docker/entrypoint.sh /usr/local/bin/voxytok-entrypoint
COPY docker/upgrade-postgres-15-to-19.sh /usr/local/bin/voxytok-upgrade-postgres-15-to-19
RUN chmod 0755 /usr/local/bin/voxytok /usr/local/bin/voxytok-entrypoint /usr/local/bin/voxytok-upgrade-postgres-15-to-19

WORKDIR /home/container
EXPOSE 8080
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/voxytok-entrypoint"]
