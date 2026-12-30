> [!CAUTION]
> This project is currently at an experimental stage and is not recommended for production applications and/or Mainnet applications. The API endpoints currently don't support any type of authentication, so all API endpoints will respond to unauthenticated requests. Use with caution!

<div align="center"><img src="images/Soroban2API_logo.png" width="200"></div>

# Soroban2API
Soroban2API turns any Stellar Soroban smart contract into a REST API without extra glue code.

You point it at a contract address or WASM hash. It reads the routes declared in the contract with `contractmeta!` (for example `key="GET /polls/:id"`) and serves them over HTTP:

- **Arguments** are filled in from path parameters, the query string or a JSON body. They're converted to Soroban types using the contract's own spec.
- **Results** come back as plain JSON: structs become objects, enums become names, and large integers become strings.
- **Reads (`GET`)** are simulated, so they're free and nothing is signed.
- **Writes (`POST`/`PUT`/`DELETE`)** are signed with a key from `.env`, submitted to the network and confirmed. The transaction hash is returned in a response header.
- **Contract errors** come back by name (for example `422 AmountTooLarge`). A call that needs another account's signature is refused with a 403 before any fee is spent.

It's written in Rust with axum and comes with three example contracts: hello, polls and XLM payments. 

### Use Cases
Exposing Soroban smart contract functions as REST API endpoints makes integration easy, regardless of calls are made from web applications, mobile applications or even from CLI-based applications. The SDKs will always provide deeper integrations, but not all programming languages are supported with a SDK and for some applications a REST API integration is more convenient. 

**AI Agents**: Being able to call Soroban smart contract functions as REST APIs makes integration with AI agents a lot easier. A part of this project is an MCP server that plugs into Claude, and with it installed, you can query payments and account balances just by prompting Claude. See more in the MCP section of this README. 





## 1. Soroban2API Service
Turn a Soroban smart contract into a JSON HTTP API. The contract declares its
own endpoints with `contractmeta!()`; Soroban2API reads them from the WASM and
serves them. 

Adding `contractmeta!()` to the smart contract will not impact performance or functionality, and it provides full control over which functions are exposed as API endpoints, and how. It also makes Soroban2API fully agnostic with no endpoint configuration needed.

Deploying Soroban2API is a three step process. First add `contractmeta!()` to the smart contract, then set the signer address and the smart contract C-address or hash, and then run Soroban2API with `cargo run`, use the docker version or deploy it to your favorite host.

### 1.1. Add `contractmeta!()`
This is a simple example of how the Hello World function `hello()` can be exposed as a `GET` endpoint with `to` as a parameter - e.g. `/hello/there`:

```rust
contractmeta!(key = "hello/:to", val = "GET");

pub fn hello(env: Env, to: String) -> Vec<String> {
    vec![&env, String::from_str(&env, "Hello"), to]
}
```

