# M0 smoke-test image: packages a prebuilt static musl binary (scripts/build-musl.sh).
# The release pipeline (M6) will build per-arch binaries in CI and publish multi-arch images.
# distroless/static provides CA certificates, tzdata, /tmp and a non-root user; no shell.
FROM gcr.io/distroless/static-debian12:nonroot
ARG TARGETARCH
COPY dist/${TARGETARCH}/backup-manager /usr/local/bin/backup-manager
USER nonroot
ENTRYPOINT ["/usr/local/bin/backup-manager"]
