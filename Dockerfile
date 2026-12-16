FROM rust:1-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo test --locked --release && cargo build --locked --release

FROM debian:bookworm-slim
COPY --from=build /build/target/release/oto-bridge /usr/local/bin/oto-bridge
ENV LISTEN=0.0.0.0:4534
EXPOSE 4534
USER 1000:1000
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["/usr/local/bin/oto-bridge", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/oto-bridge"]
