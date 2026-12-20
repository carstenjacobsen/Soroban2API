# Soroban2API

Turn a Soroban smart contract into a JSON HTTP API. The contract declares its
own endpoints with `contractmeta!()`; Soroban2API reads them from the WASM and
serves them.

```rust
contractmeta!(key = "hello/:to", val = "GET");

pub fn hello(env: Env, to: Symbol) -> Vec<Symbol> {
    vec![&env, symbol_short!("Hello"), to]
}
```

```
$ curl localhost:8080/hello/claude
["Hello","claude"]
```

## Run

Configuration lives in a `.env` file in the working directory (start from
[`.env.example`](.env.example)):

```bash
cp .env.example .env && chmod 600 .env
# then set CONTRACT_ADDRESS_OR_HASH in .env
cargo run
```

| `.env` setting | Flag | Default |
|---|---|---|
| `CONTRACT_ADDRESS_OR_HASH`: contract address `C...`, WASM hash (hex) or contract ID (hex) | | required (unless `--wasm`) |
| `SOROBAN2API_SOURCE_SECRET`: key that signs writes (see below) | | none: read-only |
| `SOROBAN2API_RPC_URL` | `--rpc-url` | `https://soroban-testnet.stellar.org` |
| `SOROBAN2API_LISTEN` | `--listen` | `127.0.0.1:8080` |
| `SOROBAN2API_WASM`: read the WASM locally instead of from the ledger | `--wasm FILE` | |

Flags, and real environment variables (except the signing key), take
precedence over `.env`. So `CONTRACT_ADDRESS_OR_HASH=C... cargo run` serves
another contract without editing the file.

* **Contract address:** routes call that contract: `GET /hello/claude`.
* **WASM hash:** every contract running that WASM can be called, so the
  contract goes first in the path: `GET /C.../hello/claude`.
* `GET /_routes` lists the generated endpoints.

### Reads and writes

* **`GET` routes are reads:** the call is simulated; nothing is signed or paid for.
* **`POST`, `PUT`, `PATCH`, `DELETE` routes are writes:** the call is signed with
  the key in `.env`, submitted, and the response waits until the transaction is
  in a ledger (usually around 5 seconds). The body is the function's return value. The
  transaction hash is in the `x-stellar-tx-hash` header.
* Without a signing key, write routes answer `501`.

The signing key is read **only** from `SOROBAN2API_SOURCE_SECRET` in `.env`.
There's no flag for it, and an environment variable of that name is ignored
(with a warning), so it can't leak into shell history or come from a stray
shell profile. `.env` is git-ignored, and Soroban2API warns if other users can
read it.

```bash
cp .env.example .env && chmod 600 .env
# in .env:
#   SOROBAN2API_SOURCE_SECRET=S...        (stellar keys secret my-key)
#   CONTRACT_ADDRESS_OR_HASH=C...
cargo run

curl -X POST localhost:8080/set/greeting -H 'content-type: application/json' -d '{"value":"hi"}'
curl localhost:8080/get/greeting    # "hi"
```

Any address argument can be given as `signer` to mean the signing account:
`GET /balance/signer`, `{"from": "signer", ...}`. Without a key in `.env`
this is a `400`.

The source account pays the fees. It can authorize calls that `require_auth()`
on itself, but not calls that need another account's signature. Those are
refused with `403` before anything is submitted, naming the account involved. Writes from
one instance are sent one at a time, to keep sequence numbers in order.

## Docker

The [`Dockerfile`](Dockerfile) builds a small image (about 60 MB) from a
distroless base. It has no shell and runs as an unprivileged user.

```bash
docker build -t soroban2api .
```

Configuration is the same `.env` file. Mount it **read-only** at `/app/.env`;
it is never copied into the image (`.dockerignore` excludes it):

```bash
docker run -d --name soroban2api \
  --user "$(id -u):$(id -g)" \
  -p 8080:8080 \
  -v "$PWD/.env:/app/.env:ro" \
  soroban2api
```

* `--user "$(id -u):$(id -g)"` runs the container as you, so it can read a
  `.env` that only you can read (`chmod 600`). Without it, the image's default
  user (UID 65532) can't open the file on Linux hosts.
* The image sets `SOROBAN2API_LISTEN=0.0.0.0:8080`, so it listens on all
  interfaces inside the container. Publish another host port with `-p 9000:8080`.
  Use `-p 127.0.0.1:8080:8080` to keep it reachable only from this machine.
* Non-secret settings can also be passed with `-e`, which overrides `.env`.
  For example, `-e CONTRACT_ADDRESS_OR_HASH=C...` serves another contract.
  The signing key is still read only from the mounted `.env`. Without that
  file, the container runs read-only and write routes answer `501`.
* `GET /_routes` makes a good health check.

```bash
docker logs -f soroban2api        # startup shows the signer, WASM hash and routes
curl localhost:8080/_routes
docker rm -f soroban2api
```

To deploy elsewhere, tag and push the image to your registry. Then on the
server, run it with that server's own `.env` (or a secret mounted at `/app/.env`):