### 1.2. Set environment variables
Set the signing address (you can setup one [here](https://lab.stellar.org/account/create)), this is also the address that the `payments` example contract will transfer funds in XLM from. Also set the C-address or the hash of the smart contract you want to use. If you want to use one of the deployed contracts in this repo, feel free to do so, they are all deployed on testnet:

- **payments**: CD5W5SMG5TSXFLPLX5ATHDFF7FZSTCDVNLKFB5U3HYF6M2U6F4DWBT5I
- **polls**: CB7KLPXTBJN4THKYPQQHPTK36ZZIOTSB6IPYMBH6HQMMFTQYBNRHSBYH
- **hello**: CD3G4BYARLXJMATIODOTWB3DTBQ3TOCNM6DACIFFNARRWMOJPWLPPQVT

```bash
cp .env.example .env && chmod 600 .env
# in .env:
SOROBAN2API_SOURCE_SECRET=S...        (stellar keys secret my-key)
CONTRACT_ADDRESS_OR_HASH=C...
```

### 1.3. Deploy with Cargo
To run Soroban2API locally, navigate to the root of the project and run this command:

```bash
cargo run
```

Soroban2API is now running on http://localhost:8080 and you can make requests to the endpoints. If you set `CONTRACT_ADDRESS_OR_HASH` to the `hello` smart contract, run this test:

```bash
$ curl localhost:8080/hello/there

["Hello","there"]
```

### 1.4. Deploy with Docker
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


## 2. Live Demo
Soroban2API is deployed with the `payments` demo contract as a serverless instance on Google Cloud for demo purposes. The endpoint is `https://soroban2api-885646211652.us-west1.run.app`. You can make requests with Postman, other API tools or using CURL. 

### 2.1. Endpoints
These are the endpoints generated from the `payments` smart contract:

| Route | Contract Function | Description |
| :--- | :--- | :--- |
| POST /payments | send(from, to, amount, memo?) | Checks the sender's approval with from.require_auth(), sends XLM to a G- or C-address, and saves the recipient, amount, memo, time and ledger in persistent storage. Returns the payment id. |
| GET /payments | list_payments(offset?, limit?) | Lists saved payments, newest first, with total for paging. |
| GET /payments/:id | get_payment(id) | Returns one payment. |
| GET /balance/:account | balance(account) | Returns the balance in stroops and as an XLM string, e.g. "9992.9064375". |

### 2.2. CURL Example Requests
Send a payment to your testnet account. For security and liability reasons the smart contract will only allow the contract signer address to be the sender in this demo. 

```bash
$ curl -X POST https://soroban2api-885646211652.us-west1.run.app/payments \
  -d '{"to": <YOUR-TESTNET-ADDRESS>, "from": "GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4", "amount": 150000000, "memo": "Test Payment #1"}' 

3     // Payment ID
```

Get all payments:
```bash
$ curl -X GET https://soroban2api-885646211652.us-west1.run.app/payments

{"payments":[{"amount":150000000,"from":"GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4","id":3,"ledger":6311804,"memo":"Test Payment #1","timestamp":1797582675,"to":"GCEY52EMPT6XLA5XBNK5ZWRN76MHGZXRDUSUIJOBT3DCMCDR7ZBBS4JN"}, ...],"total":3}
```

Get the payment details for a specific payment ID (in this case ID = 3):
```bash
$ curl -X GET https://soroban2api-885646211652.us-west1.run.app/payments/3

{"amount":150000000,"from":"GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4","id":3,"ledger":6311804,"memo":"Test Payment #1","timestamp":1797582675,"to":"GCEY..."}
```  

Get the balance of an account (G- or C-address):
```bash
$ curl -X GET https://soroban2api-885646211652.us-west1.run.app/balance/GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4

{"account":"GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4","stroops":99061720511,"xlm":"9906.1720511"}
```

## 3. Demo MCP Server
A demo MCP server is included in this project, and it's based on the `payment` demo contract. Soroban2API does not depend on the MCP server, the server is just included for demo purposes and to show how easy it is to connect Soroban smart contract functions to your AI workflows through Soroban2API. For more information about the MCP server, see the `README.md` file in the MCP directory. 

In this example you can connect the MCP server to Claude and query payments and balances directly in Claude - please note Claude will reject attempts to send a new payment, this is not an error in neither Soroban2API or the MCP server. The setup instructions are only covering running everything locally, both Soroban2API and the MCP server. 

### 3.1. Start Soroban2API
If not already running, start Soroban2API on the `payments` contract (or your own contract) and leave it
running:
```bash
cd ../Soroban2API
CONTRACT_ADDRESS_OR_HASH=CB5KOXH27PTVZ6H76SXGP2WWXIELZYD6MRT3ZJNN5F6VKHW5KGTEPTI7 cargo run
```

### 3.2 Build and run server
From the MCP directory, build and run the MCP server:
```bash
npm install
npm run build
```

### 3.3. Add to Claude Desktop
Modify the `claude_desktop_config.json` file and add the MCP server. If you are using a Mac, the file is located in `~/Library/Application Support/Claude/claude_desktop_config.json`.

```json
{
  "mcpServers": {
    "soroban2api": {
      "command": "node",
      "args": ["<YOUR-PROJECT-DIRECTORY>/MCP/dist/index.js"],
      "env": { "SOROBAN2API_URL": "http://127.0.0.1:8080" }
    }
  }
}
```
Then quit Claude Desktop with Cmd+Q and reopen it.

### 3.4. Try it out!
With the Soroban2API and the MCP server running, and Claude configured to use the MCP server, payments and balances can be prompted directly in Claude. Examples:

- "What's my XLM balance?"
- "Show all payments"
- "Show my last 2 payments"

| "Show the signer XLM balance" | "List all transactions" |
| :-----------: | :-----------: |
| <img src="images/balance.png" width="400"> | <img src="images/payments.png" width="400"> |

## 4. Limitations
Please use this project with caution, it has not been thoroughly testes and is not considered feature complete. Some of the limitations are listed below, which are also the top priorities for upcoming upgrades.

| Priority | Topic | Description |
| :-----------: | :----------- | :----------- |
| 1 | Authorization | Currently anyone can make a request, since Soroban2API doesn't support authorization of requests. An authorization method should be implemented. |
| 2 | Signers | In the demo only the service's account can sign transactions, and to be truly valuable, callers must be able to sign transactions. |
| 3 | Scalability | Increase throughput by allowing transactions to run in parallel, currently requests wait for one to complete before submitting the next request. |
| 4 | Auto Update | If a Soroban smart contract is updated, the APIs will not update unless Soroban2API is restarted. There should be a mechanism that detects when a WASM has been updated. | 
| 5 | OpenAPI | Generate OpenAPI spec from the API mapping to make it easier to integrate with other services. | 



