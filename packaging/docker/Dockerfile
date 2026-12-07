FROM --platform=$BUILDPLATFORM ubuntu:24.04 AS release
ARG TARGETARCH
WORKDIR /release
COPY tm-linux-* licenses.tar.gz ./
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) asset=tm-linux-x86_64 ;; \
      arm64) asset=tm-linux-arm64 ;; \
      *) echo "Unsupported Linux architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    printf '%s  %s\n' "$(cat "$asset.sha256")" "$asset" | sha256sum --check --strict -; \
    install -D -m 0755 "$asset" /out/tm; \
    mkdir -p /out/licenses; \
    tar -xzf licenses.tar.gz -C /out/licenses

FROM ubuntu:24.04
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git openssh-client tini \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 --shell /bin/bash team-machine \
    && install -d -o team-machine -g team-machine /workspace
COPY --from=release /out/tm /usr/local/bin/tm
COPY --from=release /out/licenses/ /usr/share/doc/team-machine/

ENV HOME=/home/team-machine
WORKDIR /workspace
USER team-machine
EXPOSE 7777
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/tm"]
CMD ["daemon", "serve", "--bind", "eth0"]