```bash
docker tag soroban2api registry.example.com/soroban2api:0.1.0
docker push registry.example.com/soroban2api:0.1.0
```

### Google Cloud Run

There's no `.env` in the image, and Cloud Run's usual environment variables
can't carry the key (Soroban2API ignores `SOROBAN2API_SOURCE_SECRET` from the
environment). Instead, keep a `.env`-format file in **Secret Manager** and
mount it at `/app/.env`. Set non-secret settings as ordinary variables.

```bash
# 1. Store the .env line in Secret Manager. Its content must be KEY=value, not just the key.
grep '^SOROBAN2API_SOURCE_SECRET=' .env | \
  gcloud secrets create soroban2api-dotenv --replication-policy=automatic --data-file=-

# 2. Let the service's runtime service account read it.
gcloud secrets add-iam-policy-binding soroban2api-dotenv \
  --member=serviceAccount:PROJECT_NUMBER-compute@developer.gserviceaccount.com \
  --role=roles/secretmanager.secretAccessor

# 3. Deploy with the secret mounted as a file, and the contract as a plain variable.
gcloud run deploy soroban2api --region us-west1 \
  --image us-west1-docker.pkg.dev/PROJECT/REPO/soroban2api:0.1.0 \
  --port 8080 \
  --set-secrets=/app/.env=soroban2api-dotenv:latest \
  --set-env-vars=CONTRACT_ADDRESS_OR_HASH=C...
```

* **Don't** set `SOROBAN2API_SOURCE_SECRET` with `--set-env-vars` or
  `--set-secrets=SOROBAN2API_SOURCE_SECRET=...`. It's ignored, so every write
  answers `501`, and with `--set-env-vars` the key is also stored in plain
  text in the service config. To clean up an existing service:
  `gcloud run services update soroban2api --remove-env-vars=SOROBAN2API_SOURCE_SECRET --set-secrets=/app/.env=soroban2api-dotenv:latest`.
* To rotate the key, add a new secret version
  (`gcloud secrets versions add soroban2api-dotenv --data-file=-`) and deploy a
  new revision. A running revision keeps the file it started with.
* The startup log tells you whether it worked:
  `writes are submitted, signed by G... (key from .env)`, or
  `read-only: no SOROBAN2API_SOURCE_SECRET in .env`.
* Cloud Run routes traffic to port 8080, which the image listens on. If you
  change `--port`, also set `SOROBAN2API_LISTEN=0.0.0.0:<port>`.
* Remember the signing account pays fees and can send XLM through the payments
  route. On a public URL, anyone can call the write routes. Consider
  `--no-allow-unauthenticated` or another access control.

## Declaring routes

Two equivalent forms:

```rust
// key = path,            val = "METHOD [function]"
contractmeta!(key = "hello/:to", val = "GET");                   // GET /hello/:to -> hello(to)
contractmeta!(key = "users/:user/balance", val = "GET balance"); // explicit function name

// key = "METHOD path",   val = "[function]"
contractmeta!(key = "GET /polls/:id", val = "get_poll");
contractmeta!(key = "DELETE /polls/:id", val = "close_poll");
```

`contractmeta!` allows each key **only once** per contract (it names a static
after the key). So when several methods share a path, use the second form.

* `:name` (or `{name}`) binds the function argument with the **same name**.
  So `hello(to: Symbol)` needs `:to`, not `:id`.
* Methods: `GET`, `POST`, `PUT`, `PATCH`, `DELETE`. Without an explicit
  function, the first literal path segment names it.
* Arguments not in the path come from the JSON body, then the query string.
  Missing `Option<T>` arguments are `None`.
