# Soroban2API
> [!CAUTION]
> This project is currently at an experimental stage and is not recommended for production applications and/or Mainnet applications. 
> [!WARNING]
> The API endpoints currently don't support any type of authentication, so all API endpoints will respond to unauthenticated requests. Use with caution!


This project 




## Demo
Soroban2API is deployed with the `payments` demo contract as a serverless instance on Google Cloud for demo purposes. The endpoint is `https://soroban2api-885646211652.us-west1.run.app`. You can make requests with Postman, other API tools or using CURL. 

### Endpoints
These are the endpoints generated from the `payments` smart contract:

| Route | Contract Function | Description |
| :--- | :--- | :--- |
| POST /payments | send(from, to, amount, memo?) | Checks the sender's approval with from.require_auth(), sends XLM to a G- or C-address, and saves the recipient, amount, memo, time and ledger in persistent storage. Returns the payment id. |
| GET /payments | list_payments(offset?, limit?) | Lists saved payments, newest first, with total for paging. |
| GET /payments/:id | get_payment(id) | Returns one payment. |
| GET /balance/:account | balance(account) | Returns the balance in stroops and as an XLM string, e.g. "9992.9064375". |

### CURL Example Requests
Send a payment to your testnet account. For security and liability reasons the smart contract will only allow the contract signer address in this demo. 

```bash
curl -X POST https://soroban2api-885646211652.us-west1.run.app/payments \
  -d '{"to": <YOUR-TESTNET-ADDRESS>, "from": "GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4", "amount": 150000000, "memo": "Test Payment #1"}' 

  3     // Payment ID
```

Get all payments:
```bash
curl -X GET https://soroban2api-885646211652.us-west1.run.app/payments

{"payments":[{"amount":150000000,"from":"GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4","id":3,"ledger":6311804,"memo":"Test Payment #1","timestamp":1797582675,"to":"GCEY52EMPT6XLA5XBNK5ZWRN76MHGZXRDUSUIJOBT3DCMCDR7ZBBS4JN"}, ...],"total":3}
```

Get the payment details for a specific payment ID (in this case ID = 3):
```bash
curl -X GET https://soroban2api-885646211652.us-west1.run.app/payments/3

{"amount":150000000,"from":"GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4","id":3,"ledger":6311804,"memo":"Test Payment #1","timestamp":1797582675,"to":"GCEY..."}
```  

Get the balance of an account (G- or C-address):
```bash
curl -X GET https://soroban2api-885646211652.us-west1.run.app/balance/GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4

{"account":"GC5LUKNZQETZ4HC67HZDXFCIVYAOSTTKYWNXIWFXIWNSFTUBE5ZXBUH4","stroops":99061720511,"xlm":"9906.1720511"}
```



## Soroban2API Service


### How to use


## MCP


### How to use






