# The ledger processor as a service on the box (task 0367): the `serve` binary,
# for linux/amd64, as ch-prod-01 is. `deploy-production.yml` (job `box-image`)
# builds it after a release deploys and pushes it to GHCR; the box pins it by
# digest. The package is public: never put a secret or a setting in here.
#
# From the repository root:
#   docker build --platform linux/amd64 -f packages/prices-ledger-processor/Dockerfile .

# The builder's Debian release is the runtime's, so the binary's glibc is.
# The toolchain is ci.yml's `rust` job's: bump them together.
FROM rust:1.97.1-slim-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY packages packages
# `-p`: prices-api has a binary named `serve` too.
RUN cargo build --release --locked -p prices-ledger-processor --features aws --bin serve

# The explorer's services on the box use the same base. ca-certificates: the
# AWS SDK and the public lake use TLS with the system roots.
FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/serve /usr/local/bin/serve
# It reads no file and writes none: the cursor is in ClickHouse.
USER 65534:65534
ENTRYPOINT ["/usr/local/bin/serve"]
