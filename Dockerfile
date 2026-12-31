# Runs on the cluster's arm64 node, so build it on an arm64 machine.
FROM docker.io/library/rust:1.101-bookworm AS builder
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
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /src/target/release/vietcalendar-bot /usr/local/bin/vietcalendar-bot
# Numeric, so that Kubernetes can verify runAsNonRoot.
USER 65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/vietcalendar-bot"]
