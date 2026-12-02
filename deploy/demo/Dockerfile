# The public live demo: one simulated openHEMS house per visitor.
# Build from the repository root:  docker build -f deploy/demo/Dockerfile -t openhems-demo .
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release -p openhems -p openhems-demo

FROM alpine:3
RUN adduser -D -h /home/demo demo
COPY --from=build /src/target/release/openhems /usr/local/bin/openhems
COPY --from=build /src/target/release/openhems-demo /usr/local/bin/openhems-demo
USER demo
ENV DEMO_LISTEN=0.0.0.0:8080 DEMO_OPENHEMS=/usr/local/bin/openhems DEMO_DIR=/tmp/houses
EXPOSE 8080
ENTRYPOINT ["openhems-demo"]
