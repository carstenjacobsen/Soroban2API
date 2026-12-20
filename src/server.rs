//! The HTTP side: one axum route per `contractmeta!()` route.

use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

use axum::{
    body::Bytes,
    extract::{Query, RawPathParams},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, on, MethodFilter, MethodRouter},
    Json, Router,
};
use serde_json::{json, Value};
use stellar_xdr::curr::{ScSpecTypeDef, ScVal};

use crate::{
    contract::{contract_address, parse_contract_id, Spec, Target},
    convert,
    routes::Route,
    rpc::{CallError, Outcome, Rpc},
};

/// Response header carrying the hash of a submitted transaction.
pub const TX_HASH_HEADER: &str = "x-stellar-tx-hash";

/// Path parameter that carries the contract ID when serving a WASM hash.
const CONTRACT_PARAM: &str = "__contract";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runs a contract function: simulated when `write` is false, submitted
/// on-chain when it is true.
pub trait Invoker: Send + Sync + 'static {
    fn invoke<'a>(
        &'a self,
        contract: [u8; 32],
        function: &'a str,
        args: Vec<ScVal>,
        write: bool,
    ) -> BoxFuture<'a, Result<Outcome, CallError>>;

    /// The account that signs writes, if any (strkey).
    fn signer_address(&self) -> Option<String> {
        None
    }
}

/// Address arguments can say `signer` to mean the account that signs writes.
pub const SIGNER_ALIAS: &str = "signer";

impl Invoker for Rpc {
    fn invoke<'a>(
        &'a self,
        contract: [u8; 32],
        function: &'a str,
        args: Vec<ScVal>,
        write: bool,
    ) -> BoxFuture<'a, Result<Outcome, CallError>> {
        Box::pin(Rpc::invoke(self, contract_address(contract), function, args, write))
    }

    fn signer_address(&self) -> Option<String> {
        self.signer().map(|s| s.address())
    }
}

struct AppState {
    target: Target,
    spec: Spec,
    invoker: Arc<dyn Invoker>,
}

pub fn router(target: Target, spec: Spec, routes: Vec<Route>, invoker: Arc<dyn Invoker>) -> Router {
    let state = Arc::new(AppState { target, spec, invoker });
    let prefix = match target {
        Target::Contract(_) => String::new(),
        Target::Wasm => format!("/{{{CONTRACT_PARAM}}}"),
    };

    // Group by path so GET and POST on the same path share one MethodRouter.
    let mut by_path: HashMap<String, MethodRouter> = HashMap::new();
    for route in &routes {
        let filter = match route.method.parse::<Method>().ok().and_then(|m| MethodFilter::try_from(m).ok()) {
            Some(f) => f,
            None => continue,
        };
        let path = route.axum_path(&prefix);
        tracing::info!("{} {} -> {}()", route.method, path, route.function);
        let (st, r) = (state.clone(), Arc::new(route.clone()));
        let handler = move |params: RawPathParams, query: Query<HashMap<String, String>>, body: Bytes| {
            handle(st, r, params, query.0, body)
        };
        let entry = by_path.remove(&path).unwrap_or_default();
        by_path.insert(path, entry.merge(on(filter, handler)));
    }

    let listing = json!({
        "target": match target {
            Target::Contract(id) => json!({ "contract": stellar_strkey::Contract(id).to_string() }),
            Target::Wasm => json!({ "wasm": "routes are served under /{contract}/..." }),
        },
        "routes": routes,
    });
    let mut app = Router::new().route("/_routes", get(move || async move { Json(listing) }));
    for (path, mr) in by_path {
        app = app.route(&path, mr);
    }
    app
}

async fn handle(
    state: Arc<AppState>,
    route: Arc<Route>,
    params: RawPathParams,
    query: HashMap<String, String>,
    body: Bytes,
) -> Response {
    match call(&state, &route, params, query, body).await {
        Ok(Outcome { value, tx_hash }) => {
            let json = match state.spec.functions[&route.function].outputs.first() {
                Some(ty) => convert::to_json_typed(&value, ty, &state.spec),
                None => convert::to_json(&value),
            };
            let mut resp = Json(json).into_response();
            if let Some(hash) = tx_hash.and_then(|h| h.parse().ok()) {
                resp.headers_mut().insert(TX_HASH_HEADER, hash);
            }
            resp
        }
        Err((status, body)) => (status, Json(body)).into_response(),
    }
}

