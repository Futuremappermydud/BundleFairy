# Build from the repository root: docker build -f heads/server/Dockerfile .
FROM rust:1.95-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked --package bundle-fairy-server

FROM debian:bookworm-slim
COPY --from=build /src/target/release/bundle-fairy-server /usr/local/bin/
USER 65534
ENV BUNDLE_FAIRY_LISTEN=0.0.0.0:8787
EXPOSE 8787
ENTRYPOINT ["bundle-fairy-server"]
