# Release image: packages a prebuilt static musl binary for ${TARGETARCH}, expected at
# dist/<amd64|arm64>/backup-manager (CI and scripts/build-musl.sh produce it). Nothing is
# compiled here, so each architecture is built natively and only assembled into an image.
# distroless/static provides CA certificates, tzdata, /tmp and a non-root user; no shell.

# Empty, non-root-owned mount points: a new named volume inherits this ownership.
FROM --platform=$BUILDPLATFORM busybox:1.37 AS dirs
RUN mkdir -p /out/state /out/restore

FROM gcr.io/distroless/static-debian12:nonroot
ARG TARGETARCH
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="backup-manager" \
      org.opencontainers.image.description="Source-centric, single-node backup manager built on Rustic" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"
COPY --from=dirs --chown=65532:65532 /out/ /
COPY --chmod=0755 dist/${TARGETARCH}/backup-manager /usr/local/bin/backup-manager
# Container defaults: state and restores on volumes, listen on the container interface
# (publish it on the host's loopback, see examples/compose.yaml). The admin password file
# is still required (BACKUP_ADMIN_PASSWORD_FILE or --admin-password-file).
ENV BACKUP_STATE_DIR=/state \
    BACKUP_RESTORE_ROOT=/restore \
    BACKUP_LISTEN=0.0.0.0:8080
VOLUME ["/state"]
EXPOSE 8080
USER 65532:65532
# The health subcommand reads the same environment (listen address, password file).
HEALTHCHECK --interval=30s --timeout=15s --start-period=30s --retries=3 \
  CMD ["/usr/local/bin/backup-manager", "health"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/backup-manager"]
CMD ["serve"]
