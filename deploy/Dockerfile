# A page with the game, and a server beside it with a computer player.
#
#   docker build -f deploy/Dockerfile -t seismon .
#   docker run -p 8080:8080 -e SEISMON_KEY=some-key seismon
#
# Then open http://localhost:8080/#some-key. Browsers only have WebGPU on https and on localhost.
FROM rust:1.100.1-bookworm AS build
RUN rustup target add wasm32-unknown-unknown \
 && apt-get update \
 && apt-get install -y --no-install-recommends libasound2-dev libudev-dev libwayland-dev libxkbcommon-dev pkg-config
WORKDIR /src
COPY . .
RUN cargo build --release --locked --no-default-features --example serve \
 && cp target/release/examples/serve /serve
# Symbols are left out by the linker, as they'd need more memory than most machines have.
RUN cargo --config 'profile.release.strip="none"' rustc --release --locked --target wasm32-unknown-unknown \
      --no-default-features --bin seismon -- -C link-arg=--strip-all \
 && cp target/wasm32-unknown-unknown/release/seismon.wasm /seismon.wasm
RUN version=$(grep -A1 '^name = "wasm-bindgen"$' Cargo.lock | tail -1 | cut -d'"' -f2) \
 && rm -rf target \
 && cargo install --locked wasm-bindgen-cli --version "$version" \
 && wasm-bindgen --target web --no-typescript --out-dir /page --out-name seismon /seismon.wasm \
 && gzip -9k /page/seismon_bg.wasm /page/seismon.js

FROM python:3.13-slim-bookworm AS game
ADD --checksum=sha256:623e463b35811216244f9ba15e0c45abc1765288650b5e3d36a899b35e4bcf3d \
    https://github.com/lavenderdotpet/LibreQuake/releases/download/v0.09-beta/full.zip /full.zip
COPY deploy/unpack.py /unpack.py
RUN python3 -m zipfile -e /full.zip /x && mkdir /game && mv "$(find /x -type d -name id1)" /game/id1 \
 && python3 -I /unpack.py /game/id1 /page/id1

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system seismon
COPY --from=caddy:2 /usr/bin/caddy /usr/bin/caddy
COPY --from=build /serve /usr/bin/serve
COPY --from=build /page /srv
COPY --from=game /page /srv
COPY --from=game /game /game
COPY deploy/index.html /srv/index.html
COPY deploy/Caddyfile /etc/caddy/Caddyfile
COPY deploy/start.sh /start.sh
USER seismon
CMD ["sh", "/start.sh"]
