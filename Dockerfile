# metamuse as a container. Packages a binary built outside it: CI builds the
# static musl binary per architecture (the `linux-build` job) and builds this
# with dist/ as the context, holding <arch>/metamuse, the same binaries a
# release attaches. By hand: `docker build -f Dockerfile dist`.

# rustls-platform-verifier needs a system trust store on Linux and does not
# fall back to compiled-in roots; without this, no source can be reached.
# Pinned by digest, so the roots it trusts change only in a reviewed commit. A
# stage of its own because Dependabot's docker updates read FROM lines only,
# not COPY --from.
FROM gcr.io/distroless/static:latest@sha256:4c2cd1dee442c9a99924a378c7c126fac8fef14771579ef567c3f2bdd7a5122a AS certs

FROM scratch

ARG TARGETARCH

COPY --from=certs /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt

COPY ${TARGETARCH}/metamuse /metamuse

# An empty directory the image's user can write to, which a new volume mounted
# there takes its ownership from.
COPY --from=certs --chown=65532:65532 /home/nonroot /data

EXPOSE 8080
ENV BIND_ADDR=0.0.0.0:8080
ENV DATABASE_PATH=/data/metamuse.db

USER 65532:65532

LABEL org.opencontainers.image.title="metamuse"
LABEL org.opencontainers.image.licenses="MIT"
LABEL org.opencontainers.image.source="https://github.com/radiosilence/metamuse"

ENTRYPOINT ["/metamuse"]
CMD ["serve"]
