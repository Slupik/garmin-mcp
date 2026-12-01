# garmin-mcp

A Rust MCP server for your own health and activity data from the read-only Garmin Connect Personal API. The [tool contract](docs/contract.md) defines the nine tools, dates, result statuses, pagination, and trend statistics.

The [OpenAPI snapshot](api/openapi.json) contains all 28 documented GET operations, including daily VO₂ max. Regenerate it with Python 3 when Garmin updates the published Swagger UI.

~~~sh
python3 scripts/extract_swagger.py
~~~

## Run locally

Create a key in [Garmin Connect Personal API settings](https://connect.garmin.com/app/settings/personalApiToken). Pass it to the process as `GARMIN_PERSONAL_API_KEY` or put it in a private environment file and pass `--env-file PATH`. The process exchanges the key for a JWT held in memory.

~~~sh
cargo build --locked
target/debug/garmin-mcp --stdio
target/debug/garmin-mcp --http 127.0.0.1:18203
~~~

Stdio is the default. Stateless Streamable HTTP serves `/mcp`, accepts `server/discover` for MCP `2026-07-28`, and accepts `initialize` for `2025-11-25` and `2025-06-18`. HTTP binds to loopback. For remote access, put an authenticating reverse proxy in front of it and provide the proxy's public hostname with `--allowed-host HOST` if it forwards that hostname.

| Setting | Default | Purpose |
| --- | --- | --- |
| `GARMIN_PERSONAL_API_KEY` | | Garmin Personal API key |
| `GARMIN_PERSONAL_API_BASE_URL` | `https://personal.connectapi.garmin.com` | Select the official global or China origin. Loopback origins are available for local mocks. |
| `GARMIN_TIMEZONE` | `Europe/Warsaw` | IANA timezone used for resolving omitted dates |
| `GARMIN_CACHE_DIR` | `$XDG_CACHE_HOME/garmin-mcp` or `~/.cache/garmin-mcp` | Private directory on a filesystem with extended attributes |
| `GARMIN_CACHE_MAX_BYTES` | `5000000000` | Shared JSON and FIT size threshold |
| `GARMIN_CACHE_TARGET_BYTES` | `4000000000` | Size to reach during cleanup, including the pending write |
| `GARMIN_CACHE_HISTORY_TTL_SECONDS` | `86400` | TTL for historical responses |
| `GARMIN_CACHE_TODAY_TTL_SECONDS` | `300` | Shorter TTL for reads that include today |
| `GARMIN_FIT_ZIP_MAX_BYTES` | `8388608` | Compressed download ceiling, which may be lowered |
| `GARMIN_FIT_MAX_BYTES` | `25165824` | Extracted FIT ceiling, which may be lowered |

Cache entries contain the Garmin JSON or the verified raw FIT. The directory uses mode `0700` and files use mode `0600`. Entries are partitioned by Garmin origin, credential and normalized request. A shared lock covers reads, admission and atomic replacement. Once a pending write reaches the maximum, expired entries are removed before the least recently used entries. The service returns the response directly if the cache cannot admit it.

FIT extraction and parsing use one processing slot across both transports. A FIT file may contain up to 25,000 sets and 1,000,000 valid heart-rate readings. Time intervals use `[start, end)` and the session totals preserve FIT weight precision.

## Verify and package

The Python tests start local mocks and generate synthetic FIT files. The Rust build and test commands use the lockfile. Use `--offline` once the Rust dependencies are available locally.

~~~sh
cargo fmt --check
cargo clippy --locked --offline --all-targets -- -D warnings
cargo build --locked --offline
python3 -m unittest discover -s scripts
python3 tests/offline.py
~~~

Build for Linux x86-64 from macOS or Linux with the `x86_64-unknown-linux-musl` Rust target, Zig, and `cargo-zigbuild`. The script checks the ELF architecture and verifies that the file has no dynamic interpreter or shared-library dependency before writing the checksum.

~~~sh
scripts/build-release.sh --offline
cd dist
shasum -c garmin-mcp.sha256
~~~

The Linux benchmark exercises three simultaneous calls against ZIP and FIT sizes close to the configured limits. With the Linux/amd64 Python image available locally, run it without external network access under a 128 MiB container limit. The benchmark reports the server process peak RSS and the container memory peak.

~~~sh
fixture_dir=$(mktemp -d)
python3 tests/memory_linux.py --make "$fixture_dir/fit.zip"
docker run --rm --pull=never --platform linux/amd64 --network=none \
  --memory=128m --memory-swap=128m \
  --mount "type=bind,source=$PWD,target=/work,readonly" \
  --mount "type=bind,source=$fixture_dir,target=/fixtures,readonly" \
  --workdir /work --env GARMIN_TEST_BINARY=/work/dist/garmin-mcp \
  python:3.13-slim python3 -B tests/memory_linux.py --run /fixtures/fit.zip
~~~

## Deploy to production

Copy `deploy.example.sh` to `deploy.sh`, which git ignores, and put your own deploy steps in it.
