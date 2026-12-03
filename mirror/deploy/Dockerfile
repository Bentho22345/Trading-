# MIRROR container image (shadow mode / monitoring). For live trading use the
# systemd unit in deploy/systemd: it keeps the hot key in an encrypted
# systemd credential, which a container cannot match.
# Tags verified on Docker Hub 2026-12-03; pin by digest for production.
FROM rust:1.100.1-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p mirror-core

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && useradd --system --home /var/lib/mirror --create-home mirror
COPY --from=build /src/target/release/mirror-core /usr/local/bin/mirror-core
COPY services/web /opt/mirror/web
COPY CHANGELOG.md /var/lib/mirror/CHANGELOG.md
USER mirror
WORKDIR /var/lib/mirror
ENTRYPOINT ["mirror-core"]
CMD ["run", "--config", "/etc/mirror/mirror.toml", "--leaders", "/var/lib/mirror/leaders.toml", "--secrets", "/var/lib/mirror/secrets/connectors.json"]
