//! Soroban2API: serve a Soroban contract's functions as HTTP endpoints.
//!
//! Routes are declared in the contract with `contractmeta!()`:
//!
//! ```ignore
//! contractmeta!(key = "hello/:to", val = "GET");
//! ```
//!
//! makes `GET /hello/claude` call `hello(to: "claude")` and return the result as JSON.

mod contract;
mod convert;
mod routes;
mod rpc;
mod server;

use std::{net::SocketAddr, path::{Path, PathBuf}, sync::Arc};

use anyhow::{bail, Context, Result};
use clap::Parser;

use contract::{ContractInfo, Target};

#[derive(Parser)]
#[command(version, about)]
#[command(after_help = "The contract to serve is set by CONTRACT_ADDRESS_OR_HASH in .env:\n\
    a contract address (C...), a WASM hash (hex) or a contract ID (hex).\n\
    With a WASM hash, endpoints are served per contract at /{contract}/...")]
struct Args {
    /// Read the WASM from a local file instead of the network
    /// (CONTRACT_ADDRESS_OR_HASH, if set, must then be the contract address to call).
    #[arg(long, env = "SOROBAN2API_WASM")]
    wasm: Option<PathBuf>,

    /// Stellar RPC endpoint.
    #[arg(long, env = "SOROBAN2API_RPC_URL", default_value = "https://soroban-testnet.stellar.org")]
    rpc_url: String,

    /// Address to listen on.
    #[arg(long, env = "SOROBAN2API_LISTEN", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
}

/// The signing key. Read only from the `.env` file, never from the process
/// environment, so it can't leak in from a shell profile or CI variable.
const SECRET_VAR: &str = "SOROBAN2API_SOURCE_SECRET";
const ENV_FILE: &str = ".env";
/// The contract to serve, set in `.env`.
const TARGET_VAR: &str = "CONTRACT_ADDRESS_OR_HASH";

/// Loads `./.env`. Its other settings (`CONTRACT_ADDRESS_OR_HASH`,
/// `SOROBAN2API_*`) act like environment variables (real ones take
/// precedence); the signing key is returned.
fn load_env_file() -> Result<Option<String>> {
    if std::env::var_os(SECRET_VAR).is_some() {
        tracing::warn!("ignoring {SECRET_VAR} from the environment; put it in {ENV_FILE} instead");
    }
    let path = Path::new(ENV_FILE);
    if !path.exists() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)?;
        // Only actionable for a file we own and can change. Mounted secrets
        // (Docker, Cloud Run, Kubernetes) are read-only, e.g. 0444, so skip
        // files without the owner-write bit.
        // SAFETY: getuid() has no preconditions and cannot fail.
        let ours = meta.uid() == unsafe { libc::getuid() };
        let editable = meta.mode() & 0o200 != 0;
        if ours && editable && meta.mode() & 0o077 != 0 {
            tracing::warn!("{ENV_FILE} is readable by other users; run `chmod 600 {ENV_FILE}`");
        }
    }
    let mut secret = None;
    for item in dotenvy::from_path_iter(path).with_context(|| format!("reading {ENV_FILE}"))? {
        let (key, value) = item.with_context(|| format!("parsing {ENV_FILE}"))?;
        if key == SECRET_VAR {
            secret = Some(value).filter(|v| !v.trim().is_empty());
        } else if std::env::var_os(&key).is_none() {
            // Still single-threaded: no runtime has started yet.
            std::env::set_var(&key, &value);
        }
    }
    Ok(secret)
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "soroban2api=info".into()),
        )
        .init();
    // Before parsing args (they read SOROBAN2API_* vars) and before any threads start.
    let secret = load_env_file()?;
    let args = Args::parse();
    tokio::runtime::Runtime::new()?.block_on(run(args, secret))
}

async fn run(args: Args, secret: Option<String>) -> Result<()> {
    let mut rpc = rpc::Rpc::new(&args.rpc_url);
    if let Some(secret) = &secret {
        rpc = rpc.with_signer(secret).await.with_context(|| format!("{SECRET_VAR} in {ENV_FILE}"))?;
    }
    match rpc.signer() {
        Some(s) => tracing::info!("writes are submitted, signed by {} (key from {ENV_FILE})", s.address()),
        None => tracing::info!("read-only: no {SECRET_VAR} in {ENV_FILE}, so non-GET routes answer 501"),
    }

    let configured = std::env::var(TARGET_VAR).ok().filter(|v| !v.trim().is_empty());
    let (target, wasm) = match (&args.wasm, configured) {
        (Some(path), configured) => {
            let wasm = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            let target = match configured {
                Some(c) => Target::Contract(contract::parse_contract_id(&c).with_context(|| format!("{TARGET_VAR} in {ENV_FILE}"))?),
                None => Target::Wasm,
            };
            (target, wasm)
        }
        (None, Some(input)) => contract::load_from_network(&rpc, &input)
            .await
            .with_context(|| format!("loading {TARGET_VAR}={input}"))?,
        (None, None) => bail!(
            "no contract to serve: set {TARGET_VAR} in {ENV_FILE} to a contract address (C...) or WASM hash \
             (see .env.example)"
        ),
    };

    let info = ContractInfo::from_wasm(&wasm)?;
    tracing::info!("WASM {}", hex::encode(info.wasm_hash));
    let routes = routes::build_routes(&info.meta, &info.spec);
    if routes.is_empty() {
        bail!("the contract declares no routes; add e.g. contractmeta!(key = \"hello/:to\", val = \"GET\")");
    }

    let app = server::router(target, info.spec, routes, Arc::new(rpc));
    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    tracing::info!("listening on http://{}  (route list at /_routes)", args.listen);
    axum::serve(listener, app).await?;
    Ok(())
}
