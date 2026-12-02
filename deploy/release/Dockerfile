# The released openhems program in a small image, for amd64, arm64 and armv7.
# CI copies the static programs of the release to bin/<arch>/openhems before building.
#
#   docker run -d --name openhems --network host -v openhems:/data ghcr.io/frane/openhems
#
# The first start without /data/openhems.toml opens the setup in the app on port 8080.
FROM alpine:3
ARG TARGETARCH
ARG TARGETVARIANT
COPY bin/${TARGETARCH}${TARGETVARIANT}/openhems /usr/local/bin/openhems
COPY --chown=1000:1000 data/ /data/
USER 1000:1000
WORKDIR /data
VOLUME /data
EXPOSE 8080 8887 4712
ENTRYPOINT ["openhems"]
CMD ["run", "--config", "/data/openhems.toml", "--secrets", "/data/secrets.toml"]
