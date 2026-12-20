# SPDX-License-Identifier: AGPL-3.0-only
# zydra's local desktop on a server of yours, reached from your laptop with
# `zydra ssh -p 2222 zydra@SERVER` (or `ssh -t -p 2222 zydra@SERVER zydra`
# from any terminal). Two targets:
#   slim  sshd and zydra: terminals and TUIs.
#   full  slim, plus Xvfb, Firefox ESR and the libraries Electron apps need,
#         so GUI apps open as windows (ZYDRA_GUI=capture) and the launcher's
#         terminal-browser runs. The default target.
# The zydra binary is the release's static musl build for the image's
# architecture, from bin/amd64/zydra and bin/arm64/zydra beside this file
# (.github/workflows/docker.yml fetches them and checks them against the
# release's SHA256SUMS). Settings are environment variables; see
# entrypoint.sh and compose.yaml.
FROM debian:12-slim AS slim
ARG TARGETARCH
ARG VERSION=dev
LABEL org.opencontainers.image.title="zydra" \
      org.opencontainers.image.description="zydra's local desktop on your own server, for zydra ssh" \
      org.opencontainers.image.source="https://github.com/zydra-sh/zydra-client" \
      org.opencontainers.image.licenses="AGPL-3.0-only" \
      org.opencontainers.image.version="${VERSION}"
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
       openssh-server tini ca-certificates procps less \
    && rm -rf /var/lib/apt/lists/* /etc/ssh/ssh_host_*
COPY bin/${TARGETARCH}/zydra /usr/local/bin/zydra
COPY entrypoint.sh /usr/local/bin/zydra-entrypoint
RUN chmod 755 /usr/local/bin/zydra /usr/local/bin/zydra-entrypoint && /usr/local/bin/zydra --version
ENV PUID=1000 PGID=1000 TZ=Etc/UTC SSH_PORT=2222
VOLUME /config
EXPOSE 2222
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --start-interval=1s --retries=3 CMD ["/usr/local/bin/zydra-entrypoint", "health"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/zydra-entrypoint"]

FROM slim AS full
# Xvfb for GUI apps; Firefox ESR as a browser that runs without a GPU; the
# rest is what Electron apps (terminal-browser) link.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
       xvfb xauth x11-utils fonts-dejavu-core firefox-esr \
       libnss3 libatk1.0-0 libatk-bridge2.0-0 libcups2 libdrm2 libgbm1 libxkbcommon0 libxcomposite1 \
       libxdamage1 libxrandr2 libasound2 libpango-1.0-0 libgtk-3-0 libxshmfence1 libxss1 \
    && rm -rf /var/lib/apt/lists/*
ENV ZYDRA_GUI=capture
