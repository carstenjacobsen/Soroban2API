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

```bash
cargo run -- <CONTRACT_ADDRESS_OR_HASH>
```

| Argument / flag | Env var | Default |
|---|---|---|
| `TARGET`: contract address `C...`, WASM hash (hex) or contract ID (hex) | `SOROBAN2API_TARGET` | |
| `--rpc-url` | `SOROBAN2API_RPC_URL` | `https://soroban-testnet.stellar.org` |
| `--listen` | `SOROBAN2API_LISTEN` | `127.0.0.1:8080` |
| `--wasm FILE`: read the WASM locally instead of from the ledger | `SOROBAN2API_WASM` | |

Settings can also go in a `.env` file in the working directory (see
[`.env.example`](.env.example)). Flags and real environment variables take
precedence over it.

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
echo "SOROBAN2API_SOURCE_SECRET=$(stellar keys secret my-key)" >> .env
cargo run -- <CONTRACT_ADDRESS>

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
(1 XLM = 10,000,000). The recipient can be a `G...` account or a `C...` contract.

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
$ curl -X POST /payments -d '{"from":"signer","to":"GDRJ…","amount":999999999999999}'
{"error":"InsufficientBalance","code":4,"message":"The sender's XLM balance is lower than the amount.", …}
```

## Development

```bash
(cd contracts/hello && stellar contract build)  # example contracts (tests embed their WASM)
(cd contracts/polls && stellar contract build)
(cd contracts/payments && stellar contract build)
cargo test                                     # runs the example WASMs in a local Soroban host
cargo test -- --ignored                        # also checks RPC calls against public testnet
```
