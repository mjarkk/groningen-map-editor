# The server with its page. Build it from the root of the repository:
#   docker build -f server/Dockerfile -t groningen-map-server .

FROM docker.io/library/node:26-slim AS page
WORKDIR /source/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build

# The same version as in rust-toolchain.toml.
FROM docker.io/library/rust:1.101.0-slim-trixie AS server
WORKDIR /source
COPY Cargo.toml Cargo.lock ./
COPY shared/ shared/
COPY server/ server/
# Cargo.lock is about the whole workspace, so the editor stays in it by name, without its code.
COPY editor/Cargo.toml editor/
RUN mkdir -p editor/src data && touch editor/src/lib.rs && echo 'fn main() {}' > editor/src/main.rs
COPY --from=page /source/web/dist web/dist
# More at once is faster and takes more memory.
ARG JOBS=2
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/source/target \
    cargo build --release --locked --jobs $JOBS -p server && \
    cp target/release/groningen-map-server /usr/local/bin/

# No shell, no package manager; it has CA certificates and the user `nonroot` (65532).
FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=server /usr/local/bin/groningen-map-server /usr/local/bin/
# A new volume takes over the owner of this folder.
COPY --from=server --chown=65532:65532 /source/data /data
ENV LISTEN=0.0.0.0:47900 DATA_DIR=/data
VOLUME /data
EXPOSE 47900
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["groningen-map-server", "health"]
ENTRYPOINT ["groningen-map-server"]
