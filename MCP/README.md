# Soroban2API MCP server

An [MCP](https://modelcontextprotocol.io) server that gives Claude (or any MCP
client) the API of a Soroban contract served by
[Soroban2API](../Soroban2API). Every route the contract declares with
`contractmeta!()` becomes a tool, named after the contract function.

This README uses the [`payments`](../Soroban2API/contracts/payments/src/lib.rs)
example contract, which sends XLM through the network's native XLM token
contract and keeps a log of every payment. It declares four routes:

```rust
contractmeta!(key = "POST /payments", val = "send");
contractmeta!(key = "GET /payments", val = "list_payments");
contractmeta!(key = "GET /payments/:id", val = "get_payment");
contractmeta!(key = "GET /balance/:account", val = "balance");
```

and the MCP server turns them into these tools:

| Route | Tool | Kind |
|---|---|---|
| `GET /balance/:account` | `balance(account)` | read |
| `GET /payments` | `list_payments(offset?, limit?)` | read |
| `GET /payments/:id` | `get_payment(id)` | read |
| `POST /payments` | `send(from, to, amount, memo?)` | write |

It also has three fixed tools:

* `soroban2api_routes`: the contract being served and its route list.
* `soroban2api_refresh`: re-read the routes after Soroban2API starts, restarts
  or serves another contract. Clients are told the tool list changed.
* `soroban2api_request`: a raw HTTP request, for anything else.

Any other contract works the same way: its own routes become its own tools.

## Reads and writes

**Reads** (`GET` routes: `balance`, `list_payments`, `get_payment`) are
simulated and free. Nothing is signed.

**Writes** (`POST`, `PUT`, `PATCH`, `DELETE` routes: here `send`) submit a real
Stellar transaction. Soroban2API signs it with the key in its own `.env`
(`SOROBAN2API_SOURCE_SECRET`) and pays the fee. The call takes about 5 seconds
and the result includes the transaction hash. This MCP server never sees the
signing key.

Write tools are marked `readOnlyHint: false`, so MCP clients ask before running
them.