* Routes that point at a missing function or argument are logged and skipped.
  Other meta entries (like the SDK's `rsver`) are ignored.

### Types

Arguments and results are converted using the contract spec, and both use the
same JSON shapes:

| Soroban | JSON |
|---|---|
| `Symbol`, `String` | `"text"` |
| `bool`, `u32`…`i64`, `Timepoint`, `Duration` | `true`, `42` (strings like `"42"` accepted as input) |
| `u128`, `i128` | number, or decimal string when it doesn't fit in 64 bits |
| `Bytes`, `BytesN<N>` | hex string |
| `Address` | `"G..."` / `"C..."` |
| `Option<T>` | value or `null` (omitted arguments are `None`) |
| `Vec<T>`, tuples | array |
| `Map<Symbol \| String, V>` | object; other key types: `[[key, value], ...]` |
| `#[contracttype] struct` | object |
| `#[contracttype] enum` unit variant | `"Open"` |
| `#[contracttype] enum` tuple variant | `{"Closed": 123}`, `{"Leading": ["rust", 5]}` |
| `#[contracttype] enum` with integer values | case name, e.g. `"Gold"` |

Compound path and query values are parsed as JSON (`?ids=[1,2,3]`).

### Errors

| Status | When |
|---|---|
| `400` | an argument is missing or doesn't fit its type (checked before calling the contract) |
| `403` | write route whose `require_auth()` needs an account other than the signer (refused before submitting, so no fee) |
| `422` | the contract call or transaction failed |
| `501` | write route, but no `SOROBAN2API_SOURCE_SECRET` in `.env` |
| `502` | the RPC couldn't be reached, or the transaction wasn't confirmed in 30s |

`#[contracterror]` codes are reported by name, with the variant's doc comment:

```json
{"error": "AlreadyVoted", "code": 4, "message": "This address has already voted in this poll.",
 "detail": "HostError: Error(Contract, #4)"}
```

## Example: a polls API

[`contracts/polls`](contracts/polls/src/lib.rs) is a weighted-voting contract
whose whole REST API is declared in seven lines:

```rust
contractmeta!(key = "POST /polls", val = "create_poll");
contractmeta!(key = "GET /polls", val = "list_polls");
contractmeta!(key = "GET /polls/:id", val = "get_poll");
contractmeta!(key = "DELETE /polls/:id", val = "close_poll");
contractmeta!(key = "POST /polls/:id/votes", val = "vote");
contractmeta!(key = "GET /polls/:id/results", val = "results");
contractmeta!(key = "GET /polls/:id/ballots/:voter", val = "ballot");
```

```
$ curl -X POST /polls -d '{"creator":"G...","question":"Best language?","options":["rust","move","solidity"]}'
1                                    (x-stellar-tx-hash: 559bed5e...)
$ curl -X POST /polls/1/votes -d '{"voter":"G...","option":"rust","weight":5}'
{"move":0,"rust":5,"solidity":0}
$ curl /polls/1/results
{"outcome":{"Leading":["rust",5]},"poll_id":1,"status":"Open","tally":{"move":0,"rust":5,"solidity":0},"total_weight":5}
$ curl /polls/1/ballots/G...
{"cast_at":1797366948,"option":"rust","weight":5}
$ curl -X DELETE /polls/1 -d '{"caller":"G..."}'
{..., "status":{"Closed":1797366953}, "voters":1}
$ curl '/polls?open_only=true&limit=10'
[...]
$ curl /polls/42
{"error":"NotFound","code":1,"message":"No poll with this id.", ...}
```

It uses `require_auth()` (the creator and voter must be the signing account),
persistent storage with TTL extension, events, structs, enums, maps, optional
arguments from the body and query string, and seven named errors.

## How it works

1. Resolve the target to WASM with `getLedgerEntries` (contract instance →
   WASM hash → contract code).
2. Read the `contractmetav0` (routes) and `contractspecv0` (signatures) custom
   sections.
3. For each request, build an `InvokeHostFunction` transaction and run it
   through `simulateTransaction`. For a read, return that result as JSON.
4. For a write, also take the simulation's footprint, auth entries and
   resource fee, sign the transaction for the RPC's network (`getNetwork`), call
   `sendTransaction`, and poll `getTransaction` for the on-chain return value.

## Example: XLM payments

[`contracts/payments`](contracts/payments/src/lib.rs) sends XLM through the
network's native XLM token contract and keeps a log of every payment in
persistent storage:

```rust
contractmeta!(key = "POST /payments", val = "send");             // send(from, to, amount, memo?)
contractmeta!(key = "GET /payments", val = "list_payments");     // list_payments(offset?, limit?)
contractmeta!(key = "GET /payments/:id", val = "get_payment");
contractmeta!(key = "GET /balance/:account", val = "balance");
```

`send` calls `from.require_auth()`, so through Soroban2API `from` must be the
signing account (`"signer"`). Anything else gets a `403`. Amounts are in stroops
(1 XLM = 10,000,000), and one payment can send at most 100 XLM (`MAX_AMOUNT`,
a hardcoded demo limit). The recipient can be a `G...` account or a `C...` contract.

```bash
# The constructor takes the native XLM token contract of the network.
stellar contract deploy --wasm contracts/payments/target/wasm32v1-none/release/payments.wasm \
  --source my-key --network testnet -- --xlm $(stellar contract id asset --asset native --network testnet)
```

```
$ curl /balance/signer
{"account":"GC5L…","stroops":99929064375,"xlm":"9992.9064375"}
$ curl -X POST /payments -d '{"from":"signer","to":"GDRJ…","amount":25000000,"memo":"Thanks for lunch"}'
1                                         (x-stellar-tx-hash: 3a89c51a…)
$ curl '/payments?limit=20&offset=0'
{"total":2,"payments":[{"id":2,"from":"GC5L…","to":"CBLD…","amount":10000000,"memo":null,"ledger":6269568,"timestamp":1797371493}, …]}
$ curl -X POST /payments -d '{"from":"signer","to":"GDRJ…","amount":1000000001}'
{"error":"AmountTooLarge","code":6,"message":"A payment can send at most 100 XLM (1,000,000,000 stroops).", …}
```

## Development

```bash
(cd contracts/hello && stellar contract build)  # example contracts (tests embed their WASM)
(cd contracts/polls && stellar contract build)
(cd contracts/payments && stellar contract build)
cargo test                                     # runs the example WASMs in a local Soroban host
cargo test -- --ignored                        # also checks RPC calls against public testnet
```
