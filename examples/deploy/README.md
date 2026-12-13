<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Deployment templates

Runnable deployment, service, reverse-proxy, and monitoring templates for KeepPeek. Replace every RFC 5737 IP address (`192.0.2.x`, `198.51.100.x`, `203.0.113.x`), `.example` domain, and placeholder credential before deploying.

## Files in this directory

| Template                                                             | Purpose                                                                                             |
| -------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| [docker-compose.yml](docker-compose.yml)                             | Non-root UID `65532` Docker Compose stack plus Linux `hostnet` profile for HomeKit and push ingest. |
| [systemd/keeppeek.service](systemd/keeppeek.service)                 | Hardened non-root Linux systemd service unit with `UMask=0077` and strict path isolation.           |
| [reverse-proxy/Caddyfile](reverse-proxy/Caddyfile)                   | Caddy HTTPS proxy enforcing KeepPeek's strict single-`X-Forwarded-For` trust contract.              |
| [reverse-proxy/nginx.conf](reverse-proxy/nginx.conf)                 | Nginx HTTPS proxy stripping `Forwarded`, `X-Real-IP`, `X-Forwarded-Host`, and `X-Forwarded-Proto`.  |
| [reverse-proxy/traefik.yml](reverse-proxy/traefik.yml)               | Traefik v3 dynamic file provider enforcing the same forwarding-header sanitation rules.             |
| [monitoring/prometheus-alerts.yml](monitoring/prometheus-alerts.yml) | Prometheus scrape snippet and alerting rules verified against KeepPeek's `/metrics` implementation. |

## Docker Compose quickstart

Create the host data directory owned by UID/GID `65532` (the non-root user in the distroless KeepPeek image):

```sh
mkdir -p ./keeppeek-data
sudo chown 65532:65532 ./keeppeek-data
chmod 700 ./keeppeek-data
```

Start the standard bridge container:

```sh
docker compose -f examples/deploy/docker-compose.yml up -d keeppeek
```

On a native Linux host that uses **Apple HomeKit** (mDNS UDP `5353`) or **battery camera push ingest** (FTP `2121`, passive `2122–2150`, SMTP `2525`, and BCUDP UDP), start the `hostnet` profile instead (never run both services against the same `./keeppeek-data` directory):

```sh
docker compose -f examples/deploy/docker-compose.yml --profile hostnet up -d keeppeek-hostnet
```

> **Docker bridge security note:** Default `access.local_networks` includes `172.16.0.0/12`, which overlaps many Docker bridge subnets. Narrow `[access].local_networks` in `config.toml` if sibling containers must not receive automatic Administrator access.

## Reverse-proxy trust contract

KeepPeek enforces one strict forwarding contract when receiving traffic from `[access].trusted_proxies`:

- Exactly **one** `X-Forwarded-For` header containing comma-separated IP addresses (no ports or quotes).
- **Zero** `Forwarded`, `X-Real-IP`, `X-Forwarded-Host`, or `X-Forwarded-Proto` headers.
- Firewall TCP `8081` so remote clients cannot bypass the reverse proxy, and keep `require_secure_remote = true`.

See [Authentication and access control](../../book/src/authentication.md) for full details.
