FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /postbox
COPY . .
RUN cargo build --release --locked && mkdir /data

FROM scratch
LABEL org.opencontainers.image.source=https://github.com/trexrusty/postbox
COPY --from=build /postbox/target/release/postbox /postbox
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
ENV POSTBOX_HOST=0.0.0.0 POSTBOX_DB=/data/postbox.sqlite
VOLUME /data
EXPOSE 8026
ENTRYPOINT ["/postbox"]
