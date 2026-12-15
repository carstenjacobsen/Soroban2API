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
| `--source-secret S...`: key that signs and pays for writes (prefer the env var) | `SOROBAN2API_SOURCE_SECRET` | none: read-only |

* **Contract address:** routes call that contract: `GET /hello/claude`.
* **WASM hash:** every contract running that WASM can be called, so the
  contract goes first in the path: `GET /C.../hello/claude`.
* `GET /_routes` lists the generated endpoints.

### Reads and writes

* **`GET` routes are reads:** the call is simulated; nothing is signed or paid for.
* **`POST`, `PUT`, `PATCH`, `DELETE` routes are writes:** the call is signed with
  `--source-secret`, submitted, and the response waits until the transaction is
  in a ledger (usually around 5 seconds). The body is the function's return value. The
  transaction hash is in the `x-stellar-tx-hash` header.
* Without a source secret, write routes answer `501`.

```bash
export SOROBAN2API_SOURCE_SECRET=$(stellar keys secret my-key)
cargo run -- <CONTRACT_ADDRESS>

curl -X POST localhost:8080/set/greeting -H 'content-type: application/json' -d '{"value":"hi"}'
curl localhost:8080/get/greeting    # "hi"
```

The source account pays the fees. It can authorize calls that `require_auth()`
on itself, but not calls that need another account's signature. Writes from
one instance are sent one at a time, to keep sequence numbers in order.

## Declaring routes

```rust
contractmeta!(key = "hello/:to", val = "GET");                 // GET /hello/:to -> hello(to)
contractmeta!(key = "users/:user/balance", val = "GET balance"); // explicit function name
contractmeta!(key = "transfer", val = "POST");                  // args from the JSON body
```

* `key` is the path. `:name` (or `{name}`) binds the function argument with
  the **same name**. So `hello(to: Symbol)` needs `:to`, not `:id`.
* `val` is the HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`),
  optionally followed by the function name. Without one, the first literal
  path segment is the function name.
* Arguments not in the path come from the JSON body, then the query string.
  Missing `Option<T>` arguments are `None`.
* Routes that point at a missing function or argument are logged and skipped.
  Other meta entries (like the SDK's `rsver`) are ignored.

Arguments are encoded using the contract spec: `Symbol`, `String`,
`bool`, `u32`…`i128`, `Bytes`/`BytesN` (hex), `Address` (`G...`/`C...`),
`Option`, `Vec`, `Map`, tuples, and your own structs, unions and enums. Results
come back as plain JSON. 128-bit numbers that don't fit in 64 bits are returned
as decimal strings.

Status codes: `400` bad argument, `422` the contract call or transaction
failed (with the reason), `501` write route but no source secret, `502` the
RPC couldn't be reached or the transaction wasn't confirmed in 30s.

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

## Development

```bash
cd contracts/hello && stellar contract build   # the example contract (tests embed its WASM)
cargo test                                     # runs the example WASM in a local Soroban host
cargo test -- --ignored                        # also checks RPC calls against public testnet
```
