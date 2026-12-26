# syntax=docker/dockerfile:1

# ---- build stage ----
FROM rust:1-bookworm AS build
WORKDIR /src
# Manifests and sources (probe is a workspace member and must be present).
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY probe ./probe
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --bin aileron-cad \
 && cp target/release/aileron-cad /usr/local/bin/aileron-cad \
 && strip /usr/local/bin/aileron-cad

# ---- runtime stage ----
FROM debian:bookworm-slim
# DejaVu Sans covers Latin and Cyrillic glyphs used in CAD labels.
RUN apt-get update \
 && apt-get install -y --no-install-recommends fonts-dejavu-core \
 && rm -rf /var/lib/apt/lists/*
ENV AILERON_CAD_FONT=/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
ENV DWG2PNG_FONT=/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
COPY --from=build /usr/local/bin/aileron-cad /usr/local/bin/aileron-cad
RUN ln -s /usr/local/bin/aileron-cad /usr/local/bin/dwg2png
WORKDIR /work
ENTRYPOINT ["aileron-cad"]
CMD ["--help"]