type HttpError = (StatusCode, Value);

fn error(status: StatusCode, msg: impl std::fmt::Display) -> HttpError {
    (status, json!({ "error": msg.to_string() }))
}

fn bad_request(e: impl std::fmt::Display) -> HttpError {
    error(StatusCode::BAD_REQUEST, e)
}

/// Replaces `"signer"` in an address argument with the signing account.
fn resolve_signer(value: Value, ty: &ScSpecTypeDef, invoker: &dyn Invoker) -> Result<Value, String> {
    let is_address = match ty {
        ScSpecTypeDef::Address | ScSpecTypeDef::MuxedAddress => true,
        ScSpecTypeDef::Option(o) => matches!(*o.value_type, ScSpecTypeDef::Address | ScSpecTypeDef::MuxedAddress),
        _ => false,
    };
    if !is_address || value.as_str() != Some(SIGNER_ALIAS) {
        return Ok(value);
    }
    invoker
        .signer_address()
        .map(Value::String)
        .ok_or_else(|| format!("`{SIGNER_ALIAS}` means the signing account, but no SOROBAN2API_SOURCE_SECRET is set in .env"))
}

/// A failed call. `Error(Contract, #N)` is translated to the contract's own
/// `#[contracterror]` name and doc comment when the spec has them.
fn contract_error(spec: &Spec, msg: &str) -> HttpError {
    let code = msg
        .split_once("Error(Contract, #")
        .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse::<u32>().ok());
    let detail = msg.lines().next().unwrap_or(msg).trim();
    let body = match code.and_then(|c| spec.errors.get(&c).map(|e| (c, e))) {
        Some((code, (name, doc))) => json!({ "error": name, "code": code, "message": doc, "detail": detail }),
        None => json!({ "error": detail }),
    };
    (StatusCode::UNPROCESSABLE_ENTITY, body)
}

async fn call(
    state: &AppState,
    route: &Route,
    params: RawPathParams,
    query: HashMap<String, String>,
    body: Bytes,
) -> Result<Outcome, HttpError> {
    let path: HashMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();

    let contract = match state.target {
        Target::Contract(id) => id,
        Target::Wasm => parse_contract_id(&path[CONTRACT_PARAM]).map_err(bad_request)?,
    };

    let body: Value = if body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        serde_json::from_slice(&body).map_err(|e| bad_request(format!("body is not valid JSON: {e}")))?
    };

    // Each argument comes from the path, else the JSON body, else the query string.
    let function = &state.spec.functions[&route.function];
    let mut args = Vec::with_capacity(function.inputs.len());
    for input in function.inputs.iter() {
        let name = input.name.to_utf8_string_lossy();
        let value = path
            .get(&name)
            .map(|s| Value::String(s.clone()))
            .or_else(|| body.get(&name).cloned())
            .or_else(|| query.get(&name).map(|s| Value::String(s.clone())));
        let value = match value {
            Some(v) => v,
            // Missing optional arguments are `None`.
            None if matches!(input.type_, ScSpecTypeDef::Option(_)) => Value::Null,
            None => return Err(bad_request(format!("missing argument `{name}`"))),
        };
        let value = resolve_signer(value, &input.type_, state.invoker.as_ref())
            .map_err(|e| bad_request(format!("argument `{name}`: {e}")))?;
        let val = convert::to_scval(&value, &input.type_, &state.spec)
            .map_err(|e| bad_request(format!("argument `{name}`: {e:#}")))?;
        args.push(val);
    }

    // GET reads (simulated); every other method writes (signed and submitted).
    let write = route.method != "GET";
    state.invoker.invoke(contract, &route.function, args, write).await.map_err(|e| match e {
        CallError::Contract(msg) => contract_error(&state.spec, &msg),
        CallError::NotConfigured => error(
            StatusCode::NOT_IMPLEMENTED,
            format!(
                "{} {} writes on-chain; set SOROBAN2API_SOURCE_SECRET in .env and restart Soroban2API to enable it \
                 (an environment variable of that name is ignored; in a container, mount the .env file at /app/.env)",
                route.method, route.path
            ),
        ),
        CallError::Unauthorized(msg) => error(StatusCode::FORBIDDEN, msg),
        CallError::Upstream(e) => error(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    })
}

