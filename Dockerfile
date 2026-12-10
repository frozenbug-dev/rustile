# syntax=docker/dockerfile:1
#
# rustile as a static binary on an empty image.
#
# The build stage runs on the build machine's architecture and cross-compiles to the target's
# with cargo-zigbuild (Zig as the C compiler for mimalloc, SQLite and ring), so building both
# platforms needs no emulation:
#
#   docker buildx build --platform linux/amd64,linux/arm64 -t rustile .
#
# Run it with the working directory mounted at /data:
#
#   docker run --rm -v "$PWD:/data" --user "$(id -u):$(id -g)" rustile build \
#     --osm in/monaco.osm.pbf -o out/monaco.pmtiles

FROM --platform=$BUILDPLATFORM rust:1.100-alpine3.24 AS build
RUN apk add --no-cache zig cargo-zigbuild \
    && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
WORKDIR /src
COPY . .
ARG TARGETARCH
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=rustile-target-$TARGETARCH \
    case "$TARGETARCH" in \
      amd64) target=x86_64-unknown-linux-musl ;; \
      arm64) target=aarch64-unknown-linux-musl ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && CARGO_PROFILE_RELEASE_STRIP=true \
      cargo zigbuild --release --locked -p rustile-cli --target "$target" \
    && cp "target/$target/release/rustile" /rustile

FROM scratch
COPY --from=build /rustile /rustile
WORKDIR /data
ENTRYPOINT ["/rustile"]
