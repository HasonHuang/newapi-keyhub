# Build stage
FROM rust:1-alpine AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

# Runtime stage
FROM alpine:3.21

RUN apk add --no-cache ca-certificates tzdata \
    && addgroup -S -g 10001 keybuddy \
    && adduser -S -D -H -u 10001 -G keybuddy -h /data keybuddy \
    && mkdir -p /data \
    && chown keybuddy:keybuddy /data \
    && chmod 700 /data

COPY --from=builder /app/target/release/key-buddy /usr/local/bin/key-buddy

USER keybuddy
WORKDIR /data
ENV BIND_ADDR=0.0.0.0:8080 \
    DATABASE_PATH=/data/keybuddy.db
VOLUME ["/data"]
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/key-buddy"]
