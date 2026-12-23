# syntax=docker/dockerfile:1

FROM node:26-trixie-slim AS client
WORKDIR /src/client
COPY client/package.json client/package-lock.json ./
RUN npm ci
COPY client/ ./
RUN npm run build

FROM rust:1.92-slim-trixie AS server
WORKDIR /src/server
COPY server/Cargo.toml server/Cargo.lock server/build.rs ./
COPY server/src ./src
# The release build embeds the web UI from here.
COPY --from=client /src/client/dist /src/client/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry cargo build --release --locked

FROM debian:trixie-slim
# tzdata: named time zones in `TZ`. tini: the proxy does not handle signals, so as PID 1 it would ignore `docker stop`.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tini tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home npm-shield \
    && install -d -o npm-shield /data
COPY --from=server /src/server/target/release/npm-shield /usr/local/bin/
ENV NPM_SHIELD_LISTEN=0.0.0.0:4873 \
    NPM_SHIELD_DATA_DIR=/data \
    TZ=UTC
USER npm-shield
VOLUME /data
EXPOSE 4873
ENTRYPOINT ["tini", "--", "npm-shield"]
