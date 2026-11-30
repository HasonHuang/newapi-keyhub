# Build stage
FROM rust:1-alpine AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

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
