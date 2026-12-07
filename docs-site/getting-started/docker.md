---
title: Run with Docker
description: Build and run the Team Machine Linux daemon in Docker.
order: 4
---

The Docker image runs `tm daemon serve` as a non-root user on Linux x86-64 and ARM64. From a Team Machine source checkout, download the published Linux binaries and their checksums.

```sh
version=v0.1.0
mkdir -p release-assets
curl -fsS --output-dir release-assets --remote-name-all \
  "https://teammachine.sh/releases/$version/{tm-linux-x86_64,tm-linux-x86_64.sha256,tm-linux-arm64,tm-linux-arm64.sha256,licenses.tar.gz}" && \
docker buildx build --load -t team-machine:local \
  -f packaging/docker/Dockerfile ./release-assets
```

Mount a named volume for the daemon's state, settings and provider sign-ins. The daemon listens on the container's `eth0` interface, and the published port is available on the Docker host's loopback address.

```sh
docker run -d --name team-machine --restart unless-stopped \
  -p 127.0.0.1:7777:7777 \
  --mount type=volume,source=team-machine-home,target=/home/team-machine \
  team-machine:local
curl -fsS http://127.0.0.1:7777/health
```

The daemon creates a bearer token on its first start and saves it at `/home/team-machine/.team-machine/serve-token`. Requests to the HTTP API require that token. For example, read the daemon version from the Docker host.

```sh
token=$(docker exec team-machine cat /home/team-machine/.team-machine/serve-token)
curl -fsS -H "Authorization: Bearer $token" http://127.0.0.1:7777/api/version
```

To run coding sessions, install your provider CLI in a derived image and sign in inside the running container. Mount your project into `/workspace` with permissions for the container user (UID `10001`).

To update, download the new release assets, rebuild and recreate the container with the same volume. The volume keeps your state and sign-ins.