#[cfg(test)]
mod tests {
    //! End-to-end through HTTP, with the real contract WASM executed in a
    //! local Soroban host instead of being simulated over RPC.

    use super::*;
    use crate::{contract::ContractInfo, routes::build_routes};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use soroban_sdk::{
        xdr::{Limits as SdkLimits, ReadXdr as _, WriteXdr as _},
        testutils::EnvTestConfig,
        Env, Symbol, TryFromVal, Val,
    };
    use stellar_xdr::curr::Limits;
    use tower::ServiceExt;

    const HELLO_WASM: &[u8] = include_bytes!("../contracts/hello/target/wasm32v1-none/release/hello.wasm");
    const POLLS_WASM: &[u8] = include_bytes!("../contracts/polls/target/wasm32v1-none/release/polls.wasm");
    const PAYMENTS_WASM: &[u8] = include_bytes!("../contracts/payments/target/wasm32v1-none/release/payments.wasm");

    type Job = (String, Vec<ScVal>, tokio::sync::oneshot::Sender<Result<ScVal, String>>);

    /// Runs the WASM in an in-memory Soroban host on its own thread (`Env`
    /// isn't `Send`), so storage persists across requests like on-chain.
    struct LocalHost {
        jobs: std::sync::Mutex<std::sync::mpsc::Sender<Job>>,
        writable: bool,
        signer: Option<String>,
    }

    /// Registers the contract (and anything it needs); returns its address and
    /// the signer to report.
    type Setup = Box<dyn FnOnce(&Env) -> (soroban_sdk::Address, Option<String>) + Send>;

    impl LocalHost {
        fn new(wasm: &'static [u8], writable: bool) -> Self {
            Self::with_setup(writable, Box::new(move |env| (env.register(wasm, ()), None)))
        }

