mod cache;
mod garmin;
mod mcp;
mod result;
mod tools;

use std::{net::SocketAddr, sync::Arc};

const API: &str = "https://personal.connectapi.garmin.com";

#[tokio::main(worker_threads = 2)]
async fn main() {
    if let Err(message) = run().await {
        eprintln!("garmin-mcp: {message}");
        std::process::exit(1);
    }
}

async fn run() -> std::result::Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut address = None::<SocketAddr>;
    let mut allowed_hosts = Vec::new();
    let mut env_file = None;
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--stdio" => {
                address = None;
            }
            "--http" => {
                address = Some(
                    args.next()
                        .ok_or("--http requires a loopback socket address")?
                        .parse()
                        .map_err(|_| "Invalid --http socket address")?,
                )
            }
            "--allowed-host" => {
                allowed_hosts.push(args.next().ok_or("--allowed-host requires a hostname")?)
            }
            "--env-file" => env_file = Some(args.next().ok_or("--env-file requires a path")?),
            "--version" | "-V" => {
                println!("garmin-mcp {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                println!(
                    "garmin-mcp [--stdio | --http 127.0.0.1:PORT] [--env-file PATH] [--allowed-host HOST]"
                );
                return Ok(());
            }
            _ => return Err(format!("Unknown option {flag}")),
        }
    }
    let mut settings = std::collections::BTreeMap::new();
    if let Some(file) = env_file {
        for entry in dotenvy::from_path_iter(file).map_err(|_| "Cannot read --env-file")? {
            let (key, value) = entry.map_err(|_| "Invalid --env-file entry")?;
            settings.insert(key, value);
        }
    }
    let setting = |name| {
        std::env::var(name)
            .ok()
            .or_else(|| settings.get(name).cloned())
    };
    let bytes = |name, default| {
        setting(name)
            .map(|value| value.parse::<u64>().map_err(|_| format!("Invalid {name}")))
            .unwrap_or(Ok(default))
    };
    let cache = cache::Cache::new(
        setting("GARMIN_CACHE_DIR")
            .map(Into::into)
            .unwrap_or_else(cache::default_dir),
        bytes("GARMIN_CACHE_MAX_BYTES", 5_000_000_000)?,
        bytes("GARMIN_CACHE_TARGET_BYTES", 4_000_000_000)?,
        bytes("GARMIN_CACHE_HISTORY_TTL_SECONDS", 86_400)?,
        bytes("GARMIN_CACHE_TODAY_TTL_SECONDS", 300)?,
    )
    .map_err(|error| error.to_string())?;
    let timezone = setting("GARMIN_TIMEZONE")
        .unwrap_or_else(|| "Europe/Warsaw".into())
        .parse()
        .map_err(|_| "Invalid GARMIN_TIMEZONE (use an IANA timezone)")?;
    let key = setting("GARMIN_PERSONAL_API_KEY")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let cursor_key = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_bytes()),
        b"garmin-mcp cursor signing v1",
    );
    let garmin = garmin::Garmin::new(
        &setting("GARMIN_PERSONAL_API_BASE_URL").unwrap_or_else(|| API.into()),
        key,
        cache,
    )
    .map_err(|error| error.message)?;
    let fit_limit = |name, ceiling: usize| {
        let value = bytes(name, ceiling as u64)?;
        if value == 0 || value > ceiling as u64 {
            return Err(format!("{name} must be between 1 and {ceiling} bytes"));
        }
        Ok(value as usize)
    };
    let fit = tools::FitLimits {
        zip: fit_limit("GARMIN_FIT_ZIP_MAX_BYTES", tools::FitLimits::ZIP_CEILING)?,
        extracted: fit_limit("GARMIN_FIT_MAX_BYTES", tools::FitLimits::EXTRACTED_CEILING)?,
    };
    let server = Arc::new(mcp::Server {
        tools: tools::Tools::new(garmin, timezone, cursor_key.as_ref(), fit),
        allowed_hosts,
        requests: tokio::sync::Semaphore::new(4),
    });
    if let Some(address) = address {
        if !address.ip().is_loopback() {
            return Err("--http must bind to loopback".into());
        }
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|e| e.to_string())?;
        axum::serve(listener, mcp::router(server))
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
            .map_err(|e| e.to_string())
    } else {
        mcp::stdio(server).await.map_err(|e| e.to_string())
    }
}