> **Claude won't send XLM for you.** Claude declines to move cryptocurrency, so
> asking it to "send 10 XLM to G…" ends with a refusal before `send` is
> called. That's Claude's own rule, not a fault in this server. Send payments
> yourself (see [Sending a payment](#sending-a-payment)) and use Claude for
> the reads: balances, payment history, checking that a payment arrived.

## Setup

```bash
npm install
npm run build
```

Start Soroban2API on the payments contract (testnet deployment
`CB5KOXH27PTVZ6H76SXGP2WWXIELZYD6MRT3ZJNN5F6VKHW5KGTEPTI7`) and leave it
running:

```bash
cd ../Soroban2API
CONTRACT_ADDRESS_OR_HASH=CB5KOXH27PTVZ6H76SXGP2WWXIELZYD6MRT3ZJNN5F6VKHW5KGTEPTI7 cargo run
```

### Add to Claude Code

```bash
claude mcp add -s user soroban2api -e SOROBAN2API_URL=http://127.0.0.1:8080 -- node "/Users/carstenjacobsen/Documents/Stellar Hacks/Orbit/MCP/dist/index.js"
```

This only writes to `~/.claude.json` on your machine. `-s user` makes it
available in all your projects. Don't use `-s project`: that writes a
`.mcp.json` into the project folder, which is shared with anyone you share
the folder with. Remove it with `claude mcp remove soroban2api`. Start a new
session after adding it, and check it with `claude mcp list`.

### Add to Claude Desktop

In `~/Library/Application Support/Claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "soroban2api": {
      "command": "node",
      "args": ["/Users/carstenjacobsen/Documents/Stellar Hacks/Orbit/MCP/dist/index.js"],
      "env": { "SOROBAN2API_URL": "http://127.0.0.1:8080" }
    }
  }
}
```

Then quit Claude Desktop with Cmd+Q and reopen it. The `soroban2api` tools
show up in the chat box's tools menu.

## Using it

Ask in plain language, for example:

| You ask | Claude calls |
|---|---|
| "What's my XLM balance?" | `balance({account: "signer"})` |
| "What's the balance of GDRJ…?" | `balance({account: "GDRJ…"})` |
| "Show my last 10 payments" | `list_payments({limit: 10})` |
| "Show payment 3" | `get_payment({id: 3})` |
| "Did my payment with memo 'Cake Money' go through?" | `list_payments`, then `get_payment` |

`"signer"` stands for Soroban2API's signing account in any address argument.
Results look like this:

```
balance       {"account":"GC5L…","stroops":99929064375,"xlm":"9992.9064375"}
list_payments {"total":2,"payments":[{"id":2,"from":"GC5L…","to":"CBLD…","amount":10000000,"memo":null,"ledger":6269568,"timestamp":1797371493}, …]}
```

Amounts are in stroops: 1 XLM = 10,000,000 stroops.

## Sending a payment

Send payments yourself, with curl against Soroban2API:

```bash
curl -X POST http://127.0.0.1:8080/payments -H 'content-type: application/json' \
  -d '{"from":"signer","to":"GCEY…","amount":1000000000,"memo":"Cake Money"}'
```

or by calling the `send` tool by hand in the MCP Inspector, which exercises
the same path an agent would:

```bash
SOROBAN2API_URL=http://127.0.0.1:8080 npx @modelcontextprotocol/inspector node dist/index.js
```

The response is the new payment's id. Rules the contract enforces:

* `from` must be the signing account (`"signer"`), because `send` calls
  `from.require_auth()`. Any other sender gets a `403` before anything is
  submitted, so no fee is paid.
* `to` can be a `G…` account or a `C…` contract, but not the sender.
* `amount` is in stroops, positive, and at most 100 XLM (1,000,000,000) per
  payment.
* `memo` is optional, up to 64 bytes.

## Errors

Failed calls come back as tool errors with Soroban2API's HTTP status and body.
Contract errors are reported by name:

```
HTTP 422: {"error":"InsufficientBalance","code":4,"message":"The sender's XLM balance is lower than the amount.", …}
```

| Status | Meaning |
|---|---|
| `400` | an argument is missing or has the wrong type |
| `403` | `from` isn't the signing account |
| `422` | contract error: `InvalidAmount`, `SelfPayment`, `MemoTooLong`, `InsufficientBalance`, `NotFound`, `AmountTooLarge` |
| `501` | Soroban2API has no signing key, so it's read-only |
| `502` | the Stellar RPC couldn't be reached, or the transaction wasn't confirmed |

If Soroban2API isn't running when the MCP server starts, only the three fixed
tools are listed. Start Soroban2API and ask Claude to "refresh the Soroban2API
routes" (`soroban2api_refresh`). In Claude Desktop the server's log is at
`~/Library/Logs/Claude/mcp-server-soroban2api.log`.

## Configuration

| Variable | Default | |
|---|---|---|
| `SOROBAN2API_URL` | `http://127.0.0.1:8080` | Soroban2API base URL |
| `SOROBAN2API_READ_ONLY` | off | `1` lists only `GET` routes, so `send` isn't offered |
| `SOROBAN2API_TIMEOUT_MS` | `60000` | per-request timeout; writes wait for a ledger |

## How arguments are sent

* Path arguments are filled into the path:
  `balance({account: "signer"})` → `GET /balance/signer`.
* Other arguments go in the query string for reads
  (`list_payments({limit: 10})` → `GET /payments?limit=10`) and in the JSON
  body for writes.
* Strings are sent as-is. Numbers, booleans, arrays and objects are sent as
  JSON. Soroban2API converts them using the contract spec (see the type table
  in its README).

When Soroban2API serves a WASM hash instead of one contract address, every
tool gets an extra `contract` argument (`C…`).

## Smoke test

```bash
SOROBAN2API_URL=http://127.0.0.1:8080 node scripts/smoke.mjs                              # list tools
SOROBAN2API_URL=http://127.0.0.1:8080 node scripts/smoke.mjs balance '{"account":"signer"}'
SOROBAN2API_URL=http://127.0.0.1:8080 node scripts/smoke.mjs list_payments '{"limit":5}'
```
