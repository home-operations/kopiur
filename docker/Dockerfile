# Generic image for the kopiur controller and webhook binaries.
# Built with `--build-arg BIN=kopiur-controller` (or kopiur-webhook).
#
# The mover binary has its own Dockerfile (docker/Dockerfile.mover). This image
# ALSO ships the pinned `kopia` binary because the controller runs short,
# idempotent kopia ops in-process for the filesystem backend (ADR-0003 §5.4:
# "short idempotent ops in controller"). Without it, a filesystem-backend
# Repository can never reconcile to Ready. The webhook never invokes kopia; the
# extra binary is inert there.
#
# syntax=docker/dockerfile:1

ARG KOPIA_VERSION
ARG RUST_VERSION

FROM rust:${RUST_VERSION}-slim-trixie AS builder
ARG BIN=kopiur-controller
# TARGETARCH is supplied by buildx per platform. The cache mount ids below are
# keyed on it so a concurrent multi-arch build (linux/amd64 + linux/arm64 in the
# same `docker buildx build`) does NOT share one cargo cache and race on
# unpacking the registry (`.cargo-ok: File exists`, os error 17). `sharing=locked`
# additionally serialises any same-id concurrent access.
ARG TARGETARCH
WORKDIR /src

# Cache dependency compilation: copy manifests first, then sources.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Build only the requested binary, release profile, locked deps.
# `touch` the copied workspace sources first. The target cache mount is shared
# by EVERY build on this host (every checkout, every git worktree), and cargo
# decides freshness by mtime: a tree whose edits predate another tree's last
# build would otherwise be judged "fresh" and ship THAT tree's binary, silently
# (a local e2e run once tested the wrong controller this way). Bumping the
# mtimes always rebuilds the workspace crates from exactly the sources in this
# image; registry dependencies are fingerprinted by version, so they stay cached.
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=cargo-registry-${TARGETARCH},sharing=locked \
    --mount=type=cache,target=/src/target,id=cargo-target-${BIN}-${TARGETARCH},sharing=locked \
    find crates -type f -exec touch {} + && \
    cargo build --release --locked --bin "${BIN}" && \
    cp "target/release/${BIN}" "/${BIN}"

# The compiled binary, alone, at `/${BIN}`. The runtime stage copies from HERE
# rather than from `builder`, so a caller that already holds the binary can
# replace this whole stage with a directory containing it:
#
#   docker build --build-context bin=<dir holding ${BIN}> ...
#
# A named build context overrides the stage of the same name, which leaves
# `builder` unreachable and skipped. CI does exactly that: it compiles every
# image's binary once, in this same rust:<ver>-slim-trixie toolchain, and feeds
# them in (`mise run image-binaries`). Without the flag this stage is just
# `builder`'s output and the build is the from-source one releases use.
FROM scratch AS bin
ARG BIN=kopiur-controller
COPY --from=builder "/${BIN}" "/${BIN}"

# Pull the official kopia release binary at a pinned version (matches
# docker/Dockerfile.mover so the controller and movers run identical kopia).
FROM debian:trixie-slim AS kopia
ARG KOPIA_VERSION
ARG TARGETARCH
RUN set -eux; \
    test -n "${KOPIA_VERSION}" || { echo "KOPIA_VERSION build arg is required" >&2; exit 1; }; \
    # Normalize the pin: mise/renovate may carry a leading "v" (e.g. "v0.23.1"), \
    # but the release tag is "v<ver>" and the asset is "kopia-<ver>-...". Strip any \
    # leading "v" so both "0.23.1" and "v0.23.1" resolve to the same real URL. \
    KVER="${KOPIA_VERSION#v}"; \
    apt-get update && apt-get install -y --no-install-recommends curl ca-certificates; \
    case "${TARGETARCH}" in \
      amd64) KARCH=x64 ;; \
      arm64) KARCH=arm64 ;; \
      *) echo "unsupported arch ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/kopia.tar.gz \
      "https://github.com/kopia/kopia/releases/download/v${KVER}/kopia-${KVER}-linux-${KARCH}.tar.gz"; \
    tar -xzf /tmp/kopia.tar.gz -C /tmp; \
    install -m 0755 "/tmp/kopia-${KVER}-linux-${KARCH}/kopia" /usr/local/bin/kopia

# Distroless runtime: glibc + CA certs, non-root (uid 65532), no shell.
FROM gcr.io/distroless/cc-debian13:nonroot AS runtime
ARG BIN=kopiur-controller
COPY --from=bin "/${BIN}" /usr/local/bin/app
COPY --from=kopia /usr/local/bin/kopia /usr/local/bin/kopia
ENTRYPOINT ["/usr/local/bin/app"]
