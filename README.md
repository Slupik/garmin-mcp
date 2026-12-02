# garmin-mcp

An MCP server that lets an AI assistant (Claude, ChatGPT or any other MCP client) read **your own** Garmin Connect data: daily activity, sleep and recovery, trends, workouts, strength sets and logged nutrition. It uses only Garmin's official, read-only **Garmin Connect Personal API** and a personal API key. It never asks for your Garmin password.

It is a single static Rust binary. Run it on your computer for desktop clients, or on a small server behind an authenticating proxy for web and mobile clients.

> Unofficial project, not affiliated with or endorsed by Garmin. Garmin and Garmin Connect are trademarks of Garmin Ltd.

## Is this for you?

**Good fit if you:**

- wear a Garmin device and your data syncs to Garmin Connect;
- can create a key in [Garmin Connect Personal API settings](https://connect.garmin.com/app/settings/personalApiToken);
- want to ask questions in natural language, for example "How did I sleep this week compared with last month?", "Did I reach my step goal on weekdays in November?", "Show the sets and heart rate from yesterday's strength workout", or "How much protein did I log compared with my target?";
- prefer a small, auditable server that only reads data and keeps nothing outside your own machine or server.

**Not a fit if you:**

- want to write to Garmin Connect: upload workouts, log food, change settings. This server is read-only;
- need several Garmin accounts or a coaching platform. One server process serves one API key, which means one account;
- cannot get a Personal API key. This server does not use the unofficial Garmin Connect web login or scraping;
- need the Garmin Health API or the Connect Developer Program for a commercial app;
- want live data during an activity. Data appears after the watch syncs to Garmin Connect.

## What it provides

Nine tools, each described for the model so it can choose the right one. The [tool contract](docs/contract.md) defines arguments, result fields, units, pagination and trend statistics.

| Tool | Use |
| --- | --- |
| `garmin_day` | One day at a glance: steps and goal, intensity minutes, calories, resting HR, stress, Body Battery, hydration |
| `garmin_recovery` | Last night's sleep with HRV, resting HR, overnight SpO₂ and Body Battery context |
| `garmin_trends` | Up to six metrics over a week, a month or a custom range: averages, medians, goal days, change |
| `garmin_wellness_detail` | One wellness dataset in detail, such as all-day heart rate, stress, weigh-ins or sleep stages |
| `garmin_nutrition` | Logged calories and macros against Garmin targets, meals and food entries |
| `garmin_activities` | Search workouts by date, sport, text, distance and Garmin's other search filters |
| `garmin_activity` | One activity, or the structured workout followed during it |
| `garmin_strength_sets` | Work and rest sets from the watch's FIT file, with reps, weight and heart rate per set |
| `garmin_reference` | Profile settings, HR zones, Fitness Age, cycle data and valid activity type keys |

Results stay compact to save model context. Missing data is reported as missing, never as zero. Long results are paged with signed cursors.

## How it works

- The server exchanges the Personal API key for a Garmin token (JWT) held only in memory. The key is read from the environment or a private env file.
- Garmin responses and FIT files are cached on disk (private directory, size-limited, shorter TTL for today's data), so repeated questions do not hit Garmin again.
- Two transports: **stdio** for local clients, and **stateless Streamable HTTP** at `/mcp` for remote clients. HTTP mode binds to loopback only and has **no authentication of its own**. Remote use needs a proxy in front; see [DEPLOY.md](DEPLOY.md).
- Supported MCP protocol versions: `2026-07-28` (`server/discover`), `2025-11-25` and `2025-06-18` (`initialize`).
- The tools are built on 28 GET operations documented in Garmin's [Personal API Swagger docs](https://developer.garmin.com/gc-developer-program/personal/swagger-docs/).

Your health data goes from Garmin to this server and from there to your AI client. Whether the client provider stores it depends on that client's settings.

## Quick start (local)

Requirements: Rust 1.85 or newer and a Garmin Personal API key. Python 3 is needed only for the tests.

```sh
git clone https://github.com/Slupik/garmin-mcp.git
cd garmin-mcp
cargo build --release --locked
printf 'GARMIN_PERSONAL_API_KEY=%s\n' 'paste-your-key' > .env   # .env is git-ignored
chmod 600 .env
```

Add it to Claude Code:

```sh
claude mcp add garmin -- "$PWD/target/release/garmin-mcp" --env-file "$PWD/.env"
```

Or to any client that takes a JSON config (Claude Desktop, Cursor and others), with absolute paths:

```json
{
  "mcpServers": {
    "garmin": {
      "command": "/absolute/path/to/garmin-mcp/target/release/garmin-mcp",
      "args": ["--env-file", "/absolute/path/to/garmin-mcp/.env"]
    }
  }
}
```

Then ask something like "Use garmin_day for today". If the key is wrong or expired, the tools return `key_invalid` with a link to the key settings.

Set `GARMIN_TIMEZONE` to your own timezone; the default is `Europe/Warsaw`.

## Configuration

Command line: `garmin-mcp [--stdio | --http 127.0.0.1:PORT] [--env-file PATH] [--allowed-host HOST]`. Stdio is the default. Settings come from the environment or from `--env-file`; the environment wins.

| Setting | Default | Purpose |
| --- | --- | --- |
| `GARMIN_PERSONAL_API_KEY` | | Garmin Personal API key (required) |
| `GARMIN_PERSONAL_API_BASE_URL` | `https://personal.connectapi.garmin.com` | Select the official global or China origin. Loopback origins are available for local mocks. |
| `GARMIN_TIMEZONE` | `Europe/Warsaw` | IANA timezone used for resolving omitted dates |
| `GARMIN_CACHE_DIR` | `$XDG_CACHE_HOME/garmin-mcp` or `~/.cache/garmin-mcp` | Private directory on a filesystem with extended attributes |
| `GARMIN_CACHE_MAX_BYTES` | `5000000000` | Shared JSON and FIT size threshold |
| `GARMIN_CACHE_TARGET_BYTES` | `4000000000` | Size to reach during cleanup, including the pending write |
| `GARMIN_CACHE_HISTORY_TTL_SECONDS` | `86400` | TTL for historical responses |
| `GARMIN_CACHE_TODAY_TTL_SECONDS` | `300` | Shorter TTL for reads that include today |
| `GARMIN_FIT_ZIP_MAX_BYTES` | `8388608` | Compressed download ceiling, which may be lowered |
| `GARMIN_FIT_MAX_BYTES` | `25165824` | Extracted FIT ceiling, which may be lowered |

`--allowed-host` adds a public hostname that HTTP mode accepts in the `Host` header, in addition to loopback. Repeat it for several names.

### Cache and limits

Cache entries contain the Garmin JSON or the verified raw FIT. The directory uses mode `0700` and files use mode `0600`. Entries are partitioned by Garmin origin, credential and normalized request. A shared lock covers reads, admission and atomic replacement. Once a pending write reaches the maximum, expired entries are removed before the least recently used entries. The service returns the response directly if the cache cannot admit it.

FIT extraction and parsing use one processing slot across both transports. A FIT file may contain up to 25,000 sets and 1,000,000 valid heart-rate readings. Time intervals use `[start, end)` and the session totals preserve FIT weight precision. Three simultaneous calls with near-limit FIT files fit in 128 MiB of memory.

## Remote use

Web and mobile clients, such as Claude or ChatGPT custom connectors, need the server on a public HTTPS address. [DEPLOY.md](DEPLOY.md) covers building a Linux binary, running it as a service and putting an authenticating proxy in front.

## Development

The Python tests start local mocks of the Garmin API and generate synthetic FIT files, so they need no Garmin account or network access. The Rust commands use the lockfile; add `--offline` once the dependencies are downloaded.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
python3 -m unittest discover -s scripts
python3 tests/offline.py
```

To read the API specification offline, extract it from Garmin's published Swagger UI with Python 3. The script writes `api/openapi.json`, which git ignores:

```sh
python3 scripts/extract_swagger.py
```

The repository does not include that file. Garmin's [Terms of Use](https://www.garmin.com/en-US/legal/terms-of-use/) do not allow the content of its websites, including the API documentation, to be copied or published elsewhere without Garmin's written permission. Each user can still download it for personal use.

The Linux memory benchmark runs three simultaneous calls against ZIP and FIT sizes close to the configured limits, under a 128 MiB container limit without network access. It needs a built release binary in `dist/` (see [DEPLOY.md](DEPLOY.md)) and the Linux/amd64 Python image available locally. It reports the server process peak RSS and the container memory peak.

```sh
fixture_dir=$(mktemp -d)
python3 tests/memory_linux.py --make "$fixture_dir/fit.zip"
docker run --rm --pull=never --platform linux/amd64 --network=none \
  --memory=128m --memory-swap=128m \
  --mount "type=bind,source=$PWD,target=/work,readonly" \
  --mount "type=bind,source=$fixture_dir,target=/fixtures,readonly" \
  --workdir /work --env GARMIN_TEST_BINARY=/work/dist/garmin-mcp \
  python:3.13-slim python3 -B tests/memory_linux.py --run /fixtures/fit.zip
```

## Status

A personal project, used daily by its author. It follows Garmin's published Personal API, which Garmin may change. Issues and pull requests are welcome; changes to the tool contract should update [docs/contract.md](docs/contract.md) and the offline tests.

## License

[MIT](LICENSE)
