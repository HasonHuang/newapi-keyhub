# Normalize the crate version. This keeps the dependency layers cached when
# a release changes the version in Cargo.toml and Cargo.lock.
FROM rust:1-alpine AS manifests
WORKDIR /manifests
COPY Cargo.toml Cargo.lock ./
RUN sed -i 's/^version = ".*"/version = "0.0.0"/' Cargo.toml \
    && sed -i '/^name = "newapi-keyhub"$/{n;s/^version = ".*"/version = "0.0.0"/}' Cargo.lock

# Build stage
FROM rust:1-alpine AS builder
WORKDIR /app

# Build dependencies with a dummy crate. A source change rebuilds only the application.
COPY --from=manifests /manifests/Cargo.toml /manifests/Cargo.lock ./
RUN mkdir -p src \
    && : > src/lib.rs \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked

COPY src ./src
COPY Cargo.toml Cargo.lock ./
RUN find src -type f -exec touch {} + \
    && cargo build --release --locked

# Runtime stage
FROM alpine:3.21

RUN apk add --no-cache ca-certificates tzdata \
    && addgroup -S -g 10001 keyhub \
    && adduser -S -D -H -u 10001 -G keyhub -h /data keyhub \
    && mkdir -p /data \
    && chown keyhub:keyhub /data \
    && chmod 700 /data

COPY --from=builder /app/target/release/newapi-keyhub /usr/local/bin/newapi-keyhub

USER keyhub
WORKDIR /data
ENV BIND_ADDR=0.0.0.0:8080 \
    DATABASE_PATH=/data/newapi-keyhub.db
VOLUME ["/data"]
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/newapi-keyhub"]