        fn with_setup(writable: bool, setup: Setup) -> Self {
            let (tx, rx) = std::sync::mpsc::channel::<Job>();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let env = Env::new_with_config(EnvTestConfig { capture_snapshot_at_drop: false });
                env.mock_all_auths();
                let (id, signer) = setup(&env);
                ready_tx.send(signer).unwrap();
                for (function, args, reply) in rx {
                    let mut vals = soroban_sdk::Vec::<Val>::new(&env);
                    for a in args {
                        let sdk = soroban_sdk::xdr::ScVal::from_xdr(a.to_xdr(Limits::none()).unwrap(), SdkLimits::none()).unwrap();
                        vals.push_back(Val::try_from_val(&env, &sdk).unwrap());
                    }
                    let out = env.try_invoke_contract::<Val, soroban_sdk::Error>(&id, &Symbol::new(&env, &function), vals);
                    let result = match out {
                        Ok(Ok(val)) => {
                            let sdk = soroban_sdk::xdr::ScVal::try_from_val(&env, &val).unwrap();
                            Ok(ScVal::from_xdr(sdk.to_xdr(SdkLimits::none()).unwrap(), Limits::none()).unwrap())
                        }
                        // Same shape as the RPC's simulation errors.
                        Ok(Err(e)) => Err(format!("HostError: {e:?}")),
                        Err(Ok(e)) => Err(format!("HostError: {e:?}")),
                        Err(Err(e)) => Err(format!("HostError: {e:?}")),
                    };
                    let _ = reply.send(result);
                }
            });
            let signer = ready_rx.recv().unwrap();
            Self { jobs: std::sync::Mutex::new(tx), writable, signer }
        }
    }

    impl Invoker for LocalHost {
        fn invoke<'a>(&'a self, _: [u8; 32], function: &'a str, args: Vec<ScVal>, write: bool) -> BoxFuture<'a, Result<Outcome, CallError>> {
            Box::pin(async move {
                if write && !self.writable {
                    return Err(CallError::NotConfigured);
                }
                let (reply, rx) = tokio::sync::oneshot::channel();
                self.jobs.lock().unwrap().send((function.to_string(), args, reply)).unwrap();
                let value = rx.await.map_err(|e| CallError::Upstream(e.into()))?.map_err(CallError::Contract)?;
                Ok(Outcome { value, tx_hash: write.then(|| "00".repeat(32)) })
            })
        }

        fn signer_address(&self) -> Option<String> {
            self.signer.clone()
        }
    }

    fn app_for(wasm: &'static [u8], target: Target, writable: bool) -> Router {
        let info = ContractInfo::from_wasm(wasm).unwrap();
        let routes = build_routes(&info.meta, &info.spec);
        router(target, info.spec, routes, Arc::new(LocalHost::new(wasm, writable)))
    }

    fn app(target: Target) -> Router {
        app_for(HELLO_WASM, target, true)
    }

    fn read_only_app() -> Router {
        app_for(HELLO_WASM, Target::Contract([7; 32]), false)
    }

    async fn get(app: Router, uri: &str) -> (StatusCode, Value) {
        let resp = app.oneshot(axum::http::Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn get_hello_claude() {
        let (status, body) = get(app(Target::Contract([7; 32])), "/hello/claude").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!(["Hello", "claude"]));
    }

    #[tokio::test]
    async fn wasm_hash_mode_takes_contract_in_path() {
        let c = stellar_strkey::Contract([7; 32]).to_string();
        let (status, body) = get(app(Target::Wasm), &format!("/{c}/hello/claude")).await;
        assert_eq!((status, body), (StatusCode::OK, json!(["Hello", "claude"])));
    }

    #[tokio::test]
    async fn bad_symbol_is_400() {
        let (status, body) = get(app(Target::Contract([7; 32])), "/hello/not-a-symbol!").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("invalid symbol"));
    }

    #[tokio::test]
    async fn lists_routes() {
        let (_, body) = get(app(Target::Contract([7; 32])), "/_routes").await;
        let mut routes: Vec<String> = body["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| format!("{} {}", r["method"].as_str().unwrap(), r["path"].as_str().unwrap()))
            .collect();
        routes.sort();
        assert_eq!(routes, ["GET /get/:key", "GET /hello/:to", "POST /set/:key"]);
    }

    async fn post(app: Router, uri: &str, body: Value) -> (StatusCode, Value, Option<String>) {
        let req = axum::http::Request::post(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let hash = resp.headers().get(TX_HASH_HEADER).map(|h| h.to_str().unwrap().to_string());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap(), hash)
    }

    #[tokio::test]
    async fn post_set_then_get() {
        let app = app(Target::Contract([7; 32]));
        let (status, body, hash) = post(app.clone(), "/set/greeting", json!({ "value": "hi there" })).await;
        assert_eq!((status, body), (StatusCode::OK, Value::Null));
        assert!(hash.is_some(), "writes return the tx hash header");
        let (status, body) = get(app, "/get/greeting").await;
        assert_eq!((status, body), (StatusCode::OK, json!("hi there")));
    }

    #[tokio::test]
    async fn post_without_signer_is_501() {
        let (status, body, _) = post(read_only_app(), "/set/greeting", json!({ "value": "x" })).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert!(body["error"].as_str().unwrap().contains("SOROBAN2API_SOURCE_SECRET in .env"));
        // Reads still work.
        assert_eq!(get(read_only_app(), "/hello/claude").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn post_set_without_value_is_400() {
        let (status, body, _) = post(app(Target::Contract([7; 32])), "/set/greeting", json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "missing argument `value`");
    }

    #[tokio::test]
    async fn get_unset_key_is_null() {
        let (status, body) = get(app(Target::Contract([7; 32])), "/get/greeting").await;
        assert_eq!((status, body), (StatusCode::OK, Value::Null));
    }

    // ------------------------------------------------------------ polls

    async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(body.map(|b| Body::from(b.to_string())).unwrap_or_default())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn polls_rest_api() {
        let app = app_for(POLLS_WASM, Target::Contract([7; 32]), true);
        let alice = stellar_strkey::ed25519::PublicKey([1; 32]).to_string();
        let bob = stellar_strkey::ed25519::PublicKey([2; 32]).to_string();

        // Vec<Symbol> and a missing Option<u64> from the body.
        let (status, id) = send(&app, "POST", "/polls", Some(json!({
            "creator": alice, "question": "Best language?", "options": ["rust", "move", "solidity"]
        }))).await;
        assert_eq!((status, id), (StatusCode::OK, json!(1)));

        // Struct -> object, unit union variant -> "Open", Address -> strkey.
        let (_, poll) = send(&app, "GET", "/polls/1", None).await;
        assert_eq!(poll["status"], "Open");
        assert_eq!(poll["creator"], json!(alice));
        assert_eq!(poll["options"], json!(["rust", "move", "solidity"]));
        assert_eq!(poll["closes_at"], json!(7 * 24 * 3600));

        // Map<Symbol, u32> -> object; Option<u32> given.
        let (_, tally) = send(&app, "POST", "/polls/1/votes", Some(json!({ "voter": alice, "option": "rust", "weight": 3 }))).await;
        assert_eq!(tally, json!({ "move": 0, "rust": 3, "solidity": 0 }));
        send(&app, "POST", "/polls/1/votes", Some(json!({ "voter": bob, "option": "move" }))).await;

        // Multi-value union variant -> {"Leading": ["rust", 3]}.
        let (_, results) = send(&app, "GET", "/polls/1/results", None).await;
        assert_eq!(results["outcome"], json!({ "Leading": ["rust", 3] }));
        assert_eq!(results["total_weight"], 4);

        // Two path params, one of them an Address; Option<Ballot> -> object or null.
        let (_, ballot) = send(&app, "GET", &format!("/polls/1/ballots/{alice}"), None).await;
        assert_eq!(ballot, json!({ "option": "rust", "weight": 3, "cast_at": 0 }));
        let carol = stellar_strkey::ed25519::PublicKey([3; 32]).to_string();
        assert_eq!(send(&app, "GET", &format!("/polls/1/ballots/{carol}"), None).await.1, Value::Null);

        // #[contracterror] -> name, code and doc comment.
        let (status, err) = send(&app, "POST", "/polls/1/votes", Some(json!({ "voter": alice, "option": "move" }))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(err["error"], "AlreadyVoted");
        assert_eq!(err["code"], 4);
        assert_eq!(err["message"], "This address has already voted in this poll.");
        assert_eq!(send(&app, "GET", "/polls/99", None).await.1["error"], "NotFound");
        assert_eq!(send(&app, "DELETE", "/polls/1", Some(json!({ "caller": bob }))).await.1["error"], "NotCreator");

        // DELETE on the same path as GET; tuple union variant -> {"Closed": 0}.
        let (status, closed) = send(&app, "DELETE", "/polls/1", Some(json!({ "caller": alice }))).await;
        assert_eq!((status, &closed["status"]), (StatusCode::OK, &json!({ "Closed": 0 })));

        // Query-string Option<u32>/Option<bool>.
        send(&app, "POST", "/polls", Some(json!({ "creator": alice, "question": "?", "options": ["y", "n"], "duration_secs": 60 }))).await;
        let (_, all) = send(&app, "GET", "/polls?limit=10", None).await;
        assert_eq!(all.as_array().unwrap().iter().map(|p| p["id"].clone()).collect::<Vec<_>>(), [json!(2), json!(1)]);
        let (_, open) = send(&app, "GET", "/polls?open_only=true", None).await;
        assert_eq!(open.as_array().unwrap().len(), 1);
        assert_eq!(open[0]["closes_at"], 60);

        // Spec-checked input: a bad address never reaches the contract.
        let (status, err) = send(&app, "POST", "/polls/1/votes", Some(json!({ "voter": "nobody", "option": "rust" }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(err["error"].as_str().unwrap().contains("argument `voter`"));
    }

    // ------------------------------------------------------------ payments

    /// Payments contract wired to a local XLM token; the signer holds 100 XLM.
    fn payments_app(writable: bool) -> (Router, String) {
        use soroban_sdk::{testutils::Address as _, token::StellarAssetClient, Address};
        let signer = stellar_strkey::Contract([5; 32]).to_string();
        let s = signer.clone();
        let host = LocalHost::with_setup(
            writable,
            Box::new(move |env| {
                let xlm = env.register_stellar_asset_contract_v2(Address::generate(env)).address();
                let id = env.register(PAYMENTS_WASM, (xlm.clone(),));
                StellarAssetClient::new(env, &xlm).mint(&Address::from_str(env, &s), &1_000_000_000);
                (id, writable.then(|| s.clone()))
            }),
        );
        let info = ContractInfo::from_wasm(PAYMENTS_WASM).unwrap();
        let routes = build_routes(&info.meta, &info.spec);
        (router(Target::Contract([7; 32]), info.spec, routes, Arc::new(host)), signer)
    }

    #[tokio::test]
    async fn payments_rest_api() {
        let (app, signer) = payments_app(true);
        let bob = stellar_strkey::Contract([6; 32]).to_string();

        // `signer` as a path value; i128 -> number; decimal string formatted by the contract.
        let (status, bal) = send(&app, "GET", "/balance/signer", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bal, json!({ "account": signer, "stroops": 1_000_000_000, "xlm": "100" }));

        // `signer` in the body; i128 from a string; Option<String> given and omitted.
        let (status, id) = send(&app, "POST", "/payments", Some(json!({
            "from": "signer", "to": bob, "amount": "25000000", "memo": "coffee"
        }))).await;
        assert_eq!((status, id), (StatusCode::OK, json!(1)));
        send(&app, "POST", "/payments", Some(json!({ "from": "signer", "to": bob, "amount": 5 }))).await;

        assert_eq!(send(&app, "GET", &format!("/balance/{bob}"), None).await.1["xlm"], "2.5000005");
        assert_eq!(send(&app, "GET", "/balance/signer", None).await.1["xlm"], "97.4999995");

        let (_, page) = send(&app, "GET", "/payments", None).await;
        assert_eq!(page["total"], 2);
        assert_eq!(page["payments"][0]["memo"], Value::Null);
        assert_eq!(page["payments"][1]["memo"], "coffee");
        assert_eq!(page["payments"][1]["from"], json!(signer));
        assert_eq!(page["payments"][1]["amount"], 25_000_000);
        let (_, page) = send(&app, "GET", "/payments?offset=1&limit=1", None).await;
        assert_eq!(page["payments"][0]["id"], 1);
        assert_eq!(send(&app, "GET", "/payments/2", None).await.1["amount"], 5);

        // Contract errors by name.
        // Over the contract's 100 XLM limit, then under it but over the remaining 97.4999995 XLM.
        let (status, err) = send(&app, "POST", "/payments", Some(json!({ "from": "signer", "to": bob, "amount": "1000000001" }))).await;
        assert_eq!((status, err["error"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("AmountTooLarge")));
        assert_eq!(err["message"], "A payment can send at most 100 XLM (1,000,000,000 stroops).");
        let (_, err) = send(&app, "POST", "/payments", Some(json!({ "from": "signer", "to": bob, "amount": 980_000_000 }))).await;
        assert_eq!(err["error"], "InsufficientBalance");
        let (_, err) = send(&app, "POST", "/payments", Some(json!({ "from": "signer", "to": "signer", "amount": 1 }))).await;
        assert_eq!(err["error"], "SelfPayment");
        assert_eq!(send(&app, "GET", "/payments/9", None).await.1["error"], "NotFound");
    }

    #[tokio::test]
    async fn signer_alias_needs_a_signer() {
        let (app, _) = payments_app(false);
        let (status, err) = send(&app, "GET", "/balance/signer", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(err["error"].as_str().unwrap().contains("no SOROBAN2API_SOURCE_SECRET"));
    }
}
