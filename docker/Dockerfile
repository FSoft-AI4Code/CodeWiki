# Build stage: compile the Rust `codewiki` binary.
# The tree-sitter grammars are compiled into the binary from vendor/ by build.rs,
# and the HTML viewer templates from assets/ are embedded at build time, so the
# image needs no grammar download and no Node.js at run time.
FROM rust:1.99-slim-trixie AS build

WORKDIR /src

COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY crates ./crates
COPY assets ./assets
COPY vendor ./vendor
RUN cargo install --locked --path . --root /usr/local

# Run stage: the binary plus Git, which CodeWiki calls to read the repository.
FROM debian:trixie-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    git ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=build /usr/local/bin/codewiki /usr/local/bin/codewiki

ENV CODEWIKI_NO_KEYRING=1

# The target repository, including its generated docs, is mounted here.
WORKDIR /workspace
ENTRYPOINT ["codewiki"]
CMD ["--help"]
