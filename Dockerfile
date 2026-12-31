# Base images are pinned to multi-platform digests. To update one, take the new
# digest from `docker buildx imagetools inspect <image>`.
#
# Runs on the cluster's arm64 node, so build it on an arm64 machine.
FROM docker.io/library/rust:1.101-bookworm@sha256:2c873f08f668851095c2df73442a1a3097ba696d5a3ad46b05b52b69cf6b2e19 AS builder
WORKDIR /src
# Build the dependencies on their own, so a source change does not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -r src
COPY migrations ./migrations
COPY src ./src
# Cargo compares timestamps, and copied files can be older than the stub build.
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

# Includes CA certificates and has no shell.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=builder /src/target/release/vietcalendar-bot /usr/local/bin/vietcalendar-bot
# Numeric, so that Kubernetes can verify runAsNonRoot.
USER 65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/vietcalendar-bot"]
