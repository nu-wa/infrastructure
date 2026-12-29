# `infra` for jobs inside the cluster (flux/victoria-metrics/backup.yaml). Build from the repository's
# root, as .forgejo/workflows/infra-image.yaml does:
#   docker build -f tools/infra/Dockerfile .
FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS build
WORKDIR /src
COPY tools/infra/Cargo.toml tools/infra/Cargo.lock tools/infra/
COPY tools/infra/src tools/infra/src
# Compiled into the binary.
COPY proxmox/host/permissions.json proxmox/host/
RUN cargo build --release --locked --manifest-path tools/infra/Cargo.toml --bin infra

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/tools/infra/target/release/infra /usr/local/bin/infra
ENTRYPOINT ["infra"]
