# Deploying garmin-mcp

You need this only for web or mobile clients, such as Claude or ChatGPT custom connectors, which reach MCP servers over public HTTPS. Desktop clients and Claude Code can run the server locally over stdio; see the [README](README.md).

## Before you start: security

The server has **no authentication of its own**. Anyone who can reach `/mcp` can read your health data. The server therefore:

- binds only to a loopback address (`--http 127.0.0.1:PORT`) and refuses anything else;
- rejects requests whose `Host` header is neither loopback nor a name given with `--allowed-host`.

Everything public must go through a proxy that authenticates the user. Hosted MCP clients sign in with OAuth, so the proxy has to offer an OAuth flow these clients can discover. Basic auth, a secret URL or an IP allowlist is not enough on its own.

## 1. Build a Linux binary

The binary is static (musl), so it runs on any x86-64 Linux distribution without extra libraries. Build it on your computer; small servers often lack the memory to compile Rust.

Requirements: the `x86_64-unknown-linux-musl` Rust target, [Zig](https://ziglang.org/) and [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild).

```sh
rustup target add x86_64-unknown-linux-musl
cargo install --locked cargo-zigbuild
scripts/build-release.sh
cd dist && shasum -c garmin-mcp.sha256
```

The script writes `dist/garmin-mcp` and its checksum after checking that the file is a static x86-64 executable.

For an ARM server (Raspberry Pi 4/5, Ampere, Graviton), build `aarch64` instead. The release check in the script is specific to x86-64, so call `cargo zigbuild` directly:

```sh
rustup target add aarch64-unknown-linux-musl
cargo zigbuild --release --locked --target aarch64-unknown-linux-musl
# target/aarch64-unknown-linux-musl/release/garmin-mcp
```

If the server has 2 GB of RAM or more, `cargo build --release --locked` on the server also works.

## 2. Install it as a service

These steps assume a Linux server with systemd. Run them as root.

```sh
useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --user-group garmin-mcp
install -o root -g root -m 0755 garmin-mcp /usr/local/bin/garmin-mcp
install -d -o root -g root -m 0700 /etc/garmin-mcp
( umask 077; read -rsp 'Garmin Personal API key: ' key; echo
  printf 'GARMIN_PERSONAL_API_KEY=%s\n' "$key" > /etc/garmin-mcp/garmin.env )
```

`/etc/garmin-mcp/garmin.env` stays readable by root only. systemd passes a copy to the service with `LoadCredential`. Create `/etc/systemd/system/garmin-mcp.service`, replacing `mcp-garmin.example.com` and the timezone:

```ini
[Unit]
Description=Garmin MCP server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=garmin-mcp
Group=garmin-mcp
LoadCredential=garmin.env:/etc/garmin-mcp/garmin.env
CacheDirectory=garmin-mcp
CacheDirectoryMode=0700
Environment=GARMIN_CACHE_DIR=/var/cache/garmin-mcp
Environment=GARMIN_CACHE_MAX_BYTES=1000000000
Environment=GARMIN_CACHE_TARGET_BYTES=800000000
Environment=GARMIN_TIMEZONE=Europe/Warsaw
ExecStart=/usr/local/bin/garmin-mcp --env-file ${CREDENTIALS_DIRECTORY}/garmin.env --http 127.0.0.1:18201 --allowed-host mcp-garmin.example.com
# The server shuts down gracefully on SIGINT.
KillSignal=SIGINT
UMask=0077
Restart=on-failure
RestartSec=5s

MemoryMax=128M
TasksMax=64

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
SystemCallFilter=@system-service

[Install]
WantedBy=multi-user.target
```

```sh
systemctl daemon-reload
systemctl enable --now garmin-mcp
journalctl -u garmin-mcp -n 20
```

Notes:

- The cache directory must be on a filesystem with user extended attributes (ext4, xfs and btrfs have them). Lower the cache limits to fit your disk; the defaults are 5 GB and 4 GB.
- 128 MiB is enough for three simultaneous calls with large FIT files.
- Other users on the same server can reach a loopback port too. On a shared machine, block the port for everyone but the proxy, for example with an `owner` match in your firewall.

Check it locally:

```sh
curl -s -X POST http://127.0.0.1:18201/mcp \
  -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"check","version":"1"}}}'
```

## 3. Publish it behind authentication

Pick one approach. In each case, pass the public hostname with `--allowed-host` if the proxy forwards it in the `Host` header.

### Cloudflare Tunnel and Cloudflare Access (no open ports)

This is the author's setup, and it suits servers without a public IPv4 address or with only a few forwarded ports.

1. In Cloudflare Zero Trust, create a self-hosted Access application for `mcp-garmin.example.com` with a policy that allows only you, and enable **Managed OAuth** for it so MCP clients can sign in.
2. Run `cloudflared` on the server with an ingress rule that points the hostname at `http://127.0.0.1:18201`. Add `originRequest.access` with `required: true` and the application's AUD tag, so `cloudflared` also rejects requests without a valid Access token.
3. Check from outside: `curl -si https://mcp-garmin.example.com/mcp` should return `401` with a `www-authenticate` header that points to OAuth metadata.

### Your own reverse proxy

On a server with a public IP, put Caddy, nginx or Traefik in front for TLS, and an OAuth-capable authentication layer that supports the MCP authorization flow (OAuth 2.1 with discovery and dynamic client registration). Check your MCP client's documentation for what it supports. Forward only `/mcp` to `127.0.0.1:18201`.

### Private network only

If all your devices are on a private network (Tailscale, WireGuard), you can expose the port only there and skip public hosting. Hosted connectors on claude.ai or chatgpt.com cannot reach a private network, so this works only with clients running on your own devices.

## 4. Connect a client

Add a custom connector with the URL `https://mcp-garmin.example.com/mcp`. In Claude: Settings → Connectors → Add custom connector. The client opens the proxy's sign-in page the first time.

## Updates and key rotation

- New version: build again, `install` the binary over `/usr/local/bin/garmin-mcp`, then `systemctl restart garmin-mcp`.
- Expired or revoked key: the tools return `key_invalid`. Create a new key in [Garmin Connect](https://connect.garmin.com/app/settings/personalApiToken), write it to `/etc/garmin-mcp/garmin.env` as in step 2, and restart the service.

## Notes for specific hosts

### Mikrus

[Mikrus](https://mikr.us) is a small Polish VPS (unprivileged LXC container, Ubuntu). The author runs garmin-mcp there with the unit above, including the stricter hardening options, and publishes it through Cloudflare Tunnel:

- The shared IPv4 forwards only a few high ports and standard ports work only over IPv6, so an outbound tunnel is simpler than a public reverse proxy.
- The small plans have little RAM, so build the binary on your own computer and copy it with `scp -P <your SSH port> dist/garmin-mcp user@<server>.mikrus.xyz:`.
- The root filesystem supports extended attributes, so the default cache directory works.

### Docker and platforms that run containers

There is no official image. If you build one, keep the server on loopback inside the same network namespace as the authenticating proxy, mount the cache on a volume with extended attributes, and pass the key as a secret rather than a build argument.

### The author's `deploy.sh`

`deploy.sh` in this repository is the author's wrapper around a script in a private infrastructure repository. You do not need it.
