FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev pkgconf eudev-dev
WORKDIR /src
COPY . .
RUN cargo build --release -p openhems

FROM alpine:3
RUN adduser -D -h /data openhems
COPY --from=build /src/target/release/openhems /usr/local/bin/openhems
USER openhems
WORKDIR /data
VOLUME /data
EXPOSE 8080 8887 4712
ENTRYPOINT ["openhems"]
CMD ["run", "--config", "/data/openhems.toml", "--secrets", "/data/secrets.toml"]
